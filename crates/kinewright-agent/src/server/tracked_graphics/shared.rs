use kinewright_core::{
    EffectId, MASK_WINDOW_COUNT_PARAMETER, MotionFollower, MotionTarget, MotionTrack,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    Analysis, Clip, ClipContent, ClipId, Correction, Document, GraphicPlan, Operation, Sample,
    TimeCode, TimelineRevision, TrackGraphicArgs, TrackMotion, TrackingInput, TrackingProgress,
    check_framing, covers, graphic_keys, graphic_target, motion_clip, track,
};

mod centres;
pub(in crate::server) mod tools;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Graphic { motion: TrackMotion },
    Mask { effect: EffectId },
    MatteWindow { effect: EffectId, window: u8 },
    MaskWindow { effect: EffectId, window: u8 },
}

pub fn tracks(document: &Document) -> impl Iterator<Item = (&str, &MotionTrack)> {
    document.motion_tracks.iter().filter_map(|(name, path)| {
        (path.timeline == document.timeline_id()).then_some((name.as_str(), path))
    })
}

fn lookup<'a>(document: &'a Document, name: &str) -> Result<&'a MotionTrack, String> {
    document
        .motion_tracks
        .get(name)
        .filter(|path| path.timeline == document.timeline_id())
        .ok_or_else(|| format!("No motion track named ‘{name}’ on this timeline."))
}

fn clip_in(document: &Document, id: ClipId) -> Result<&Clip, String> {
    motion_clip(document, id)
        .map(|(clip, _)| clip)
        .map_err(|error| error.to_string())
}

fn bounds(path: &MotionTrack) -> Result<(TimeCode, TimeCode), String> {
    path.first_last_frames()
        .ok_or_else(|| "This track has no samples.".into())
}

fn source_layers<'a>(
    document: &'a Document,
    clip: &Clip,
) -> Result<Vec<&'a kinewright_core::CompositeShot>, String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = Vec::from_iter(clip.content.pictured_shot());
    let mut shots = Vec::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            let shot = document
                .composite(id)
                .ok_or("The tracked shot is missing.")?;
            pending.extend(
                shot.tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .filter_map(|c| c.content.pictured_shot()),
            );
            shots.push(shot);
        }
    }
    Ok(shots)
}

fn linked_names(target: MotionTarget) -> Result<Vec<&'static str>, String> {
    Ok(match target {
        MotionTarget::Graphic { motion } => super::channels(motion).to_vec(),
        MotionTarget::Mask => centres::names("mask", None)?.to_vec(),
        MotionTarget::MatteWindow { window } => centres::names("", Some(window))?.to_vec(),
        MotionTarget::MaskWindow { window } => centres::names("mask", Some(window))?.to_vec(),
    })
}

pub(crate) fn linked_keys_changed(before: &Document, after: &Document) -> bool {
    fn effect<'a>(doc: &'a Document, link: &MotionFollower) -> Option<&'a kinewright_core::Effect> {
        doc.every_clip()
            .find(|clip| clip.id == link.clip)?
            .effects
            .iter()
            .find(|effect| effect.id == link.effect)
    }
    before
        .motion_tracks
        .values()
        .flat_map(|track| &track.followers)
        .any(|link| {
            let (Some(old), Some(new), Ok(names)) = (
                effect(before, link),
                effect(after, link),
                linked_names(link.target),
            ) else {
                return true;
            };
            names
                .into_iter()
                .any(|name| old.keyframes.get(name) != new.keyframes.get(name))
        })
}

fn linked_curves<'a>(
    clip: &'a Clip,
    link: &MotionFollower,
) -> Result<Vec<(&'static str, &'a kinewright_core::AutomationCurve)>, String> {
    let effect = clip
        .effects
        .iter()
        .find(|effect| effect.id == link.effect)
        .ok_or("The linked effect was removed.")?;
    let names = linked_names(link.target)?;
    let mut curves = Vec::with_capacity(names.len());
    for name in names {
        curves.push((
            name,
            effect
                .keyframes
                .get(name)
                .ok_or("A linked curve was cleared.")?,
        ));
    }
    Ok(curves)
}

