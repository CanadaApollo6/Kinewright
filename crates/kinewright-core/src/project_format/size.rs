//! What a new picture size does to the layers of a project.
//!
//! The renderer stretches a clip's picture over the whole frame, then scales,
//! turns and moves it by shares of that frame. So a frame of another shape
//! stretches footage unless it is cropped, and moves placed layers with it.

use std::collections::{BTreeMap, BTreeSet};

use crate::composite::Timeline;
use crate::{
    Clip, ClipContent, ClipId, CompositeId, Document, Effect, EffectId, MAIN_TIMELINE, ParamValue,
    TimeCode, Track, TrackKind, matte_window_parameter_names,
};

const SHAPE: &str = "target_aspect_basis_points";
const FIT: [&str; 3] = [
    "scale_x_percent",
    "scale_y_percent",
    "scale_fine_hundredths",
];
/// The shapes a crop can be stored in, as width over height in basis points.
const CROP_SHAPES: std::ops::RangeInclusive<i64> = 1_000..=40_000;
const FINE_SCALES: std::ops::RangeInclusive<i64> = 100..=40_000;
/// Shapes closer than this are the same one. Encoders round sizes this much.
const SAME_SHAPE: f64 = 0.005;
/// How far a matte may slip, as a share of the picture it shapes.
const IN_REGISTER: f64 = 0.002;

/// A layer that does not fill the frame, in pixels of the old and the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedLayer {
    /// The timeline that shows it, [`MAIN_TIMELINE`] or a shot.
    pub timeline: CompositeId,
    pub clip: ClipId,
    /// Its middle, from the middle of the frame. Both are at its first frame.
    pub position: [[i64; 2]; 2],
    pub size: [[i64; 2]; 2],
    /// Whether its keys move it from there.
    pub moves: bool,
}

/// What a person has to look at after the size changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatCheck {
    Crop,
    Mask,
    PowerWindow,
    MotionTrack,
    TrackMatte,
}

/// What a new picture size changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SizeChange {
    /// Composite shots that take the new size too, because they had the old one.
    pub shots: Vec<CompositeId>,
    /// Shots of another size, which keep it.
    pub other_shots: Vec<CompositeId>,
    /// Footage, stills and shots that are stretched, unless the change keeps
    /// their shape by cropping or fitting them again.
    pub stretched: Vec<(CompositeId, ClipId)>,
    pub placed: Vec<PlacedLayer>,
    /// Titles and captions that are laid out again in a frame of another shape.
    pub titles: usize,
    /// Clips with something that may no longer be where it was on the picture.
    pub checks: BTreeSet<(CompositeId, ClipId, FormatCheck)>,
}

/// Say what changing the picture size to `to` does. Nothing is changed.
#[must_use]
pub fn size_change(document: &Document, to: (u32, u32), keep_shapes: bool) -> SizeChange {
    if document.timeline_id() != MAIN_TIMELINE {
        let mut main = document.clone();
        return match main.enter(MAIN_TIMELINE) {
            Ok(_) => size_change(&main, to, keep_shapes),
            Err(_) => SizeChange::default(),
        };
    }
    if document.resolution == to {
        return SizeChange::default();
    }
    let layers = resized_layers(document, to);
    let remedies = remedies(&layers);
    let mut change = SizeChange::default();
    for shot in &document.composites {
        if shot.resolution == document.resolution {
            change.shots.push(shot.id);
        } else {
            change.other_shots.push(shot.id);
        }
    }
    let mut after = Vec::with_capacity(layers.len());
    for layer in &layers {
        let remedy = remedies.get(&layer.key());
        if remedy.is_some() {
            change.stretched.push(layer.key());
        }
        change.titles += usize::from(layer.reshaped() && layer.clip.content.title().is_some());
        let mut clip = layer.clip.clone();
        if let Some(Ok(remedy)) = remedy.filter(|_| keep_shapes) {
            remedy.apply(&mut clip);
        }
        change.placed.extend(layer.placed(&clip));
        let cannot_crop = keep_shapes && matches!(remedy, Some(Err(_)));
        for check in layer.checks(&clip, cannot_crop) {
            change.checks.insert((layer.timeline.id, clip.id, check));
        }
        after.push(clip);
    }
    for (user, matte) in matte_pairs(&layers) {
        let (a, b) = (&layers[user], &layers[matte]);
        if !in_register((a, &after[user]), (b, &after[matte])) {
            (change.checks).insert((a.timeline.id, a.clip.id, FormatCheck::TrackMatte));
        }
    }
    track_checks(document, &layers, &mut change.checks);
    change
}

