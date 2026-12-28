//! Placing an independent copy of a lower third, with its own words and colours.

use std::collections::BTreeMap;

use kinewright_core::{
    COMPOSITE_NAME_MAX_BYTES, Clip, ClipContent, ClipId, CompositeId, CompositeShot, Document,
    Effect, MAIN_TIMELINE, OpError, Operation, ParamValue, SolidColor, TemplateField,
    TemplateFields, TimeCode, TitleParameterKind, Track, TrackId, TrackKind,
    drop_unused_mask_windows, title_parameter_descriptor,
};

mod built_in;
mod overlap;
mod shape;
mod table;
mod timing;

pub use built_in::{built_in_hold, built_in_name, built_in_template, plan_built_in};
pub use overlap::TextOverlap;
pub use table::fill_from_table;
pub(crate) use table::named_part;
pub use timing::{Hold, HoldError, hold, hold_with_fields};

/// The most tracks, layers, effects and markers one shot can have together.
/// Core checks the whole project after each step, so this bounds the wait.
const MAX_PARTS: usize = 128;

/// One value a copy can change, named by the layer in the original shot.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum Field {
    Text {
        clip: ClipId,
        #[serde(rename = "text")]
        value: String,
    },
    Color {
        clip: ClipId,
        #[serde(rename = "color")]
        value: SolidColor,
    },
    /// The colour of a shape's outline.
    Outline {
        clip: ClipId,
        #[serde(rename = "outline")]
        value: SolidColor,
    },
}

/// What a field changes: a layer, or the outline of one that is a shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Part {
    pub clip: ClipId,
    pub outline: bool,
}

impl Part {
    /// A layer's own words or colour.
    const fn own(clip: ClipId) -> Self {
        Self {
            clip,
            outline: false,
        }
    }

    const fn of(field: &TemplateField) -> Self {
        Self {
            clip: field.clip,
            outline: field.outline,
        }
    }
}

impl Field {
    #[must_use]
    pub const fn part(&self) -> Part {
        let (clip, outline) = match self {
            Self::Text { clip, .. } | Self::Color { clip, .. } => (*clip, false),
            Self::Outline { clip, .. } => (*clip, true),
        };
        Part { clip, outline }
    }
}

/// The changes to a shot, by what they change.
type Changes<'a> = BTreeMap<Part, &'a Field>;

/// One atomic edit that adds the copy and shows it on the main timeline.
#[derive(Debug)]
pub struct Plan {
    pub operations: Vec<Operation>,
    /// The new shot.
    pub composite: CompositeId,
    /// The clip that shows the new shot on the main timeline.
    pub clip: ClipId,
    /// The main timeline track that clip is on.
    pub track: TrackId,
    pub creates_track: bool,
    /// The length of the new shot and of the clip that shows it.
    pub duration: TimeCode,
    /// Pairs of titles that the new words push into each other. Those that
    /// overlap on the first still frame come before those that only do so while
    /// something moves. None of them stops the copy from being placed.
    ///
    /// No pairs does not mean that the text is clear. This compares text boxes,
    /// leaves out what it cannot follow, and skips frames in a long or crowded
    /// graphic.
    pub text_overlaps: Vec<TextOverlap>,
    /// Fields of a built-in graphic whose words had to be drawn smaller than
    /// reads well. A copy of a shot never lists any.
    pub tight_text: Vec<String>,
}

/// The values a copy of the shot can change: the fields its author chose, in
/// their order, or every field when the author has not chosen.
///
/// # Errors
///
/// Returns why the shot cannot be copied.
pub fn fields(document: &Document, source: CompositeId) -> Result<Vec<Field>, String> {
    Ok(offered_fields(template(document, source)?))
}

/// The values the author of `shot` offers, in their order.
#[must_use]
pub fn offered_fields(shot: &CompositeShot) -> Vec<Field> {
    match &shot.template_fields {
        TemplateFields::All => layers(shot).flat_map(layer_fields).collect(),
        TemplateFields::Selected(selected) => selected
            .iter()
            .filter_map(|chosen| {
                let layer = layers(shot).find(|clip| clip.id == chosen.clip)?;
                layer_fields(layer).find(|field| field.part() == Part::of(chosen))
            })
            .collect(),
    }
}