fn signature(
    document: &Document,
    id: ClipId,
    follower: Option<&MotionFollower>,
) -> Result<String, String> {
    let clip = clip_in(document, id)?;
    let layers = if follower.is_none() {
        source_layers(document, clip)?
    } else {
        Vec::new()
    };
    let mut sources = std::collections::BTreeSet::new();
    for c in
        std::iter::once(clip).chain(layers.iter().flat_map(|s| &s.tracks).flat_map(|t| &t.clips))
    {
        if c.content.references_asset() {
            sources.insert(c.asset);
        }
    }
    let assets: Vec<_> = sources
        .into_iter()
        .filter_map(|id| document.asset(id))
        .map(|a| {
            (
                a.id,
                &a.source_fingerprint,
                (!a.source_fingerprint.is_verified()).then_some(&a.path),
                a.fps,
                a.resolution,
            )
        })
        .collect();
    let transforms: Vec<_> = clip
        .effects
        .iter()
        .filter(|effect| {
            matches!(effect.name.as_str(), "transform" | "corner_pin")
                || (follower.is_none() && matches!(effect.name.as_str(), "reframe" | "crop"))
        })
        .collect();
    let mut controls = Vec::new();
    let mut curves = Vec::new();
    if let Some(link) = follower {
        curves = linked_curves(clip, link)?;
        if !matches!(link.target, MotionTarget::Graphic { .. }) {
            let mut layer = Some((
                clip.enabled,
                &clip.enabled_curve,
                centres::spatial_transition(clip),
            ));
            // A mask is replaced by a later one, so every mask counts.
            let on_mask = !matches!(link.target, MotionTarget::MatteWindow { .. });
            for node in &clip.effects {
                if node.id == link.effect || (on_mask && node.name == "mask") {
                    let mut switches = vec![
                        "bypass",
                        "matte_enabled",
                        "matte_window_count",
                        "matte_mix_basis_points",
                    ];
                    // Left out while absent, so earlier signatures still match.
                    let count = MASK_WINDOW_COUNT_PARAMETER;
                    if node.parameters.contains_key(count) || node.keyframes.contains_key(count) {
                        switches.push(count);
                    }
                    let activation: Vec<_> = switches
                        .into_iter()
                        .map(|name| (node.parameters.get(name), node.keyframes.get(name)))
                        .collect();
                    controls.push((
                        layer.take(),
                        node.id,
                        &node.name,
                        node.enabled,
                        &node.enabled_curve,
                        activation,
                    ));
                }
            }
        }
    }
    let mut encoded = serde_json::to_vec(&(
        document.resolution,
        document.fps,
        id,
        clip.asset,
        (assets, layers),
        follower.is_none().then_some((
            &clip.content,
            &clip.transition_in,
            clip.enabled,
            &clip.enabled_curve,
        )),
        clip.timeline_start,
        &clip.source_range,
        clip.speed_percent,
        transforms,
        (controls, curves),
    ))
    .map_err(|e| e.to_string())?;
    // Added after the rest, so tracks made before a speed could change match.
    if let Some(remap) = &clip.time_remap {
        serde_json::to_writer(&mut encoded, remap).map_err(|e| e.to_string())?;
    }
    Ok(kinewright_media::sha256_bytes(&encoded))
}

#[must_use]
pub fn source_current(document: &Document, path: &MotionTrack) -> bool {
    path.timeline == document.timeline_id()
        && path.source_clip.is_some_and(|id| {
            signature(document, id, None).is_ok_and(|value| value == path.source_signature)
        })
}

#[must_use]
pub fn follower_current(document: &Document, link: &MotionFollower) -> bool {
    signature(document, link.clip, Some(link)).is_ok_and(|value| value == link.signature)
}

