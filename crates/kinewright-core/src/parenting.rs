//! Layer parenting: a clip that moves, turns and scales with another one.
//!
//! The link names a clip of the same timeline and keeps a fixed offset to it,
//! so linking a layer leaves its own values and keys alone. The parent's
//! transform is read at the frame shown, also before the parent starts and
//! after it ends, where its keys hold or carry on. Only the transform is
//! inherited: opacity, enable switches and transitions are not.
//!
//! Design: `docs/MO3-COMPOSITE-SHOTS.md`, "Layer parenting".

mod carried;
mod cuts;
mod placement;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use carried::{CarriedLayers, slipped_layers};
pub(crate) use cuts::{Heirs, after_split, hand_over};
pub use placement::{ParentOffset, Placement};

use crate::composite::Timeline;
use crate::operation::find_clip;
use crate::{Clip, ClipId, Document, OpError, Operation, TimeCode, TrackKind};

/// How many layers may follow one another, counting every parent above a layer.
pub const PARENT_DEPTH_MAX: usize = 16;
const TOO_DEEP: &str = "at most 16 parents can follow one another";
const _: () = assert!(PARENT_DEPTH_MAX == 16, "TOO_DEEP names the limit");

/// What a clip follows, and how it sits on it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParentLink {
    /// A clip on a video track of the same timeline. Without one, only the
    /// offset is left of a parent the clip had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub clip: Option<ClipId>,
    #[serde(default, skip_serializing_if = "ParentOffset::is_none")]
    #[schemars(default)]
    pub offset: ParentOffset,
}

impl Clip {
    /// The clip this one follows.
    #[must_use]
    pub fn parent_clip(&self) -> Option<ClipId> {
        self.parent.as_ref()?.clip
    }
}

/// The clips others follow on one timeline, found once for many questions.
pub struct Parents<'a> {
    timeline: Timeline<'a>,
    clips: BTreeMap<ClipId, &'a Clip>,
}

impl<'a> Parents<'a> {
    /// Every clip that `children` follow, directly or through others.
    #[must_use]
    pub fn of<'c>(timeline: Timeline<'a>, children: impl IntoIterator<Item = &'c Clip>) -> Self {
        let mut clips = BTreeMap::new();
        let mut wanted: BTreeSet<_> = children.into_iter().filter_map(Clip::parent_clip).collect();
        // Every round goes one parent up, and a valid chain ends in time.
        for _ in 0..PARENT_DEPTH_MAX {
            if wanted.is_empty() {
                break;
            }
            let found: Vec<_> = (timeline.video_clips())
                .filter(|clip| wanted.contains(&clip.id))
                .collect();
            clips.extend(found.iter().map(|clip| (clip.id, *clip)));
            wanted = (found.iter())
                .filter_map(|clip| clip.parent_clip())
                .filter(|id| !clips.contains_key(id))
                .collect();
        }
        Self { timeline, clips }
    }

    /// What the parents of a clip do to its picture at a frame of the timeline,
    /// after its own transform. `None` when it follows nothing and has no
    /// offset.
    #[must_use]
    pub fn carrier(&self, clip: &Clip, at: TimeCode) -> Option<Placement> {
        let link = *clip.parent.as_deref()?;
        let steps = carried::steps(Some(link), |id| self.clips.get(&id).copied());
        let frame = self.timeline.resolution;
        Some(carried::carry(Placement::FULL_FRAME, steps, at, frame))
    }

    /// Whether what carries a clip has keys, so that it can take the clip
    /// elsewhere from one frame to the next.
    #[must_use]
    pub fn carrier_has_keys(&self, clip: &Clip) -> bool {
        (self.above(clip))
            .flat_map(|parent| cuts::transforms(&parent.effects))
            .any(|effect| {
                effect.enabled_curve.is_some() || effect.enabled && !effect.keyframes.is_empty()
            })
    }

    #[must_use]
    pub const fn timeline(&self) -> Timeline<'a> {
        self.timeline
    }

    /// Every clip above this one, the nearest first.
    pub fn above(&self, clip: &Clip) -> impl Iterator<Item = &'a Clip> {
        let next = |clip: &Clip| self.clips.get(&clip.parent_clip()?).copied();
        std::iter::successors(next(clip), move |clip| next(clip)).take(PARENT_DEPTH_MAX)
    }
}