/// Every title and colour in the shot, including those its author keeps fixed,
/// from the bottom track up and then in time order.
///
/// # Errors
///
/// Returns why the shot cannot be copied.
pub fn all_fields(document: &Document, source: CompositeId) -> Result<Vec<Field>, String> {
    Ok(layers(template(document, source)?)
        .flat_map(layer_fields)
        .collect())
}

fn layer_fields(layer: &Clip) -> impl Iterator<Item = Field> + use<> {
    let clip = layer.id;
    let fields = match &layer.content {
        ClipContent::Title(title) => {
            let value = title.text.to_string();
            [Some(Field::Text { clip, value }), None]
        }
        ClipContent::Solid(color) => {
            let value = *color;
            [Some(Field::Color { clip, value }), None]
        }
        ClipContent::Shape(kind) => shape::fields(layer, *kind),
        _ => [None, None],
    };
    fields.into_iter().flatten()
}

/// Plan a copy of `source` called `name`, starting at frame `at` of the main
/// timeline. The editor submits the batch to Core, and the agent validates it
/// when preparing an edit plan. Building a draft never applies the batch.
///
/// `changes` replace the text and colours of the layers they name, and every
/// other layer stays as it is. A layer the author kept fixed cannot be changed,
/// and the copy offers the same fields as `source`. With no `track`, the copy
/// goes on the topmost video track, or on a new one above it when that track is
/// not free for the whole length or shapes a clip that plays then.
///
/// With no `duration`, or the length `source` already has, the copy keeps every
/// frame. Any other length adds or removes frames at the end of the still part
/// that [`hold_with_fields`] finds with the new words and colours. All movement
/// keeps its speed.
///
/// # Errors
///
/// Returns why the shot cannot be copied, or which name, change, position or
/// length was refused.
pub fn plan(
    document: &Document,
    source: CompositeId,
    name: &str,
    at: TimeCode,
    track: Option<TrackId>,
    changes: &[Field],
    duration: Option<TimeCode>,
) -> Result<Plan, String> {
    let source_shot = template(document, source)?;
    let by_layer = changes_by_layer(source_shot, changes)?;
    plan_shot(document, source_shot, name, at, track, &by_layer, duration)
}