fn source(document: &Document, path: &MotionTrack) -> Result<ClipId, String> {
    path.source_clip
        .filter(|_| source_current(document, path))
        .ok_or_else(|| {
            "The tracked source changed or was removed. Restore it or track the subject again. \
             Detach to keep existing keys."
                .into()
        })
}

fn supports(path: &MotionTrack, motion: TrackMotion) -> bool {
    (!motion.scale() || path.motion.scale()) && (!motion.rotation() || path.motion.rotation())
}

fn overlap(
    document: &Document,
    path: &MotionTrack,
    clip: &Clip,
) -> Result<(TimeCode, TimeCode), String> {
    let (first, last) = bounds(path)?;
    let duration = document.clip_duration(clip).map_err(|e| e.to_string())?;
    let end = clip
        .timeline_start
        .checked_add(duration)
        .ok_or("Clip end exceeds the timeline.")?;
    let first = first.max(clip.timeline_start);
    let last = last.min(TimeCode(end.0 - 1));
    if first >= last || matches!(clip.content, ClipContent::Adjustment) {
        return Err(
            "Choose a picture clip that overlaps the motion track by at least two frames.".into(),
        );
    }
    Ok((first, last))
}

#[must_use]
pub fn targets(document: &Document, path: &MotionTrack, id: ClipId) -> Vec<Target> {
    let Ok(clip) = clip_in(document, id) else {
        return Vec::new();
    };
    let Ok((first, _)) = overlap(document, path, clip) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    if Some(id) != path.source_clip {
        for motion in [
            TrackMotion::PositionScaleRotation,
            TrackMotion::PositionScale,
            TrackMotion::PositionRotation,
            TrackMotion::Position,
        ] {
            if supports(path, motion) {
                targets.push(Target::Graphic { motion });
            }
        }
    }
    targets.extend(centres::targets(
        clip,
        TimeCode(first.0 - clip.timeline_start.0),
    ));
    targets.retain(|&choice| linked_owner(document, id, choice).is_none());
    targets
}

/// The Inspector must not overwrite a saved follower, even one whose keys
/// have been edited since it was attached.
pub(in crate::server) fn check_colour_window(
    document: &Document,
    clip: &Clip,
    effect: &kinewright_core::Effect,
    window: u8,
    first: TimeCode,
    last: TimeCode,
) -> Result<(), String> {
    let target = Target::MatteWindow {
        effect: effect.id,
        window,
    };
    if linked_owner(document, clip.id, target).is_some() {
        return Err("Detach the follower in Saved tracks first.".into());
    }
    centres::check_target(clip, effect, Some(window), first, last)
        .map_err(|_| "Keep the clip, correction and window active throughout the range.")?;
    centres::check_geometry(clip, first, last).map_err(|_| {
        "Choose a range with a fixed layer transform and no spatial transition.".into()
    })
}

fn check_owner(document: &Document, clip: ClipId, choice: Target) -> Result<(), String> {
    if let Some(owner) = linked_owner(document, clip, choice) {
        return Err(format!(
            "Clip {clip} already follows ‘{owner}’. Detach that follower first."
        ));
    }
    Ok(())
}

fn linked_owner(document: &Document, clip: ClipId, choice: Target) -> Option<&str> {
    tracks(document).find_map(|(name, path)| {
        path.followers
            .iter()
            .any(|link| {
                link.clip == clip
                    && (matches!(choice, Target::Graphic { .. })
                        || matches!(link.target, MotionTarget::Graphic { .. })
                        || target(link) == choice)
            })
            .then_some(name)
    })
}

