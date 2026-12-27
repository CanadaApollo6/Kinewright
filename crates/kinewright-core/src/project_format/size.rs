//! What a new picture size does to the layers of a project.
//!
//! The renderer stretches a clip's picture over the whole frame, then scales,
//! turns and moves it by shares of that frame. So a frame of another shape
//! stretches footage unless it is cropped, and moves placed layers with it.

mod carried;
mod mattes;

use std::collections::{BTreeMap, BTreeSet};

use crate::composite::Timeline;
use crate::{
    Clip, ClipContent, ClipId, CompositeId, Document, Effect, EffectId, MAIN_TIMELINE, ParamValue,
    Parents, ShapeLook, TimeCode, Track, TrackKind, is_matte_capable_color_node,
    mask_window_parameter_names, matte_window_parameter_names, title_layout,
    window_count_parameter,
};
use carried::{Carriers, carried, carrier_at, refitted, uses_resized_side};
use mattes::{MattePair, matte_groups, matte_pairs};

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
    /// A title with more text than the frame has room for, which cannot be
    /// drawn.
    TitleFit,
    /// A layer that follows another one, or has an offset, in a frame of
    /// another shape.
    Parent,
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
    pub titles: Vec<(CompositeId, ClipId)>,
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
    let layers = changed_layers(document, to);
    let mattes = matte_pairs(&layers);
    let remedies = remedies(&layers, &mattes);
    let mut change = SizeChange::default();
    for shot in &document.composites {
        if shot.resolution == document.resolution {
            change.shots.push(shot.id);
        } else {
            change.other_shots.push(shot.id);
        }
    }
    let mut after = Vec::with_capacity(layers.len());
    let fitted = refitted(document, to, keep_shapes);
    let parents = carried(document, fitted.as_ref().unwrap_or(document), to);
    for layer in &layers {
        let remedy = remedies.get(&layer.key());
        if remedy.is_some() {
            change.stretched.push(layer.key());
        }
        if layer.reshaped() && layer.clip.content.title().is_some() {
            change.titles.push(layer.key());
        }
        let mut clip = layer.clip.clone();
        if let Some(Ok(remedy)) = remedy.filter(|_| keep_shapes) {
            remedy.apply(&mut clip);
        }
        if layer.resized() {
            let chain = clip
                .parent
                .as_ref()
                .and_then(|_| parents.get(&layer.timeline.id));
            (change.placed).extend(layer.placed(&clip, chain));
        }
        let cannot_crop = keep_shapes && matches!(remedy, Some(Err(_)));
        for check in layer.checks(&clip, cannot_crop) {
            change.checks.insert((layer.timeline.id, clip.id, check));
        }
        after.push(clip);
    }
    for pair in mattes {
        if !pair.in_register(&layers, &after) {
            let (timeline, clip) = layers[pair.user].key();
            (change.checks).insert((timeline, clip, FormatCheck::TrackMatte));
        }
    }
    track_checks(document, &layers, &mut change.checks);
    change
}

/// Where these layers are and how large, as [`PlacedLayer`] has them: also the
/// ones that fill their frame. One that is not on a video track is left out.
#[must_use]
pub fn layer_places(
    document: &Document,
    clips: &BTreeSet<ClipId>,
) -> BTreeMap<ClipId, ([i64; 2], [i64; 2])> {
    let mut places = BTreeMap::new();
    if clips.is_empty() {
        return places;
    }
    for timeline in document.timelines() {
        let tracks = (timeline.tracks.iter()).filter(|track| track.kind == TrackKind::Video);
        let wanted: Vec<_> = (tracks.flat_map(|track| &track.clips))
            .filter(|clip| clips.contains(&clip.id))
            .collect();
        let parents = Parents::of(timeline, wanted.iter().copied());
        for clip in wanted {
            let view = View::of(clip, TimeCode::ZERO);
            let by = carrier_at(&parents, clip, TimeCode::ZERO);
            places.insert(
                clip.id,
                view.place(clip, TimeCode::ZERO, timeline.resolution, by),
            );
        }
    }
    places
}

/// Crop or fit again what a frame of size `to` would stretch. `document` is at
/// its main timeline.
pub(super) fn keep_shapes(document: &mut Document, to: (u32, u32)) {
    let layers = changed_layers(document, to);
    let remedies = remedies(&layers, &matte_pairs(&layers));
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

/// A clip on a video track.
struct Layer<'a> {
    timeline: Timeline<'a>,
    track: &'a Track,
    clip: &'a Clip,
    /// The old and the new size of the frame it is in.
    frame: [(u32, u32); 2],
    /// The old and the new size of its own picture.
    picture: [(u32, u32); 2],
}

fn every_layer(document: &Document, to: (u32, u32)) -> impl Iterator<Item = Layer<'_>> {
    (document.timelines()).flat_map(move |timeline| layers_on(document, timeline, to))
}