/// Crop or fit again what a frame of size `to` would stretch. `document` is at
/// its main timeline.
pub(super) fn keep_shapes(document: &mut Document, to: (u32, u32)) {
    let remedies = remedies(&resized_layers(document, to));
    let main = std::iter::once((MAIN_TIMELINE, &mut document.tracks));
    let shots = (document.composites.iter_mut()).map(|shot| (shot.id, &mut shot.tracks));
    for (timeline, tracks) in main.chain(shots) {
        for clip in tracks.iter_mut().flat_map(|track| &mut track.clips) {
            if let Some(Ok(remedy)) = remedies.get(&(timeline, clip.id)) {
                remedy.apply(clip);
            }
        }
    }
}

type Key = (CompositeId, ClipId);

/// A clip on a video track whose frame or picture takes another size.
struct Layer<'a> {
    timeline: Timeline<'a>,
    track: &'a Track,
    clip: &'a Clip,
    /// The old and the new size of the frame it is in.
    frame: [(u32, u32); 2],
    /// The old and the new size of its own picture.
    picture: [(u32, u32); 2],
}

fn resized_layers(document: &Document, to: (u32, u32)) -> Vec<Layer<'_>> {
    let resized = |size| {
        if size == document.resolution {
            to
        } else {
            size
        }
    };
    let mut layers = Vec::new();
    for timeline in document.timelines() {
        let frame = [timeline.resolution, resized(timeline.resolution)];
        let clips = (timeline.tracks.iter())
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| track.clips.iter().map(move |clip| (track, clip)));
        for (track, clip) in clips {
            let picture = match clip.content {
                ClipContent::Composite(shot) => document
                    .composite_timeline(shot)
                    .map_or(frame, |shot| [shot.resolution, resized(shot.resolution)]),
                // Of unknown size, it is taken to fit the frame it is in now.
                _ if clip.content.references_asset() => {
                    let size = document
                        .asset(clip.asset)
                        .and_then(|asset| asset.resolution);
                    [size.unwrap_or(frame[0]); 2]
                }
                // Drawn anew in whatever frame it is in.
                _ => frame,
            };
            if frame[0] != frame[1] || picture[0] != picture[1] {
                layers.push(Layer {
                    timeline,
                    track,
                    clip,
                    frame,
                    picture,
                });
            }
        }
    }
    layers
}