fn clipped(path: &MotionTrack, first: TimeCode, last: TimeCode) -> Result<GraphicPlan, String> {
    let mut plan = GraphicPlan {
        samples: path.samples.clone(),
        operations: Vec::new(),
    };
    let boundaries = [first, last].map(|frame| (frame, plan.pose_at(frame)));
    for (frame, pose) in boundaries {
        if let Err(index) = plan.samples.binary_search_by_key(&frame, |s| s.frame) {
            let pose = pose.ok_or("Missing motion at the clip boundary.")?;
            plan.samples.insert(
                index,
                Sample {
                    frame,
                    center: pose.center,
                    scale_basis_points: pose.scale_basis_points,
                    rotation_centidegrees: pose.rotation_centidegrees,
                    ..plan.samples[index - 1].clone()
                },
            );
        }
    }
    plan.samples.retain(|s| (first..=last).contains(&s.frame));
    Ok(plan)
}

fn relative_pose(samples: &mut [Sample], motion: TrackMotion) -> Result<(), String> {
    let scale = u64::from(samples[0].scale_basis_points);
    let angle = samples[0].rotation_centidegrees;
    for sample in samples {
        sample.scale_basis_points = if motion.scale() {
            let scaled = u64::from(sample.scale_basis_points) * 10_000 + scale / 2;
            scaled
                .checked_div(scale)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("Invalid relative scale.")?
        } else {
            10_000
        };
        sample.rotation_centidegrees = if motion.rotation() {
            sample
                .rotation_centidegrees
                .checked_sub(angle)
                .ok_or("Invalid relative rotation.")?
        } else {
            0
        };
    }
    Ok(())
}

fn keys(
    document: &Document,
    path: &MotionTrack,
    clip: &Clip,
    target: Target,
    replace: bool,
) -> Result<(MotionFollower, Vec<Operation>), String> {
    let (first, last) = overlap(document, path, clip)?;
    let source = path.source_clip.ok_or("Missing source.")?;
    if source != clip.id {
        check_framing(document, source, clip.id, first, last)?;
    }
    let mut plan = clipped(path, first, last)?;
    let (effect, target, ops) = match target {
        Target::Graphic { motion } => {
            if source == clip.id || !supports(path, motion) {
                return Err("Choose another graphic and channels measured by this track.".into());
            }
            let range = (first.0 - clip.timeline_start.0)..(last.0 - clip.timeline_start.0 + 1);
            let resolved = graphic_target(document, clip, motion, replace, range)?;
            relative_pose(&mut plan.samples, motion)?;
            let ops = graphic_keys(document, clip, &resolved, motion, &plan)?;
            (resolved.effect_id, MotionTarget::Graphic { motion }, ops)
        }
        Target::Mask { effect }
        | Target::MatteWindow { effect, .. }
        | Target::MaskWindow { effect, .. } => {
            let (window, kind) = match target {
                Target::MatteWindow { window, .. } => {
                    (Some(window), MotionTarget::MatteWindow { window })
                }
                Target::MaskWindow { window, .. } => {
                    (Some(window), MotionTarget::MaskWindow { window })
                }
                _ => (None, MotionTarget::Mask),
            };
            let node = clip
                .effects
                .iter()
                .find(|e| e.id == effect)
                .ok_or("Missing effect on this clip.")?;
            if (node.name == "mask") == matches!(target, Target::MatteWindow { .. }) {
                return Err("Use mask or mask_window for a mask effect, and matte_window for a colour node.".into());
            }
            let curves = centres::curves(document, clip, node, window, &plan.samples)?;
            let mut ops = Vec::new();
            for (name, curve) in curves {
                if !replace && node.keyframes.contains_key(name) {
                    return Err(format!(
                        "Effect {effect} already animates {name}. Choose Replace to overwrite its centre keys."
                    ));
                }
                ops.push(Operation::SetEffectKeyframes {
                    clip: clip.id,
                    effect,
                    name: name.into(),
                    curve,
                });
            }
            (effect, kind, ops)
        }
    };
    Ok((
        MotionFollower {
            clip: clip.id,
            effect,
            target,
            signature: String::new(),
        },
        ops,
    ))
}