impl<'a> Timeline<'a> {
    /// [`Parents::carrier`] for one clip.
    #[must_use]
    pub fn carrier(&self, clip: &Clip, at: TimeCode) -> Option<Placement> {
        clip.parent.as_ref()?;
        Parents::of(*self, [clip]).carrier(clip, at)
    }

    /// Every clip with a picture on this timeline, in track order.
    pub fn video_clips(&self) -> impl Iterator<Item = &'a Clip> + use<'a> {
        (self.tracks.iter())
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
    }

    /// The clips that `clip` could follow, in track order: every other one with
    /// a picture that does not follow it in turn, and that leaves no more than
    /// [`PARENT_DEPTH_MAX`] parents in a row.
    #[must_use]
    pub fn parent_choices(&self, clip: ClipId) -> Vec<&'a Clip> {
        if self.video_clips().all(|other| other.id != clip) {
            return Vec::new();
        }
        let links: BTreeMap<_, _> = self
            .video_clips()
            .filter_map(|other| Some((other.id, other.parent_clip()?)))
            .collect();
        let chain = |start: ClipId| {
            std::iter::successors(Some(start), |id| links.get(id).copied())
                .take(PARENT_DEPTH_MAX + 2)
        };
        // How many layers hang below the clip, one under the other.
        let below = (links.keys())
            .filter_map(|id| chain(*id).position(|up| up == clip))
            .max()
            .unwrap_or(0);
        self.video_clips()
            .filter(|other| {
                chain(other.id).all(|up| up != clip)
                    && below + chain(other.id).count() <= PARENT_DEPTH_MAX
            })
            .collect()
    }
}

/// Follow `parent`, or nothing. At the frame `keep_at` the clip stays where it
/// is on screen. Without one it takes `offset`, or none.
pub(crate) fn set(
    doc: &mut Document,
    clip: ClipId,
    parent: Option<ClipId>,
    keep_at: Option<TimeCode>,
    offset: Option<ParentOffset>,
) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip)?;
    let refuse = |reason| Err(OpError::InvalidClipParent { clip, reason });
    let mut link = ParentLink {
        clip: parent,
        offset: offset.unwrap_or_default(),
    };
    if keep_at.is_some() && offset.is_some() {
        return refuse("give a frame to keep it at or an offset, not both");
    }
    if parent == Some(clip) {
        return refuse("a clip cannot follow itself");
    }
    if let Some(parent) = parent {
        find_clip(doc, parent)?;
    }
    if let Some(at) = keep_at {
        if at < TimeCode::ZERO {
            return Err(OpError::NegativeTimelinePosition(at));
        }
        let timeline = doc.timeline();
        let child = &doc.tracks[track].clips[index];
        let kept = (timeline.carrier(child, at)).unwrap_or(Placement::FULL_FRAME);
        let probe = Clip {
            parent: Some(Box::new(link)),
            ..Clip::showing(clip, child.content.clone(), TimeCode::ZERO..TimeCode(1), at)
        };
        let carried = (timeline.carrier(&probe, at)).unwrap_or(Placement::FULL_FRAME);
        let frame = timeline.resolution;
        let offset = (carried.inverse())
            .and_then(|back| back.after(&kept).stored(frame))
            .filter(|offset| carried.after(&offset.placement(frame)).is_near(&kept));
        let Some(offset) = offset else {
            return refuse(
                "the parent is too small or too large at this frame to keep the clip in place",
            );
        };
        link.offset = offset;
    }
    doc.tracks[track].clips[index].parent = (link != ParentLink::default()).then(|| Box::new(link));
    Ok(())
}