fn layers_on<'a>(
    document: &'a Document,
    timeline: Timeline<'a>,
    to: (u32, u32),
) -> impl Iterator<Item = Layer<'a>> {
    let resized = move |size| {
        if size == document.resolution {
            to
        } else {
            size
        }
    };
    let frame = [timeline.resolution, resized(timeline.resolution)];
    (timeline.tracks.iter())
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| track.clips.iter().map(move |clip| (track, clip)))
        .map(move |(track, clip)| {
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
            Layer {
                timeline,
                track,
                clip,
                frame,
                picture,
            }
        })
}

/// The layers whose frame or picture takes another size. In a timeline with
/// track mattes, the others are there too, because one may shape the other.
fn changed_layers(document: &Document, to: (u32, u32)) -> Vec<Layer<'_>> {
    let mut changed = Vec::new();
    for timeline in document.timelines() {
        let layers: Vec<_> = layers_on(document, timeline, to).collect();
        if layers.iter().any(Layer::resized) {
            let shapes = layers.iter().any(|layer| layer.clip.track_matte.is_some());
            changed.extend((layers.into_iter()).filter(|layer| shapes || layer.resized()));
        }
    }
    changed
}

/// The clips a new size may add something to, found without copying any. None
/// takes more than [`largest_crop`].
pub(crate) fn clips_that_grow(document: &Document, to: (u32, u32)) -> impl Iterator<Item = &Clip> {
    every_layer(document, to)
        .filter(|layer| {
            layer.resized()
                && (matches!(layer.remedy(), Some(Ok(Remedy::Crop(_))))
                    || own_scale(layer.clip).is_some())
        })
        .map(|layer| layer.clip)
}

/// A crop as long as one can be, saved or in memory.
pub(crate) fn largest_crop() -> Effect {
    crop(EffectId(u64::MAX), *CROP_SHAPES.end())
}