#[must_use]
pub fn target(link: &MotionFollower) -> Target {
    let effect = link.effect;
    match link.target {
        MotionTarget::Graphic { motion } => Target::Graphic { motion },
        MotionTarget::Mask => Target::Mask { effect },
        MotionTarget::MatteWindow { window } => Target::MatteWindow { effect, window },
        MotionTarget::MaskWindow { window } => Target::MaskWindow { effect, window },
    }
}

fn finish(
    document: &Document,
    name: &str,
    mut path: MotionTrack,
    mut ops: Vec<Operation>,
) -> Result<Vec<Operation>, String> {
    let mut candidate = document.clone();
    for op in &ops {
        op.apply_to_unpublished(&mut candidate)
            .map_err(|e| e.to_string())?;
    }
    for link in &mut path.followers {
        if link.signature.is_empty() {
            link.signature = signature(&candidate, link.clip, Some(link))?;
        }
    }
    let op = Operation::SetMotionTrack {
        name: name.into(),
        track: Some(Box::new(path)),
    };
    op.apply_to_unpublished(&mut candidate)
        .map_err(|e| e.to_string())?;
    ops.push(op);
    Ok(ops)
}

/// Check a proposed project track before starting analysis.
///
/// # Errors
/// Refuses invalid or duplicate names, a full project or a graphic already linked to a track.
pub fn check_save(
    document: &Document,
    name: &str,
    graphic: ClipId,
    motion: TrackMotion,
) -> Result<(), String> {
    MotionTrack::validate_name(name)?;
    if document.motion_tracks.contains_key(name) {
        return Err(format!("A motion track named ‘{name}’ already exists."));
    }
    if document.motion_tracks.len() >= MotionTrack::PROJECT_LIMIT {
        return Err("The project is full. Delete an unused motion track first.".into());
    }
    check_owner(document, graphic, Target::Graphic { motion })
}

/// Save a reviewed result and link its original graphic in the same edit.
///
/// # Errors
/// Refuses a stale review, duplicate name or invalid track.
pub fn save(
    document: &Document,
    revision: TimelineRevision,
    name: &str,
    args: &TrackGraphicArgs,
    plan: &GraphicPlan,
) -> Result<Vec<Operation>, String> {
    if revision != args.expected_revision {
        return Err("Timeline changed. Track the graphic again.".into());
    }
    check_save(document, name, args.graphic_clip, args.motion)?;
    let clip = clip_in(document, args.graphic_clip)?;
    let duration = document.clip_duration(clip).map_err(|e| e.to_string())?;
    let frames = TrackingInput::from(args).frames(clip.timeline_start, duration)?;
    if !plan.samples.iter().map(|s| s.frame).eq(frames)
        || !super::sources(document, args.graphic_clip).contains(&args.source_clip)
    {
        return Err("Review a new track for this source and graphic.".into());
    }
    let path = MotionTrack {
        timeline: document.timeline_id(),
        source_clip: Some(args.source_clip),
        source_signature: signature(document, args.source_clip, None)?,
        center: args.center,
        box_size: args.box_size,
        step_frames: args.step_frames,
        corrections: args.corrections.clone(),
        motion: args.motion,
        samples: plan.samples.clone(),
        followers: Vec::new(),
    };
    let (link, ops) = keys(
        document,
        &path,
        clip,
        Target::Graphic {
            motion: args.motion,
        },
        args.replace,
    )?;
    if ops != plan.operations {
        return Err("The reviewed graphic changed. Track it again.".into());
    }
    finish_with_link(document, name, path, link, ops)
}

fn finish_with_link(
    document: &Document,
    name: &str,
    mut path: MotionTrack,
    link: MotionFollower,
    ops: Vec<Operation>,
) -> Result<Vec<Operation>, String> {
    check_owner(document, link.clip, target(&link))?;
    path.followers.push(link);
    finish(document, name, path, ops)
}