impl Layer<'_> {
    fn key(&self) -> Key {
        (self.timeline.id, self.clip.id)
    }

    /// Whether its frame or its picture takes another shape.
    fn reshaped(&self) -> bool {
        !same(shape(self.frame[0]), shape(self.frame[1]))
            || !same(shape(self.picture[0]), shape(self.picture[1]))
    }

    /// What keeps the shape of a clip that would be stretched, `None` when
    /// nothing has to be done and `Err` when nothing can be.
    fn remedy(&self) -> Option<Result<Remedy, CannotCrop>> {
        if !self.reshaped() {
            return None;
        }
        let frame = self.frame.map(shape);
        let picture = self.picture.map(shape);
        let crops = (self.clip.effects.iter())
            .filter(|effect| effect.name == "reframe" && may_apply(effect))
            .collect::<Vec<_>>();
        if crops.is_empty()
            && !same(picture[0], frame[0])
            && let Some(index) = fitted(self.clip, self.picture[0], self.frame[0])
        {
            let fit = crate::scale_to_frame_fit(self.picture[1], self.frame[1]);
            return Some(Ok(Remedy::Fit(index, fit.into())));
        }
        let view = View::of(self.clip, TimeCode::ZERO);
        let squash = view.scale[0] / view.scale[1];
        let shown = view.crop.unwrap_or(picture[0]);
        let fills = same(squash, 1.0);
        let natural = same(frame[0] * squash, shown);
        let wanted = if natural || (fills && crops.is_empty()) {
            frame[1] * squash
        } else if fills {
            // Cropped to a shape of its own, for a frame it was not in.
            frame[1]
        } else {
            shown * frame[1] / frame[0]
        };
        let steady = (crops.iter())
            .all(|crop| crop.enabled_curve.is_none() && !crop.keyframes.contains_key(SHAPE));
        if steady && same(view.crop.unwrap_or(picture[1]), wanted) {
            return None;
        }
        let chosen = fills && !natural && !crops.is_empty();
        let crop = rounded(wanted * 10_000.0);
        Some(if steady && !chosen && CROP_SHAPES.contains(&crop) {
            Ok(Remedy::Crop(crop))
        } else {
            Err(CannotCrop)
        })
    }

    /// Where the clip's own picture, from 0 to 1 each way, is in the old frame
    /// (0) or the new one (1), in pixels from the middle.
    fn map(&self, clip: &Clip, at: TimeCode, size: usize) -> Affine {
        View::of(clip, at).map(shape(self.picture[size]), pixels(self.frame[size]))
    }

    fn placed(&self, after: &Clip) -> Option<PlacedLayer> {
        let views = [self.clip, after].map(|clip| View::of(clip, TimeCode::ZERO));
        let moves = (self.clip.effects.iter())
            .filter(|effect| effect.name == "transform" && may_apply(effect))
            .any(|effect| {
                (effect.keyframes.values().chain(&effect.enabled_curve)).any(|curve| {
                    let mut keys = curve.keyframes.iter().map(|key| key.value);
                    keys.next()
                        .is_some_and(|first| keys.any(|key| key != first))
                })
            });
        if !moves && views.iter().all(View::fills_the_frame) {
            return None;
        }
        let [old, new] = [0, 1].map(|index| {
            let frame = pixels(self.frame[index]);
            // Without its crop, the picture is the whole layer.
            let view = View {
                crop: None,
                ..views[index]
            };
            let middle = view.map(1.0, frame).apply([0.5; 2]);
            let size = [view.scale[0] * frame[0], view.scale[1] * frame[1]];
            (middle.map(rounded), size.map(rounded))
        });
        (old != new).then_some(PlacedLayer {
            timeline: self.timeline.id,
            clip: self.clip.id,
            position: [old.0, new.0],
            size: [old.1, new.1],
            moves,
        })
    }

    /// Whether it is drawn anew for the new frame, so that its parts move.
    fn redrawn(&self) -> bool {
        self.picture[0] != self.picture[1]
    }

    /// Areas set on the layer that no longer cover the same part of it.
    fn checks(&self, after: &Clip, cannot_crop: bool) -> Vec<FormatCheck> {
        if !self.reshaped() {
            return Vec::new();
        }
        let crops = |clip: &Clip| View::of(clip, TimeCode::ZERO).crop;
        let shifted = self.redrawn() || crops(self.clip) != crops(after);
        let uses = |test: &dyn Fn(&Effect) -> bool| {
            (self.clip.effects.iter()).any(|effect| may_apply(effect) && test(effect))
        };
        let edges = |effect: &Effect| {
            effect.name == "crop"
                && (!effect.keyframes.is_empty()
                    || (effect.parameters.values()).any(|value| *value != ParamValue::Integer(0)))
        };
        let mut checks = Vec::new();
        if cannot_crop || (shifted && uses(&edges)) {
            checks.push(FormatCheck::Crop);
        }
        if shifted && uses(&|effect| effect.name == "mask") {
            checks.push(FormatCheck::Mask);
        }
        // A turned window does not lean with a picture that is stretched.
        if uses(&|effect| has_window(effect, !shifted)) {
            checks.push(FormatCheck::PowerWindow);
        }
        checks
    }
}

/// What keeps the shape of a clip that a new frame would stretch.
#[derive(Clone, Copy)]
enum Remedy {
    /// Crop to this shape, with the crop the clip has or a new one.
    Crop(i64),
    /// Give the transform at this index another fit.
    Fit(usize, [i64; 3]),
}

#[derive(Clone, Copy)]
struct CannotCrop;

