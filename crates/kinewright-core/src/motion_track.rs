use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ClipId, CompositeId, Document, EffectId, OpError, TimeCode, TrackKind};

/// Centre on the same feature at an absolute project frame after the first. Only after a held sample can the centre snap to a match within 1% of the frame for position alone or six preview pixels for scale or rotation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionCorrection {
    pub frame: TimeCode,
    pub center: [u16; 2],
}

/// Choose the editable transform channels to drive from the subject.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackMotion {
    #[default]
    Position,
    PositionScale,
    PositionRotation,
    PositionScaleRotation,
}

impl TrackMotion {
    #[must_use]
    pub fn scale(self) -> bool {
        matches!(self, Self::PositionScale | Self::PositionScaleRotation)
    }

    #[must_use]
    pub fn rotation(self) -> bool {
        matches!(self, Self::PositionRotation | Self::PositionScaleRotation)
    }
}

/// Subject motion at a project frame. Held samples repeat all last trusted values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionSample {
    pub frame: TimeCode,
    pub center: [u16; 2],
    /// Uniform scale relative to the starting box. 10000 means unchanged.
    pub scale_basis_points: u32,
    /// Clockwise angle relative to the starting box, in hundredths of a degree.
    pub rotation_centidegrees: i32,
    /// RGB template similarity out of 10000, before the contrast check.
    pub confidence: u16,
    pub held: bool,
    /// A correction set the centre but its unmatched scale and angle came from the last trusted sample.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pose_carried: bool,
    /// The subject was lost and a search of the whole picture found it again here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recovered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MotionTarget {
    Graphic {
        motion: TrackMotion,
    },
    Mask,
    MatteWindow {
        window: u8,
    },
    /// One window of a mask that holds windows.
    MaskWindow {
        window: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionFollower {
    pub clip: ClipId,
    pub effect: EffectId,
    pub target: MotionTarget,
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionTrack {
    pub timeline: CompositeId,
    pub source_clip: Option<ClipId>,
    pub source_signature: String,
    pub center: [u16; 2],
    pub box_size: [u16; 2],
    pub step_frames: u16,
    pub corrections: Vec<MotionCorrection>,
    pub motion: TrackMotion,
    pub samples: Vec<MotionSample>,
    pub followers: Vec<MotionFollower>,
}

impl Document {
    /// Whether a motion track moves a window of this effect, or a mask's
    /// single shape.
    #[must_use]
    pub fn has_linked_windows(&self, clip: ClipId, effect: EffectId) -> bool {
        self.motion_tracks.values().any(|track| {
            track.timeline == self.timeline_id()
                && track.followers.iter().any(|link| {
                    link.clip == clip
                        && link.effect == effect
                        && !matches!(link.target, MotionTarget::Graphic { .. })
                })
        })
    }
}

fn invalid(reason: &'static str) -> OpError {
    OpError::InvalidMotionTrack(reason)
}

fn signature_valid(signature: &str) -> bool {
    signature.len() == 64
        && signature
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn point_valid(point: [u16; 2]) -> bool {
    point.into_iter().all(|coordinate| coordinate <= 10_000)
}

fn target_key(follower: &MotionFollower) -> (ClipId, EffectId, u8) {
    let kind = match follower.target {
        MotionTarget::Graphic { .. } => 0,
        MotionTarget::Mask => 1,
        // One effect is a mask or a colour node, so their windows share numbers.
        MotionTarget::MatteWindow { window } | MotionTarget::MaskWindow { window } => {
            window.saturating_add(2)
        }
    };
    (follower.clip, follower.effect, kind)
}

fn valid_target(
    follower: &MotionFollower,
    effect: &crate::Effect,
    motion_mode: TrackMotion,
) -> bool {
    match follower.target {
        MotionTarget::Graphic { motion } => {
            effect.name == "transform"
                && (!motion.scale() || motion_mode.scale())
                && (!motion.rotation() || motion_mode.rotation())
        }
        MotionTarget::Mask => effect.name == "mask" && crate::mask_window_reach(effect) == 0,
        MotionTarget::MatteWindow { window } => effect.has_stored_matte_window(window),
        MotionTarget::MaskWindow { window } => effect.has_stored_mask_window(window),
    }
}

impl MotionTrack {
    pub const PROJECT_LIMIT: usize = 64;

    /// Check a stored name before inserting it into the project-wide track map.
    ///
    /// # Errors
    /// Returns a message for an empty, untrimmed, oversized or control-containing name.
    pub fn validate_name(name: &str) -> Result<(), &'static str> {
        if name.is_empty() {
            return Err("Name the saved track.");
        }
        if name.trim() != name {
            return Err("Remove spaces at the start and end of the track name.");
        }
        if name.len() > 80 {
            return Err("Use a track name of at most 80 bytes.");
        }
        if name.chars().any(char::is_control) {
            return Err("Remove control characters from the track name.");
        }
        Ok(())
    }

    #[must_use]
    pub fn first_last_frames(&self) -> Option<(TimeCode, TimeCode)> {
        Some((self.samples.first()?.frame, self.samples.last()?.frame))
    }

    fn validate_path(&self) -> Result<(), OpError> {
        if !signature_valid(&self.source_signature)
            || !point_valid(self.center)
            || !self
                .box_size
                .into_iter()
                .all(|size| (200..=5000).contains(&size))
            || !(1..=120).contains(&self.step_frames)
            || !(2..=120).contains(&self.samples.len())
            || self.corrections.len() > 16
            || self.followers.len() > 32
        {
            return Err(invalid(
                "invalid tracking settings, signature or collection limits",
            ));
        }
        let first = &self.samples[0];
        let last = &self.samples[self.samples.len() - 1];
        if first.frame.0 < 0 || last.frame.0 > crate::MAX_KEY_FRAME_OFFSET {
            return Err(invalid(
                "sample frames must be nonnegative and representable",
            ));
        }
        for sample in &self.samples {
            if !point_valid(sample.center)
                || !(1_000..=100_000).contains(&sample.scale_basis_points)
                || i64::from(sample.rotation_centidegrees).abs() > crate::PROVEN_VALUE_BOUND
                || sample.confidence > 10_000
                || (!self.motion.scale() && sample.scale_basis_points != 10_000)
                || (!self.motion.rotation() && sample.rotation_centidegrees != 0)
                || (sample.pose_carried && (sample.held || self.motion == TrackMotion::Position))
                || (sample.recovered && (sample.held || sample.pose_carried))
            {
                return Err(invalid(
                    "invalid sample position, pose, confidence or flags",
                ));
            }
        }
        if first.scale_basis_points != 10_000
            || first.rotation_centidegrees != 0
            || first.held
            || first.pose_carried
            || first.recovered
        {
            return Err(invalid(
                "the first sample must have the initial trusted pose",
            ));
        }
        for pair in self.samples.windows(2) {
            let gap = pair[1].frame.0.checked_sub(pair[0].frame.0);
            if gap.is_none_or(|gap| gap <= 0 || gap > i64::from(self.step_frames)) {
                return Err(invalid(
                    "sample frames must increase with gaps no larger than the tracking step",
                ));
            }
            if pair[1].held
                && (pair[1].center != pair[0].center
                    || pair[1].scale_basis_points != pair[0].scale_basis_points
                    || pair[1].rotation_centidegrees != pair[0].rotation_centidegrees)
            {
                return Err(invalid("held samples must repeat the preceding pose"));
            }
        }
        let mut previous = first.frame;
        for correction in &self.corrections {
            if correction.frame <= previous
                || correction.frame > last.frame
                || !point_valid(correction.center)
                || self
                    .samples
                    .binary_search_by_key(&correction.frame, |sample| sample.frame)
                    .is_err()
            {
                return Err(invalid(
                    "corrections must increase inside the sample span and have matching samples",
                ));
            }
            previous = correction.frame;
        }
        Ok(())
    }

    fn validate(&self, document: &Document) -> Result<(), OpError> {
        self.validate_path()?;
        let timeline = document
            .timelines()
            .find(|timeline| timeline.id == self.timeline)
            .ok_or_else(|| invalid("the owning timeline does not exist"))?;
        let clip = |id| {
            timeline
                .tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Video)
                .flat_map(|track| &track.clips)
                .find(|clip| clip.id == id)
        };
        if self.source_clip.is_some_and(|id| {
            clip(id).is_none_or(|clip| matches!(clip.content, crate::ClipContent::Adjustment))
        }) {
            return Err(invalid(
                "the source must be a video clip in the owning timeline",
            ));
        }
        let mut targets = std::collections::BTreeSet::new();
        for follower in &self.followers {
            let effect = clip(follower.clip)
                .and_then(|clip| {
                    clip.effects
                        .iter()
                        .find(|effect| effect.id == follower.effect)
                })
                .ok_or_else(|| {
                    invalid("the follower clip or effect does not exist in the owning timeline")
                })?;
            let shape_valid = valid_target(follower, effect, self.motion);
            if !shape_valid
                || !signature_valid(&follower.signature)
                || !targets.insert(target_key(follower))
            {
                return Err(invalid(
                    "invalid follower target, signature or duplicate ownership",
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn validate(document: &Document) -> Result<(), OpError> {
    if document.motion_tracks.is_empty() {
        return Ok(());
    }
    if document.motion_tracks.len() > MotionTrack::PROJECT_LIMIT {
        return Err(invalid("a project can contain at most 64 motion tracks"));
    }
    let mut targets = std::collections::BTreeSet::new();
    for (name, track) in &document.motion_tracks {
        MotionTrack::validate_name(name).map_err(invalid)?;
        track.validate(document)?;
        for follower in &track.followers {
            if !targets.insert((track.timeline, target_key(follower))) {
                return Err(invalid("a target can follow only one motion track"));
            }
        }
    }
    Ok(())
}

pub(crate) fn set(
    document: &mut Document,
    name: &str,
    track: Option<&MotionTrack>,
) -> Result<(), OpError> {
    MotionTrack::validate_name(name).map_err(invalid)?;
    let existing = document.motion_tracks.get(name);
    if existing.is_some_and(|existing| existing.timeline != document.timeline_id()) {
        return Err(invalid(
            "the named motion track belongs to another timeline",
        ));
    }
    if let Some(track) = track {
        if track.timeline != document.timeline_id() {
            return Err(invalid("save a motion track on its owning timeline"));
        }
        track.validate(document)?;
        if existing.is_none() && document.motion_tracks.len() >= MotionTrack::PROJECT_LIMIT {
            return Err(invalid("a project can contain at most 64 motion tracks"));
        }
        document
            .motion_tracks
            .insert(name.to_owned(), track.clone());
    } else {
        let existing = existing.ok_or_else(|| OpError::MissingMotionTrack(name.to_owned()))?;
        if !existing.followers.is_empty() {
            return Err(OpError::MotionTrackInUse(name.to_owned()));
        }
        document.motion_tracks.remove(name);
    }
    Ok(())
}

pub(crate) fn drop_dangling_links(document: &mut Document) {
    if document.motion_tracks.is_empty() {
        return;
    }
    let mut tracks = std::mem::take(&mut document.motion_tracks);
    tracks.retain(|_, track| {
        let Some(timeline) = document
            .timelines()
            .find(|timeline| timeline.id == track.timeline)
        else {
            return false;
        };
        let clip = |id| {
            timeline
                .tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Video)
                .flat_map(|track| &track.clips)
                .find(|clip| clip.id == id)
        };
        if track.source_clip.is_some_and(|id| {
            clip(id).is_none_or(|c| matches!(c.content, crate::ClipContent::Adjustment))
        }) {
            track.source_clip = None;
        }
        track.followers.retain(|follower| {
            clip(follower.clip).is_some_and(|clip| {
                clip.effects.iter().any(|effect| {
                    effect.id == follower.effect && valid_target(follower, effect, track.motion)
                })
            })
        });
        true
    });
    document.motion_tracks = tracks;
}