/// Add `source_shot` to the project as a new shot and show it. It need not be
/// in the project itself.
fn plan_shot(
    document: &Document,
    source_shot: &CompositeShot,
    name: &str,
    at: TimeCode,
    track: Option<TrackId>,
    by_layer: &Changes<'_>,
    duration: Option<TimeCode>,
) -> Result<Plan, String> {
    let name = new_name(document, name)?;
    let mut draft = shape::recolored(source_shot, by_layer);
    let still_start = duration
        .filter(|duration| *duration != source_shot.duration)
        .map(|duration| timing::retime(draft.to_mut(), duration, by_layer))
        .transpose()?;
    let shot = draft.as_ref();
    let existing = destination(document, track, at, shot.duration)?;

    let composite = document
        .next_composite_id()
        .map_err(|error| error.to_string())?;
    let mut clip_ids = document
        .next_clip_id()
        .map_err(|error| error.to_string())?
        .0..=u64::MAX;
    let mut track_ids = document
        .next_track_id()
        .map_err(|error| error.to_string())?
        .0..=u64::MAX;
    let mut next_clip = || clip_ids.next().map(ClipId).ok_or("No clip ids are left.");
    let mut next_track = || {
        track_ids
            .next()
            .map(TrackId)
            .ok_or("No track ids are left.")
    };

    let mut operations = vec![Operation::AddComposite {
        composite,
        name: name.to_owned(),
    }];
    let mut copied = BTreeMap::new();
    let mut copied_tracks = BTreeMap::new();
    for original in video_tracks(shot) {
        let Track {
            id: original,
            kind: _,
            name,
            sync_lock,
            clips,
        } = original;
        let id = next_track()?;
        copied_tracks.insert(*original, id);
        let mut inside = vec![add_video_track(id, name.clone(), *sync_lock)];
        for clip in clips {
            let copy = next_clip()?;
            copied.insert(clip.id, copy);
            copy_layer(clip, copy, id, by_layer, &mut inside)?;
        }
        operations.extend(inside.into_iter().map(|step| step.inside(composite)));
    }
    // Once every track is there to be named.
    operations.extend(layers(shot).filter_map(|layer| {
        let mut matte = layer.track_matte?;
        matte.track = *copied_tracks.get(&matte.track)?;
        let set = Operation::SetClipTrackMatte {
            clip: *copied.get(&layer.id)?,
            matte: Some(matte),
        };
        Some(set.inside(composite))
    }));
    operations.extend(links(shot, &copied).map(|link| link.inside(composite)));
    operations.extend(shot.markers.iter().map(|marker| {
        Operation::AddMarker {
            marker: marker.clone(),
        }
        .inside(composite)
    }));
    if let TemplateFields::Selected(selected) = &shot.template_fields {
        operations.push(Operation::SetTemplateFields {
            composite,
            fields: copied_fields(selected, &copied),
        });
    }

    let clip = next_clip()?;
    let track = if let Some(track) = existing {
        track
    } else {
        let id = next_track()?;
        operations.push(add_video_track(id, None, true));
        id
    };
    operations.push(Operation::AddCompositeClip {
        track,
        composite,
        at,
        source: TimeCode::ZERO..shot.duration,
    });

    Ok(Plan {
        operations,
        composite,
        clip,
        track,
        creates_track: existing.is_none(),
        duration: shot.duration,
        text_overlaps: overlap::text_overlaps(document, shot, by_layer, still_start),
        tight_text: Vec::new(),
    })
}

fn copied_fields(selected: &[TemplateField], copied: &BTreeMap<ClipId, ClipId>) -> TemplateFields {
    TemplateFields::Selected(
        selected
            .iter()
            .filter_map(|field| {
                Some(TemplateField {
                    clip: *copied.get(&field.clip)?,
                    name: field.name.clone(),
                    outline: field.outline,
                })
            })
            .collect(),
    )
}

fn add_video_track(id: TrackId, name: Option<String>, sync_lock: bool) -> Operation {
    Operation::AddTrack {
        track: Track {
            id,
            kind: TrackKind::Video,
            name,
            sync_lock,
            clips: Vec::new(),
        },
    }
}

fn video_tracks(shot: &CompositeShot) -> impl Iterator<Item = &Track> {
    shot.tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
}

fn layers(shot: &CompositeShot) -> impl Iterator<Item = &Clip> {
    video_tracks(shot).flat_map(|track| &track.clips)
}

fn template(document: &Document, source: CompositeId) -> Result<&CompositeShot, String> {
    if document.timeline_id() != MAIN_TIMELINE {
        return Err("Go back to the main timeline to add a copy of a shot.".into());
    }
    let shot = document
        .composite(source)
        .ok_or("This shot is no longer in the project.")?;
    // Named in full so a new field cannot be left out of copies unnoticed. The
    // mix is left out on purpose, because nothing in the shot makes a sound.
    let CompositeShot {
        id: _,
        name: _,
        tracks,
        markers,
        audio_mix: _,
        fps,
        resolution,
        duration: _,
        template_fields: _,
    } = shot;
    if *fps != document.fps || *resolution != document.resolution {
        return Err(
            "This shot has a different frame size or frame rate from the main timeline.".into(),
        );
    }
    if tracks
        .iter()
        .any(|track| track.kind == TrackKind::Audio && !track.clips.is_empty())
    {
        return Err("This shot has sound. Only shots made of graphics can be copied.".into());
    }
    let parts = layers(shot).fold(tracks.len() + markers.len(), |parts, clip| {
        parts + 1 + clip.effects.len()
    });
    if parts > MAX_PARTS {
        return Err(format!(
            "This shot has {parts} tracks, layers, effects and markers. The limit for a copy is {MAX_PARTS}."
        ));
    }
    for clip in layers(shot) {
        check_layer(clip)?;
    }
    if !layers(shot)
        .any(|clip| matches!(clip.content, ClipContent::Title(_) | ClipContent::Shape(_)))
    {
        return Err("This shot has no title or shape to change.".into());
    }
    if document.motion_tracks.values().any(|track| {
        track.timeline == source && (track.source_clip.is_some() || !track.followers.is_empty())
    }) {
        return Err(
            "A layer in this shot is linked to a motion track, and a copy would lose the link."
                .into(),
        );
    }
    Ok(shot)
}