impl Remedy {
    fn apply(self, clip: &mut Clip) {
        let crop = match self {
            Self::Fit(index, fit) => {
                let fit = (FIT.iter().zip(fit))
                    .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(value)));
                clip.effects[index].parameters.extend(fit);
                return;
            }
            Self::Crop(shape) => (SHAPE.to_owned(), ParamValue::Integer(shape)),
        };
        // The last one counts.
        let held =
            (clip.effects.iter_mut()).rfind(|effect| effect.name == "reframe" && may_apply(effect));
        if let Some(held) = held {
            held.parameters.extend([crop]);
            return;
        }
        let last = clip.effects.iter().map(|effect| effect.id.0).max();
        clip.effects.push(Effect {
            id: EffectId(last.unwrap_or(0).saturating_add(1)),
            name: "reframe".to_owned(),
            parameters: BTreeMap::from([crop]),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        });
    }
}

fn remedies(layers: &[Layer<'_>]) -> BTreeMap<Key, Result<Remedy, CannotCrop>> {
    let mut remedies: Vec<_> = layers.iter().map(Layer::remedy).collect();
    for group in matte_groups(&matte_pairs(layers)) {
        keep_together(layers, &group, &mut remedies);
    }
    (layers.iter().zip(remedies))
        .filter_map(|(layer, remedy)| Some((layer.key(), remedy?)))
        .collect()
}

/// Footage is cropped, which enlarges it, and a still is fitted again, which
/// makes it smaller. When one shapes the other, scale the stills like the
/// footage, or all like the smallest when there are only stills.
fn keep_together(
    layers: &[Layer<'_>],
    group: &BTreeSet<usize>,
    remedies: &mut [Option<Result<Remedy, CannotCrop>>],
) {
    let mut footage = None;
    let mut stills = Vec::new();
    for &index in group {
        let layer = &layers[index];
        if layer.redrawn() || !layer.clip.content.references_asset() {
            continue;
        }
        let mut after = layer.clip.clone();
        if let Some(Ok(remedy)) = remedies[index] {
            remedy.apply(&mut after);
        }
        let old = layer.map(layer.clip, TimeCode::ZERO, 0).lengths();
        let new = layer.map(&after, TimeCode::ZERO, 1).lengths();
        let grown = [new[0] / old[0], new[1] / old[1]];
        if let Some(fit) = own_scale(layer.clip) {
            stills.push((index, fit, grown));
        } else if same(grown[0], grown[1]) {
            footage = footage.or(Some(grown[1]));
        }
    }
    let smallest = stills
        .iter()
        .flat_map(|(_, _, grown)| *grown)
        .reduce(f64::min);
    let Some(grown) = footage.or(smallest) else {
        return;
    };
    for (index, (effect, scale), own) in stills {
        if own
            .iter()
            .all(|own| (own / grown - 1.0).abs() < IN_REGISTER / 2.0)
        {
            continue;
        }
        let [old, new] = layers[index].frame.map(pixels);
        let scale = [0, 1].map(|axis| scale[axis] * grown * old[axis] / new[axis]);
        if let Some(fit) = fit_of(scale) {
            remedies[index] = Some(Ok(Remedy::Fit(effect, fit)));
        }
    }
}

/// The transform that gives a clip a width and height of its own, and these as
/// shares of the frame. `None` for a clip that is scaled evenly, or by keys.
fn own_scale(clip: &Clip) -> Option<(usize, [f64; 2])> {
    if View::of(clip, TimeCode::ZERO).crop.is_some() {
        return None;
    }
    (clip.effects.iter().enumerate())
        .filter(|(_, effect)| effect.name == "transform" && steady(effect))
        .filter(|(_, effect)| FIT.iter().all(|name| !effect.keyframes.contains_key(*name)))
        .find_map(|(index, effect)| {
            let [x, y, fine] =
                [(FIT[0], 100), (FIT[1], 100), (FIT[2], 10_000)].map(|(name, neutral)| {
                    real(effect.static_integer_parameter(name).unwrap_or(neutral))
                });
            (!same(x, y)).then_some((index, [x, y].map(|side| side * fine / 1_000_000.0)))
        })
}

/// The stored fit closest to these shares of the frame.
fn fit_of(scale: [f64; 2]) -> Option<[i64; 3]> {
    const WHOLE: u32 = 1_000_000;
    let sides = scale.map(|side| u32::try_from(rounded(side * f64::from(WHOLE))));
    let [Ok(width), Ok(height)] = sides else {
        return None;
    };
    let (x, y, fine) = crate::scale_to_frame_fit((width, height), (WHOLE, WHOLE));
    let fine = rounded(real(fine) * scale[0].max(scale[1]));
    FINE_SCALES.contains(&fine).then_some([x, y, fine])
}

/// The transform that shows a picture whole in its frame, as an import does.
fn fitted(clip: &Clip, picture: (u32, u32), frame: (u32, u32)) -> Option<usize> {
    let fit = <[i64; 3]>::from(crate::scale_to_frame_fit(picture, frame));
    clip.effects.iter().position(|effect| {
        effect.name == "transform"
            && steady(effect)
            && FIT.into_iter().zip(fit).all(|(name, value)| {
                !effect.keyframes.contains_key(name)
                    && effect.static_integer_parameter(name) == Some(value)
            })
    })
}

/// The clips that shape others, as pairs of a clip and what shapes it, where
/// both are on screen together.
fn matte_pairs(layers: &[Layer<'_>]) -> Vec<(usize, usize)> {
    if layers.iter().all(|layer| layer.clip.track_matte.is_none()) {
        return Vec::new();
    }
    let mut on_track = BTreeMap::<_, Vec<_>>::new();
    for (index, layer) in layers.iter().enumerate() {
        if let Ok(span) = layer.timeline.clip_span(layer.clip) {
            let track = (layer.timeline.id, layer.track.id);
            on_track.entry(track).or_default().push((index, span));
        }
    }
    let mut pairs = Vec::new();
    for ((timeline, _), clips) in &on_track {
        for (user, span) in clips {
            let Some(matte) = layers[*user].clip.track_matte else {
                continue;
            };
            let shapes = on_track.get(&(*timeline, matte.track));
            pairs.extend(
                (shapes.into_iter().flatten())
                    .filter(|(_, other)| other.start < span.end && span.start < other.end)
                    .map(|(matte, _)| (*user, *matte)),
            );
        }
    }
    pairs
}

fn matte_groups(pairs: &[(usize, usize)]) -> Vec<BTreeSet<usize>> {
    let mut groups: Vec<BTreeSet<usize>> = Vec::new();
    for (user, matte) in pairs {
        let (mut joined, rest) = (groups.into_iter())
            .partition::<Vec<_>, _>(|group| group.contains(user) || group.contains(matte));
        let mut group = joined.pop().unwrap_or_default();
        group.extend(joined.into_iter().flatten());
        group.extend([*user, *matte]);
        groups = rest;
        groups.push(group);
    }
    groups
}

/// Whether a matte still covers the same part of the clip it shapes. Each layer
/// comes with its clip as it will be.
fn in_register(user: (&Layer<'_>, &Clip), matte: (&Layer<'_>, &Clip)) -> bool {
    if !user.0.reshaped() && !matte.0.reshaped() {
        return true;
    }
    if user.0.redrawn_inside() || matte.0.redrawn_inside() {
        return false;
    }
    let between = |at: TimeCode, size: usize| {
        let map = |(layer, after): (&Layer<'_>, &Clip)| {
            let clip = if size == 0 { layer.clip } else { after };
            layer.map(clip, TimeCode(at.0 - clip.timeline_start.0), size)
        };
        Some(map(matte).inverse()?.after(map(user)))
    };
    sample_frames(user.0, matte.0).into_iter().all(
        |at| matches!((between(at, 0), between(at, 1)), (Some(old), Some(new)) if old.is_near(new)),
    )
}

impl Layer<'_> {
    /// Whether what it shows moves inside it: text, or the layers of a shot.
    fn redrawn_inside(&self) -> bool {
        self.redrawn()
            && matches!(
                self.clip.content,
                ClipContent::Title(_) | ClipContent::Composite(_)
            )
    }
}

/// The frames both clips are on screen at which either has a key, and the ones
/// halfway between.
fn sample_frames(a: &Layer<'_>, b: &Layer<'_>) -> BTreeSet<TimeCode> {
    let spans = [a, b].map(|layer| layer.timeline.clip_span(layer.clip).unwrap_or_default());
    let start = spans[0].start.max(spans[1].start);
    let end = spans[0].end.min(spans[1].end);
    let mut frames = BTreeSet::from([start]);
    for layer in [a, b] {
        let effects = (layer.clip.effects.iter())
            .filter(|effect| matches!(effect.name.as_str(), "transform" | "reframe"));
        for curve in
            effects.flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
        {
            frames.extend(
                (curve.keyframes.iter())
                    .map(|key| TimeCode(layer.clip.timeline_start.0.saturating_add(key.at.0)))
                    .filter(|at| (start..end).contains(at)),
            );
        }
    }
    let between = (frames.iter().zip(frames.iter().skip(1)))
        .map(|(a, b)| TimeCode(a.0 + (b.0 - a.0) / 2))
        .collect::<Vec<_>>();
    frames.extend(between);
    frames
}

/// A motion track is tied to the frame it was made in, so its layers no longer
/// follow it.
fn track_checks(
    document: &Document,
    layers: &[Layer<'_>],
    checks: &mut BTreeSet<(CompositeId, ClipId, FormatCheck)>,
) {
    let resized: BTreeSet<_> = layers.iter().map(Layer::key).collect();
    for track in document.motion_tracks.values() {
        let followers = track.followers.iter().map(|follower| follower.clip);
        let clips: BTreeSet<_> = followers.chain(track.source_clip).collect();
        if clips
            .iter()
            .any(|clip| resized.contains(&(track.timeline, *clip)))
        {
            let shown = if track.followers.is_empty() {
                clips
            } else {
                track
                    .followers
                    .iter()
                    .map(|follower| follower.clip)
                    .collect()
            };
            checks.extend(
                (shown.into_iter()).map(|clip| (track.timeline, clip, FormatCheck::MotionTrack)),
            );
        }
    }
}

fn may_apply(effect: &Effect) -> bool {
    effect.enabled || effect.enabled_curve.is_some()
}

fn steady(effect: &Effect) -> bool {
    effect.enabled && effect.enabled_curve.is_none()
}

fn has_window(effect: &Effect, turned: bool) -> bool {
    let set = |name: &str| {
        effect.keyframes.contains_key(name)
            || (effect.static_integer_parameter(name)).is_some_and(|value| value != 0)
    };
    set("matte_enabled")
        && (0..crate::MATTE_WINDOW_LIMIT).any(|window| {
            u8::try_from(window).is_ok_and(|window| effect.has_stored_matte_window(window))
                && (!turned
                    || matte_window_parameter_names(window).is_some_and(|names| {
                        names
                            .iter()
                            .any(|n| n.ends_with("rotation_centidegrees") && set(n))
                    }))
        })
}

fn shape((width, height): (u32, u32)) -> f64 {
    f64::from(width) / f64::from(height)
}

fn pixels((width, height): (u32, u32)) -> [f64; 2] {
    [f64::from(width), f64::from(height)]
}

fn same(a: f64, b: f64) -> bool {
    (a / b - 1.0).abs() < SAME_SHAPE
}

/// Stored values are far inside what this holds.
fn real(value: i64) -> f64 {
    f64::from(i32::try_from(value).unwrap_or(i32::MAX))
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "a cast saturates, and callers check the range"
)]
fn rounded(value: f64) -> i64 {
    value.round() as i64
}

/// How a clip's effects place its picture at one frame, the way the renderer
/// adds them up. Offsets and the anchor are shares of the frame.
#[derive(Clone, Copy)]
struct View {
    scale: [f64; 2],
    offset: [f64; 2],
    rotation: f64,
    anchor: [f64; 2],
    crop: Option<f64>,
    focus: [f64; 2],
}

impl View {
    /// `at` is a frame of the clip.
    fn of(clip: &Clip, at: TimeCode) -> Self {
        let mut view = Self {
            scale: [1.0; 2],
            offset: [0.0; 2],
            rotation: 0.0,
            anchor: [0.5; 2],
            crop: None,
            focus: [0.5; 2],
        };
        for effect in clip
            .effects
            .iter()
            .filter(|effect| effect.is_enabled_at(at))
        {
            let stored = |name: &str| effect.integer_parameter_at(name, at).map(real);
            let value = |name: &str, neutral: f64| stored(name).unwrap_or(neutral);
            match effect.name.as_str() {
                "transform" => {
                    let all =
                        value("scale_percent", 100.0) / 100.0 * value(FIT[2], 10_000.0) / 10_000.0;
                    view.scale[0] *= all * value(FIT[0], 100.0) / 100.0;
                    view.scale[1] *= all * value(FIT[1], 100.0) / 100.0;
                    view.offset[0] +=
                        value("x_percent", 0.0) / 100.0 + value("x_basis_points", 0.0) / 10_000.0;
                    view.offset[1] +=
                        value("y_percent", 0.0) / 100.0 + value("y_basis_points", 0.0) / 10_000.0;
                    view.rotation += (value("rotation_centidegrees", 0.0) / 100.0).to_radians();
                    view.anchor = ["anchor_x_basis_points", "anchor_y_basis_points"]
                        .map(|name| value(name, 5_000.0) / 10_000.0);
                }
                "reframe" => {
                    view.crop = Some(value(SHAPE, 17_778.0) / 10_000.0);
                    view.focus = [
                        ("focus_x_basis_points", "focus_x_percent"),
                        ("focus_y_basis_points", "focus_y_percent"),
                    ]
                    .map(|(fine, percent)| {
                        stored(fine).map_or(value(percent, 50.0) / 100.0, |fine| fine / 10_000.0)
                    });
                }
                _ => {}
            }
        }
        view
    }

    fn fills_the_frame(&self) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        self.scale.iter().all(|scale| near(*scale, 1.0))
            && self.offset.iter().all(|offset| near(*offset, 0.0))
            && near(self.rotation, 0.0)
    }

    /// From a picture of this shape, 0 to 1 each way, to pixels from the middle
    /// of a frame.
    fn map(&self, picture: f64, frame: [f64; 2]) -> Affine {
        // The part of the picture the crop leaves, and where it starts.
        let crop = self.crop.unwrap_or(picture);
        let part = [(crop / picture).min(1.0), (picture / crop).min(1.0)];
        let start = [0, 1].map(|axis| {
            (self.focus[axis] - part[axis] / 2.0).clamp(0.0, (1.0 - part[axis]).max(0.0))
        });
        let (sin, cos) = self.rotation.sin_cos();
        let [x, y] = [0, 1].map(|axis| self.scale[axis] * frame[axis] / part[axis]);
        let turn = [[x * cos, -y * sin], [x * sin, y * cos]];
        let anchor = [0, 1].map(|axis| start[axis] + self.anchor[axis] * part[axis]);
        let at = [0, 1].map(|axis| {
            (self.anchor[axis] - 0.5 + self.offset[axis]) * frame[axis]
                - turn[axis][0] * anchor[0]
                - turn[axis][1] * anchor[1]
        });
        Affine { turn, at }
    }
}

/// Turns and scales a point, then moves it.
#[derive(Clone, Copy)]
struct Affine {
    turn: [[f64; 2]; 2],
    at: [f64; 2],
}

impl Affine {
    fn apply(self, [x, y]: [f64; 2]) -> [f64; 2] {
        [0, 1].map(|row| self.turn[row][0] * x + self.turn[row][1] * y + self.at[row])
    }

    /// First `inner`, then this.
    fn after(self, inner: Self) -> Self {
        let column = |column: usize| {
            [0, 1].map(|row: usize| {
                self.turn[row][0] * inner.turn[0][column]
                    + self.turn[row][1] * inner.turn[1][column]
            })
        };
        let (x, y) = (column(0), column(1));
        Self {
            turn: [[x[0], y[0]], [x[1], y[1]]],
            at: self.apply(inner.at),
        }
    }

    fn inverse(self) -> Option<Self> {
        let [[a, b], [c, d]] = self.turn;
        let area = a * d - b * c;
        if !area.is_normal() {
            return None;
        }
        let back = Self {
            turn: [[d / area, -b / area], [-c / area, a / area]],
            at: [0.0; 2],
        };
        Some(Self {
            at: back.apply(self.at).map(|side| -side),
            ..back
        })
    }

    /// How long one width and one height of the picture come out.
    fn lengths(self) -> [f64; 2] {
        [0, 1].map(|column| self.turn[0][column].hypot(self.turn[1][column]))
    }

    /// Whether the corners of a picture land in the same places.
    fn is_near(self, other: Self) -> bool {
        let size = self.lengths().into_iter().fold(1.0, f64::max);
        [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]
            .into_iter()
            .all(|corner| {
                let (a, b) = (self.apply(corner), other.apply(corner));
                (a[0] - b[0]).hypot(a[1] - b[1]) < IN_REGISTER * size
            })
    }
}