/// Apply the saved samples without rendering the source.
///
/// # Errors
/// Refuses missing sources, unavailable channels, conflicting keys and duplicate links.
pub fn attach(
    document: &Document,
    name: &str,
    clip: ClipId,
    target: Target,
    replace: bool,
) -> Result<Vec<Operation>, String> {
    let path = lookup(document, name)?;
    source(document, path)?;
    let (link, ops) = keys(document, path, clip_in(document, clip)?, target, replace)?;
    finish_with_link(document, name, path.clone(), link, ops)
}

/// Unlink one target while preserving its current animation.
///
/// # Errors
/// Refuses a missing track or changed link.
pub fn detach(
    document: &Document,
    name: &str,
    follower: &MotionFollower,
) -> Result<Vec<Operation>, String> {
    let mut path = lookup(document, name)?.clone();
    let index = path
        .followers
        .iter()
        .position(|f| f == follower)
        .ok_or("Follower changed. Review the track again.")?;
    path.followers.remove(index);
    finish(document, name, path, Vec::new())
}

/// Remove an unused motion track.
///
/// # Errors
/// Refuses a missing track or one with linked targets.
pub fn remove(document: &Document, name: &str) -> Result<Vec<Operation>, String> {
    if !lookup(document, name)?.followers.is_empty() {
        return Err("Detach all followers before deleting this track.".into());
    }
    Ok(vec![Operation::SetMotionTrack {
        name: name.into(),
        track: None,
    }])
}

/// Reanalyse once and prepare a single edit for the path and all its followers.
///
/// # Errors
/// Refuses changed sources or followers, invalid corrections and cancelled or failed analysis.
pub fn correct(
    document: &Document,
    analysis: &dyn Analysis,
    name: &str,
    corrections: &[Correction],
    progress: &TrackingProgress,
) -> Result<GraphicPlan, String> {
    let mut path = lookup(document, name)?.clone();
    let source_clip = source(document, &path)?;
    for link in &path.followers {
        if !follower_current(document, link) {
            return Err(format!(
                "Clip {} or its linked keys changed. Detach effect {} to keep the edits, then correct again.",
                link.clip, link.effect
            ));
        }
    }
    let (first, last) = bounds(&path)?;
    if !covers(document, clip_in(document, source_clip)?, first, last) {
        return Err("The source no longer covers this motion track.".into());
    }
    let input = TrackingInput {
        source_clip,
        center: path.center,
        box_size: path.box_size,
        step_frames: path.step_frames,
        corrections,
        motion: path.motion,
    };
    let frames = input.frames(first, TimeCode(last.0 - first.0 + 1))?;
    path.samples = track(document, analysis, &input, &frames, progress)?;
    progress.check_cancelled()?;
    path.corrections = corrections.to_vec();
    let mut ops = Vec::new();
    for old in std::mem::take(&mut path.followers) {
        let (link, writes) = keys(
            document,
            &path,
            clip_in(document, old.clip)?,
            target(&old),
            true,
        )?;
        if link.effect != old.effect {
            return Err(format!(
                "Effect {} changed. Detach the follower on clip {}.",
                old.effect, old.clip
            ));
        }
        path.followers.push(link);
        ops.extend(writes);
    }
    let samples = path.samples.clone();
    let operations = finish(document, name, path, ops)?;
    progress.check_cancelled()?;
    Ok(GraphicPlan {
        samples,
        operations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_over_a_model_depends_on_the_shot_its_screen_shows() {
        let (mut document, model, inner) = crate::shots::tests::screen_document();
        let saved = signature(&document, model, None).unwrap();
        kinewright_core::Operation::SetSolidColor {
            clip: inner,
            color: kinewright_core::SolidColor { r: 9, g: 9, b: 9 },
        }
        .inside(crate::shots::tests::PANEL)
        .apply(&mut document)
        .unwrap();
        assert_ne!(signature(&document, model, None).unwrap(), saved);
    }
}