/// Links between the copies of layers, with the offsets of the originals.
fn links<'a>(
    shot: &'a CompositeShot,
    copied: &'a BTreeMap<ClipId, ClipId>,
) -> impl Iterator<Item = Operation> + 'a {
    layers(shot).filter_map(|layer| {
        let link = layer.parent.as_deref()?;
        let parent = match link.clip {
            Some(parent) => Some(*copied.get(&parent)?),
            None => None,
        };
        Some(Operation::SetClipParent {
            clip: *copied.get(&layer.id)?,
            parent,
            keep_at: None,
            offset: Some(link.offset),
        })
    })
}

fn check_layer(clip: &Clip) -> Result<(), String> {
    match clip.content {
        ClipContent::Title(_)
        | ClipContent::Solid(_)
        | ClipContent::Shape(_)
        | ClipContent::Model(_)
        | ClipContent::Particles(_)
        | ClipContent::Adjustment => {}
        ClipContent::Media | ClipContent::SampleAudio(_) | ClipContent::Freeze(_) => {
            return Err(format!(
                "Layer {} shows a media file. Only titles, solids, shapes, models, particles and adjustment layers can be copied.",
                clip.id
            ));
        }
        ClipContent::Composite(_) => {
            return Err(format!(
                "Layer {} shows another shot. Only titles, solids, shapes, models, particles and adjustment layers can be copied.",
                clip.id
            ));
        }
    }
    if clip.link.is_some() {
        return Err(format!(
            "Layer {} is linked to another clip. Unlink it before copying the shot.",
            clip.id
        ));
    }
    // Everything `plan` and `copy_layer` carry over. Any other setting shows up here as
    // a difference. Core ignores the asset of a layer that shows no media.
    let kept = Clip {
        asset: clip.asset,
        effects: clip.effects.clone(),
        transition_in: clip.transition_in.clone(),
        enabled: clip.enabled,
        enabled_curve: clip.enabled_curve.clone(),
        blend_mode: clip.blend_mode,
        track_matte: clip.track_matte,
        parent: clip.parent.clone(),
        ..Clip::showing(
            clip.id,
            clip.content.clone(),
            clip.source_range.clone(),
            clip.timeline_start,
        )
    };
    if kept != *clip {
        return Err(format!(
            "Layer {} has a setting that a copy cannot keep.",
            clip.id
        ));
    }
    Ok(())
}