/// Every link on one timeline names another clip with a picture there, and no
/// chain of them comes back round or is too long.
pub(crate) fn validate(timeline: Timeline<'_>) -> Result<(), OpError> {
    let mut links = BTreeMap::new();
    for track in timeline.tracks {
        for clip in &track.clips {
            let Some(link) = clip.parent.as_deref() else {
                continue;
            };
            let refuse = |reason| {
                Err(OpError::InvalidClipParent {
                    clip: clip.id,
                    reason,
                })
            };
            if track.kind != TrackKind::Video {
                return refuse("it is on an audio track and has no picture to move");
            }
            if !link.offset.is_usable() {
                return refuse("its offset is out of range");
            }
            match link.clip {
                Some(parent) => {
                    links.insert(clip.id, parent);
                }
                None if link.offset == ParentOffset::NONE => {
                    return refuse("the link names no clip and has no offset");
                }
                None => {}
            }
        }
    }
    if links.is_empty() {
        return Ok(());
    }
    let there: HashSet<_> = timeline.video_clips().map(|clip| clip.id).collect();
    if let Some((clip, parent)) = links.iter().find(|(_, parent)| !there.contains(parent)) {
        return Err(OpError::MissingClipParent {
            clip: *clip,
            parent: *parent,
        });
    }
    for clip in links.keys() {
        let mut up = *clip;
        for depth in 0.. {
            let Some(parent) = links.get(&up) else { break };
            let refuse = |reason| {
                Err(OpError::InvalidClipParent {
                    clip: *clip,
                    reason,
                })
            };
            if parent == clip {
                return refuse("its parent follows it in turn, directly or through others");
            }
            // Also ends a loop further up that this clip is not part of.
            if depth == PARENT_DEPTH_MAX {
                return refuse(TOO_DEEP);
            }
            up = *parent;
        }
    }
    Ok(())
}

/// The clips that others follow and that `operation` would take off the
/// timeline `document` is open at without a part of them to take over. It is
/// refused with [`OpError::MissingClipParent`] until nothing follows them. A
/// followed clip that would only lose its picture is not one of these.
#[must_use]
pub fn parents_taken_away(document: &Document, operation: &Operation) -> BTreeSet<ClipId> {
    let mut trial = document.clone();
    match crate::operation::apply_edit(operation, &mut trial) {
        Ok(()) | Err(OpError::MissingClipParent { .. }) => {}
        Err(_) => return BTreeSet::new(),
    }
    let left: HashSet<_> = (trial.timeline().tracks.iter())
        .flat_map(|track| &track.clips)
        .map(|clip| clip.id)
        .collect();
    (trial.timeline().video_clips())
        .filter_map(Clip::parent_clip)
        .filter(|parent| !left.contains(parent))
        .collect()
}

/// Refuse to put a layer in a shot without what it follows, or the other way
/// round.
pub(crate) fn check_going(doc: &Document, selected: &BTreeSet<ClipId>) -> Result<(), OpError> {
    let parted = doc.timeline().video_clips().any(|clip| {
        (clip.parent_clip())
            .is_some_and(|parent| selected.contains(&clip.id) != selected.contains(&parent))
    });
    if parted {
        return Err(OpError::CompositeNotMakeable {
            reason: "a chosen clip follows a clip left out, or the other way round; choose both or clear the parent",
        });
    }
    Ok(())
}

/// Point the links of `clips` at the copies their parents became. Returns a
/// clip whose parent was not copied.
pub(crate) fn rename<'a>(
    clips: impl Iterator<Item = &'a mut Clip>,
    copies: &BTreeMap<ClipId, ClipId>,
) -> Option<ClipId> {
    let mut alone = None;
    for clip in clips {
        if let Some(parent) = (clip.parent.as_deref_mut()).and_then(|link| link.clip.as_mut()) {
            match copies.get(parent) {
                Some(copy) => *parent = *copy,
                None => alone = Some(clip.id),
            }
        }
    }
    alone
}

/// Copies of what a shot showed are on the timeline in place of `shown`. `pairs`
/// names the copy of each clip.
pub(crate) fn after_break(
    doc: &mut Document,
    pairs: &BTreeMap<ClipId, ClipId>,
    shown: ClipId,
) -> Result<(), OpError> {
    let made: BTreeSet<_> = pairs.values().copied().collect();
    let copies = (doc.tracks.iter_mut().flat_map(|track| &mut track.clips))
        .filter(|clip| made.contains(&clip.id));
    match rename(copies, pairs) {
        None => Ok(()),
        Some(_) => Err(OpError::CompositeNotBreakable {
            clip: shown,
            reason: "a layer inside follows one in the part of the shot that is trimmed away",
        }),
    }
}