fn crop(id: EffectId, shape: i64) -> Effect {
    Effect {
        id,
        name: "reframe".to_owned(),
        parameters: BTreeMap::from([(SHAPE.to_owned(), ParamValue::Integer(shape))]),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

impl Layer<'_> {
    fn key(&self) -> Key {
        (self.timeline.id, self.clip.id)
    }

    fn resized(&self) -> bool {
        self.frame[0] != self.frame[1] || self.picture[0] != self.picture[1]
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

    fn placed(&self, after: &Clip, parents: Option<&Carriers<'_>>) -> Option<PlacedLayer> {
        let views = [self.clip, after].map(|clip| View::of(clip, TimeCode::ZERO));
        let is_shape = matches!(self.clip.content, ClipContent::Shape(_));
        let parent_moves = parents.is_some_and(|pair| pair[0].above(self.clip).any(moves));
        let moves =
            parent_moves || moves(self.clip) || (is_shape && drawing_curves(self.clip).any(varies));
        if !moves && !is_shape && parents.is_none() && views.iter().all(View::fills_the_frame) {
            return None;
        }
        let places = |at| {
            [0, 1].map(|index| {
                let view = if at == TimeCode::ZERO {
                    views[index]
                } else {
                    View::of([self.clip, after][index], at)
                };
                let by = parents.map_or(Affine::NOTHING, |pair| {
                    carrier_at(&pair[index], self.clip, at)
                });
                view.place(self.clip, at, self.frame[index], by)
            })
        };
        let [old, new] = places(TimeCode::ZERO);
        let differs_later = || {
            is_shape
                && moves
                && self.shape_changes(parents, |at| {
                    let [before, resized] = places(at);
                    before != resized
                })
        };
        (old != new || differs_later()).then_some(PlacedLayer {
            timeline: self.timeline.id,
            clip: self.clip.id,
            position: [old.0, new.0],
            size: [old.1, new.1],
            moves,
        })
    }

    /// Without a crop, a drawing uses the short side. Only offsets and
    /// off-centre anchors use the individual sides, even through a rotation.
    fn shape_changes(
        &self,
        parents: Option<&Carriers<'_>>,
        differs: impl Fn(TimeCode) -> bool,
    ) -> bool {
        const MAX_FRAMES: usize = 512;
        let [(width, height), (new_width, new_height)] = self.frame;
        let family = || {
            std::iter::once(self.clip).chain(
                parents
                    .into_iter()
                    .flat_map(|pair| pair[0].above(self.clip)),
            )
        };
        let resized = [width != new_width, height != new_height];
        let refitted = parents.is_some_and(|[old, new]| {
            old.above(self.clip)
                .zip(new.above(self.clip))
                .any(|(a, b)| view_effects(a, "transform").ne(view_effects(b, "transform")))
        });
        if width.min(height) == new_width.min(new_height)
            && !refitted
            && view_effects(self.clip, "reframe").next().is_none()
            && !family().any(|clip| uses_resized_side(clip, resized))
        {
            return false;
        }

        let duration = self.timeline.clip_duration(self.clip).unwrap_or_default();
        let last = (duration.0 - 1).max(0);
        let drawing = drawing_curves(self.clip).map(|curve| (0, curve));
        let transforms = family().flat_map(|clip| {
            let shift = clip.timeline_start.0 - self.clip.timeline_start.0;
            view_curves(clip, "transform").map(move |curve| (shift, curve))
        });
        let mut checked = BTreeSet::new();
        for (shift, curve) in drawing.chain(transforms) {
            let local = |at: TimeCode| at.0.saturating_add(shift).clamp(0, last);
            for keys in curve.keyframes.windows(2) {
                let start = local(keys[0].at);
                let end = local(keys[1].at);
                if keys[0].value == keys[1].value || start >= end {
                    continue;
                }
                let first = if keys[0].interpolation == crate::KeyframeInterpolation::Hold {
                    end
                } else {
                    start + 1
                };
                // A rounded pixel can differ for a single frame. Report an
                // unresolved animation rather than miss it or walk the timeline.
                for at in first..=end {
                    if checked.insert(at) && (checked.len() > MAX_FRAMES || differs(TimeCode(at))) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether it is drawn anew for the new frame, so that its parts move.
    fn redrawn(&self) -> bool {
        self.picture[0] != self.picture[1]
    }

    /// Whether resizing can move details inside the layer.
    fn redrawn_inside(&self) -> bool {
        self.redrawn()
            && matches!(
                self.clip.content,
                ClipContent::Title(_)
                    | ClipContent::Shape(_)
                    | ClipContent::Model(_)
                    | ClipContent::Particles(_)
                    | ClipContent::Composite(_)
            )
    }

    /// Text that has no room, and areas set on the layer that no longer cover
    /// the same part of it.
    fn checks(&self, after: &Clip, cannot_crop: bool) -> Vec<FormatCheck> {
        let mut checks = Vec::new();
        let title = self.clip.content.title().filter(|_| self.resized());
        if title.is_some_and(|title| title_layout(title, self.frame[1]).is_none()) {
            checks.push(FormatCheck::TitleFit);
        }
        if !self.reshaped() {
            return checks;
        }
        // A turned or fitted parent does not take its layers with it as before.
        if self.clip.parent.is_some() {
            checks.push(FormatCheck::Parent);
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
        if cannot_crop || (shifted && uses(&edges)) {
            checks.push(FormatCheck::Crop);
        }
        // A turned window does not lean with a picture that is stretched.
        if uses(&|effect| effect.name == "mask" && (shifted || has_window(effect, true))) {
            checks.push(FormatCheck::Mask);
        }
        if uses(&|effect| is_matte_capable_color_node(&effect.name) && has_window(effect, !shifted))
        {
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
        let shape = match self {
            Self::Fit(index, fit) => {
                let fit = (FIT.iter().zip(fit))
                    .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(value)));
                clip.effects[index].parameters.extend(fit);
                return;
            }
            Self::Crop(shape) => shape,
        };
        // The last one counts.
        let held =
            (clip.effects.iter_mut()).rfind(|effect| effect.name == "reframe" && may_apply(effect));
        if let Some(held) = held {
            (held.parameters).insert(SHAPE.to_owned(), ParamValue::Integer(shape));
            return;
        }
        clip.effects.push(crop(unused_id(&clip.effects), shape));
    }
}

/// One past the last, or the first gap when there is nothing past it.
fn unused_id(effects: &[Effect]) -> EffectId {
    let used: BTreeSet<_> = effects.iter().map(|effect| effect.id.0).collect();
    let next = used.last().map_or(Some(1), |last| last.checked_add(1));
    let id = next.or_else(|| (1..u64::MAX).find(|id| !used.contains(id)));
    EffectId(id.unwrap_or(u64::MAX))
}

fn remedies(
    layers: &[Layer<'_>],
    mattes: &[MattePair],
) -> BTreeMap<Key, Result<Remedy, CannotCrop>> {
    let mut remedies: Vec<_> = layers.iter().map(Layer::remedy).collect();
    for group in matte_groups(mattes) {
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
        if !layer.resized() || layer.redrawn() || !layer.clip.content.references_asset() {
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
    if (clip.effects.iter()).any(|effect| effect.name == "reframe" && may_apply(effect)) {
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
    // Too thin to keep its shape.
    if width == 0 || height == 0 {
        return None;
    }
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

/// A motion track is tied to the frame it was made in, so its layers no longer
/// follow it.
fn track_checks(
    document: &Document,
    layers: &[Layer<'_>],
    checks: &mut BTreeSet<(CompositeId, ClipId, FormatCheck)>,
) {
    let resized: BTreeSet<_> = (layers.iter())
        .filter(|layer| layer.resized())
        .map(Layer::key)
        .collect();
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

fn varies(curve: &crate::AutomationCurve) -> bool {
    let mut keys = curve.keyframes.iter().map(|key| key.value);
    keys.next()
        .is_some_and(|first| keys.any(|key| key != first))
}

/// Only the transform is passed on to children.
fn moves(clip: &Clip) -> bool {
    view_curves(clip, "transform").any(varies)
}

fn view_effects<'a>(clip: &'a Clip, name: &'a str) -> impl Iterator<Item = &'a Effect> {
    clip.effects
        .iter()
        .filter(move |effect| effect.name == name && may_apply(effect))
}

fn view_curves<'a>(
    clip: &'a Clip,
    name: &'a str,
) -> impl Iterator<Item = &'a crate::AutomationCurve> {
    view_effects(clip, name)
        .flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
}

/// Reframe and the dimensions measured by `ShapeLook::size_in` affect the
/// drawing's placement. Colour keys, for example, do not.
fn drawing_curves(clip: &Clip) -> impl Iterator<Item = &crate::AutomationCurve> {
    let height = if matches!(clip.content, ClipContent::Shape(kind) if kind.is_line()) {
        crate::SHAPE_OUTLINE_WIDTH
    } else {
        crate::SHAPE_HEIGHT
    };
    let dimensions = [crate::SHAPE_WIDTH, height]
        .into_iter()
        .filter_map(|name| crate::shape_effect(clip)?.keyframes.get(name));
    dimensions.chain(view_curves(clip, "reframe"))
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
    // Keys replace the stored count.
    let count = window_count_parameter(&effect.name);
    let keys = effect.keyframes.get(count);
    let windows = keys
        .and_then(|curve| curve.keyframes.iter().map(|key| key.value).max())
        .or_else(|| effect.static_integer_parameter(count));
    let windows = windows.map_or(0, |count| usize::try_from(count).unwrap_or(0));
    let names = |window| {
        if effect.name == "mask" {
            mask_window_parameter_names(window)
        } else {
            matte_window_parameter_names(window)
        }
    };
    (effect.name == "mask" || set("matte_enabled"))
        && (0..windows.min(crate::MATTE_WINDOW_LIMIT)).any(|window| {
            !turned
                || names(window).is_some_and(|names| {
                    names
                        .iter()
                        .any(|n| n.ends_with("rotation_centidegrees") && set(n))
                })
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

impl Clip {
    /// The top left and size of the source region that Reframe shows at
    /// clip-local frame `at`, as fractions of the source width and height.
    /// Pass the width divided by the height of the uncropped picture.
    #[must_use]
    pub fn reframe_window(&self, at: TimeCode, source_aspect: f64) -> ([f64; 2], [f64; 2]) {
        View::of(self, at).window(source_aspect)
    }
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

    /// The middle of the layer, from the middle of the frame, and its size,
    /// after its parents carried it. A shape uses its drawn size at `at`.
    fn place(
        self,
        clip: &Clip,
        at: TimeCode,
        frame: (u32, u32),
        carrier: Affine,
    ) -> ([i64; 2], [i64; 2]) {
        let drawn = match clip.content {
            ClipContent::Shape(kind) => Some(ShapeLook::at(clip, at).size_in(kind, frame)),
            _ => None,
        };
        let frame = pixels(frame);
        // A shape is measured by the drawing inside the layer. Other
        // pictures are measured by the layer that the crop fills.
        let map = if drawn.is_some() {
            self.map(frame[0] / frame[1], frame)
        } else {
            Self { crop: None, ..self }.map(1.0, frame)
        };
        let whole = carrier.after(map);
        (whole.apply([0.5; 2]).map(rounded), {
            let lengths = whole.lengths();
            let scaled = drawn.map_or(lengths, |drawn| {
                [0, 1].map(|axis| lengths[axis] * drawn[axis] / frame[axis])
            });
            scaled.map(rounded)
        })
    }

    fn window(&self, picture: f64) -> ([f64; 2], [f64; 2]) {
        let Some(crop) = self.crop.filter(|_| picture.is_finite() && picture > 0.0) else {
            return ([0.0; 2], [1.0; 2]);
        };
        let part = [(crop / picture).min(1.0), (picture / crop).min(1.0)];
        let start = [0, 1].map(|axis| {
            (self.focus[axis] - part[axis] / 2.0).clamp(0.0, (1.0 - part[axis]).max(0.0))
        });
        (start, part)
    }

    /// From a picture of this shape, 0 to 1 each way, to pixels from the middle
    /// of a frame.
    fn map(&self, picture: f64, frame: [f64; 2]) -> Affine {
        let (start, part) = self.window(picture);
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