/// Recreate one layer as clip `id` on `track`, inside the new shot.
fn copy_layer(
    clip: &Clip,
    id: ClipId,
    track: TrackId,
    changes: &Changes<'_>,
    operations: &mut Vec<Operation>,
) -> Result<(), String> {
    let change = changes.get(&Part::own(clip.id)).copied();
    let at = clip.timeline_start;
    let duration = clip
        .source_range
        .end
        .checked_sub(clip.source_range.start)
        .ok_or_else(|| format!("Layer {} has no valid length.", clip.id))?;
    let mut effects = clip.effects.clone();
    effects.iter_mut().for_each(drop_unused_mask_windows);
    match &clip.content {
        ClipContent::Title(title) => {
            operations.push(Operation::AddTitle {
                track,
                at,
                duration,
                title: title.clone(),
            });
            // Core refits a word reveal when text changes on an existing title.
            if let Some(Field::Text { value, .. }) = change
                && value.as_str() != title.text.as_ref()
            {
                operations.push(Operation::SetTitleParam {
                    clip: id,
                    name: "text".to_owned(),
                    value: ParamValue::Text(value.clone()),
                });
            }
        }
        ClipContent::Solid(color) => operations.push(Operation::AddSolidClip {
            track,
            timeline_start: at,
            duration,
            color: match change {
                Some(Field::Color { value, .. }) => *value,
                _ => *color,
            },
        }),
        ClipContent::Adjustment => operations.push(Operation::AddAdjustmentClip {
            track,
            timeline_start: at,
            duration,
            effects: std::mem::take(&mut effects),
        }),
        ClipContent::Shape(shape) => operations.push(Operation::AddShapeClip {
            track,
            timeline_start: at,
            duration,
            shape: *shape,
            effects: std::mem::take(&mut effects),
        }),
        ClipContent::Model(_) | ClipContent::Particles(_) => copy_animated_layer(
            clip,
            id,
            track,
            duration,
            std::mem::take(&mut effects),
            operations,
        )?,
        ClipContent::Media
        | ClipContent::SampleAudio(_)
        | ClipContent::Freeze(_)
        | ClipContent::Composite(_) => {
            return check_layer(clip);
        }
    }
    operations
        .extend((effects.into_iter()).map(|effect| Operation::AddEffect { clip: id, effect }));
    if let Some(transition) = &clip.transition_in {
        operations.push(Operation::AddTransition {
            clip: id,
            transition: transition.clone(),
        });
    }
    if !clip.enabled {
        operations.push(Operation::SetClipEnabled {
            clip: id,
            enabled: false,
        });
    }
    if clip.enabled_curve.is_some() {
        operations.push(Operation::SetClipEnabledCurve {
            clip: id,
            curve: clip.enabled_curve.as_deref().cloned(),
        });
    }
    if !clip.blend_mode.is_normal() || matches!(clip.content, ClipContent::Particles(_)) {
        operations.push(Operation::SetClipBlendMode {
            clip: id,
            blend_mode: clip.blend_mode,
        });
    }
    Ok(())
}

/// Preserve elapsed source time with a trim, then move the layer back.
/// The trim subtracts the source offset from ordinary keys, so add it first.
fn copy_animated_layer(
    clip: &Clip,
    id: ClipId,
    track: TrackId,
    duration: TimeCode,
    mut effects: Vec<Effect>,
    operations: &mut Vec<Operation>,
) -> Result<(), String> {
    let start = clip.source_range.start;
    if start != TimeCode::ZERO {
        for effect in &mut effects {
            let curves = effect
                .keyframes
                .values_mut()
                .chain(&mut effect.enabled_curve);
            for curve in curves.filter(|curve| curve.motion.is_none()) {
                for key in &mut curve.keyframes {
                    key.at = key
                        .at
                        .checked_add(start)
                        .ok_or("Layer keys exceed the timeline.")?;
                }
            }
        }
    }
    operations.push(match &clip.content {
        ClipContent::Model(model) => Operation::AddModelClip {
            track,
            timeline_start: clip.timeline_start,
            duration,
            model_asset: model.asset(),
            effects,
        },
        ClipContent::Particles(preset) => Operation::AddParticleClip {
            track,
            timeline_start: clip.timeline_start,
            duration,
            preset: *preset,
            effects,
        },
        _ => unreachable!("only models and particles have an animation clock"),
    });
    if let Some(screen) = clip.content.model_screen() {
        operations.push(Operation::SetModelScreen {
            clip: id,
            screen: Some(screen.clone()),
        });
    }
    if let Some(camera) = clip.content.model_camera() {
        operations.push(Operation::SetModelCamera {
            clip: id,
            camera: Some(camera.clone()),
        });
    }
    if start != TimeCode::ZERO {
        operations.push(Operation::TrimClip {
            clip: id,
            new_source: clip.source_range.clone(),
        });
        operations.push(Operation::MoveClip {
            clip: id,
            to_track: track,
            to: clip.timeline_start,
        });
    }
    Ok(())
}

fn new_name<'a>(document: &Document, name: &'a str) -> Result<&'a str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name the new shot.".into());
    }
    if name.len() > COMPOSITE_NAME_MAX_BYTES {
        return Err(format!(
            "Use a shot name of at most {COMPOSITE_NAME_MAX_BYTES} bytes."
        ));
    }
    if document
        .composites
        .iter()
        .any(|shot| shot.name.trim() == name)
    {
        return Err(format!("There is already a shot called “{name}”."));
    }
    Ok(name)
}

fn changes_by_layer<'a>(shot: &CompositeShot, changes: &'a [Field]) -> Result<Changes<'a>, String> {
    let mut by_layer = BTreeMap::new();
    for change in changes {
        let part = change.part();
        let id = part.clip;
        let layer = layers(shot)
            .find(|clip| clip.id == id)
            .ok_or_else(|| format!("Layer {id} is not in this shot. Start the copy again."))?;
        match (change, &layer.content) {
            (Field::Text { value, .. }, ClipContent::Title(_)) => {
                let TitleParameterKind::Text { maximum_characters } =
                    title_parameter_descriptor("text")
                        .expect("title text descriptor")
                        .kind
                else {
                    unreachable!("title text takes a string")
                };
                if value.chars().count() > maximum_characters {
                    return Err(OpError::TitleTextTooLong {
                        maximum: maximum_characters,
                    }
                    .to_string());
                }
            }
            (Field::Color { .. }, ClipContent::Solid(_) | ClipContent::Shape(_)) => {}
            (Field::Outline { .. }, ClipContent::Shape(kind)) if !kind.is_line() => {}
            (Field::Text { .. }, _) => {
                return Err(format!("Layer {id} is not a title. Start the copy again."));
            }
            (Field::Color { .. }, _) => {
                return Err(format!(
                    "Layer {id} is not a solid colour or a shape. Start the copy again."
                ));
            }
            (Field::Outline { .. }, _) => {
                return Err(format!(
                    "Layer {id} has no outline colour of its own. Start the copy again."
                ));
            }
        }
        if let TemplateFields::Selected(selected) = &shot.template_fields
            && !selected.iter().any(|field| Part::of(field) == part)
        {
            return Err(format!("Layer {id} is fixed in this template."));
        }
        if by_layer.insert(part, change).is_some() {
            return Err(format!("Layer {id} is changed more than once."));
        }
    }
    Ok(by_layer)
}

fn destination(
    document: &Document,
    requested: Option<TrackId>,
    at: TimeCode,
    duration: TimeCode,
) -> Result<Option<TrackId>, String> {
    if at < TimeCode::ZERO {
        return Err("The copy cannot start before frame 0.".into());
    }
    let end = at
        .checked_add(duration)
        .ok_or("The copy would run past the last timeline frame.")?;
    let Some(id) = requested else {
        return Ok(document
            .tracks
            .iter()
            .rev()
            .find(|track| track.kind == TrackKind::Video)
            .filter(|track| (document.timeline()).has_room_for_a_layer(track, &(at..end)))
            .map(|track| track.id));
    };
    let track = document
        .tracks
        .iter()
        .find(|track| track.id == id)
        .ok_or_else(|| format!("Track {id} is not on the main timeline."))?;
    if track.kind != TrackKind::Video {
        return Err(format!("Track {id} is not a video track."));
    }
    let is_free = track.clips.iter().all(|clip| {
        clip.timeline_start >= end
            || document
                .clip_duration(clip)
                .ok()
                .and_then(|duration| clip.timeline_start.checked_add(duration))
                .is_some_and(|clip_end| clip_end <= at)
    });
    if !is_free {
        return Err(format!(
            "Track {id} already has a clip between frames {at} and {end}."
        ));
    }
    Ok(Some(id))
}

#[cfg(test)]
mod tests;
