//! Layer parenting: a clip that moves, turns and scales with another one.
//!
//! The link names a clip of the same timeline and keeps a fixed offset to it,
//! so linking a layer leaves its own values and keys alone. The parent's
//! transform is read at the frame shown, also before the parent starts and
//! after it ends, where its keys hold or carry on. Only the transform is
//! inherited: opacity, enable switches and transitions are not.
//!
//! Design: `docs/MO3-COMPOSITE-SHOTS.md`, "Layer parenting".

mod placement;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use placement::{ParentOffset, Placement};

use crate::composite::Timeline;
use crate::operation::find_clip;
use crate::{
    AutomationCurve, Clip, ClipId, Document, Effect, OpError, TimeCode, TrackId, TrackKind,
};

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
            let found: Vec<_> = (timeline.tracks.iter())
                .flat_map(|track| &track.clips)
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
        let link = clip.parent.as_deref()?;
        Some(self.carry(Placement::FULL_FRAME, Some(link), at))
    }

    #[must_use]
    pub const fn timeline(&self) -> Timeline<'a> {
        self.timeline
    }

    /// Every clip above this one, the nearest first.
    pub(crate) fn above(&self, clip: &Clip) -> impl Iterator<Item = &'a Clip> {
        let next = |clip: &Clip| self.clips.get(&clip.parent_clip()?).copied();
        std::iter::successors(next(clip), move |clip| next(clip)).take(PARENT_DEPTH_MAX)
    }

    /// Take a picture up the chain that starts at `link`.
    fn carry<'l>(
        &self,
        mut picture: Placement,
        mut link: Option<&'l ParentLink>,
        at: TimeCode,
    ) -> Placement
    where
        'a: 'l,
    {
        let frame = self.timeline.resolution;
        for _ in 0..=PARENT_DEPTH_MAX {
            let Some(up) = link else { break };
            if up.offset != ParentOffset::NONE {
                picture = up.offset.placement(frame).after(&picture);
            }
            let Some(parent) = up.clip.and_then(|id| self.clips.get(&id)) else {
                break;
            };
            let local = TimeCode(at.0.saturating_sub(parent.timeline_start.0));
            picture = Placement::of(&parent.effects, local, frame).after(&picture);
            link = parent.parent.as_deref();
        }
        picture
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

    /// The clips that follow `clip` directly, in track order.
    pub fn followers(&self, clip: ClipId) -> impl Iterator<Item = &'a Clip> + use<'a> {
        self.video_clips()
            .filter(move |other| other.parent_clip() == Some(clip))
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

/// A clip was cut in two at `at`. Layers that start at the cut or later follow
/// the right part. If the clip follows one that was cut there too, its right
/// part follows the right part of that. Both parts of a clip move alike, so
/// nothing moves now, and a later edit that shifts what comes after the cut
/// takes parents and children along together.
pub(crate) fn after_split(doc: &mut Document, left: ClipId, right: ClipId, at: TimeCode) {
    for clip in doc.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        if clip.timeline_start >= at
            && let Some(link) = clip.parent.as_deref_mut()
            && link.clip == Some(left)
        {
            link.clip = Some(right);
        }
    }
    let timeline = doc.timeline();
    let Some(cut) = doc.clip(right) else { return };
    let Some(parent) = cut.parent_clip() else {
        return;
    };
    let track = (timeline.tracks.iter())
        .find(|track| track.clips.iter().any(|clip| clip.id == parent))
        .map(|track| &track.clips);
    let next = track.and_then(|clips| {
        let old = clips.iter().find(|clip| clip.id == parent)?;
        // A clip that is being pasted at the cut can start there as well.
        let next = clips.iter().find(|clip| {
            clip.timeline_start == at
                && clip.source_range.start == old.source_range.end
                && one_piece(timeline, old, clip, PARENT_DEPTH_MAX)
        })?;
        (doc.clip_end(old).ok()? == at).then_some(next.id)
    });
    if let Some(next) = next
        && let Ok((track, index)) = find_clip(doc, right)
        && let Some(link) = doc.tracks[track].clips[index].parent.as_deref_mut()
    {
        link.clip = Some(next);
    }
}

/// The clips in `gone` are about to be taken off their tracks. `taken` is one
/// that is off already, with the track it was on. Layers that followed one of
/// them follow another part of the same clip, when one stays and moves alike.
/// Others keep the link, and the edit is refused unless they go too.
pub(crate) fn hand_over(
    doc: &mut Document,
    taken: Option<(TrackId, &Clip)>,
    gone: &HashSet<ClipId>,
) {
    let followed: BTreeSet<_> = (doc.timeline().video_clips())
        .filter(|clip| !gone.contains(&clip.id))
        .filter_map(Clip::parent_clip)
        .filter(|parent| gone.contains(parent))
        .collect();
    if followed.is_empty() {
        return;
    }
    let timeline = doc.timeline();
    let heirs: BTreeMap<_, _> = (timeline.tracks.iter())
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
        .chain(taken)
        .filter(|(_, clip)| followed.contains(&clip.id))
        .filter_map(|(on, old)| {
            let track = timeline.tracks.iter().find(|track| track.id == on)?;
            let heir = (track.clips.iter())
                .filter(|clip| !gone.contains(&clip.id))
                .find(|clip| one_piece(timeline, old, clip, PARENT_DEPTH_MAX))?;
            Some((old.id, heir.id))
        })
        .collect();
    for link in (doc.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .filter_map(|clip| clip.parent.as_deref_mut())
    {
        if let Some(heir) = link.clip.and_then(|clip| heirs.get(&clip)) {
            link.clip = Some(*heir);
        }
    }
}

/// Whether two clips are parts of one that was cut, and move alike at every
/// frame of their timeline.
fn one_piece(timeline: Timeline<'_>, a: &Clip, b: &Clip, depth: usize) -> bool {
    let offset = |clip: &Clip| clip.parent.as_deref().map(|link| link.offset);
    a.content == b.content
        && a.asset == b.asset
        && a.speed_percent == b.speed_percent
        && offset(a) == offset(b)
        && same_motion(a, b)
        && match (a.parent_clip(), b.parent_clip()) {
            (None, None) => true,
            (Some(a), Some(b)) if a == b => true,
            (Some(a), Some(b)) if depth > 0 => {
                let find = |id| timeline.video_clips().find(|clip| clip.id == id);
                (find(a).zip(find(b))).is_some_and(|(a, b)| one_piece(timeline, a, b, depth - 1))
            }
            _ => false,
        }
}

/// Whether two clips' transforms do the same at every frame of the timeline.
fn same_motion(a: &Clip, b: &Clip) -> bool {
    let starts = [a.timeline_start, b.timeline_start];
    let same_curve = |a: &AutomationCurve, b: &AutomationCurve| {
        a.keyframes.len() == b.keyframes.len()
            && (a.keyframes.iter().zip(&b.keyframes)).all(|(a, b)| {
                a.at.0.saturating_add(starts[0].0) == b.at.0.saturating_add(starts[1].0)
                    && a.value == b.value
                    && a.interpolation == b.interpolation
            })
            // One key holds its value wherever it is.
            || matches!(
                (a.keyframes.as_slice(), b.keyframes.as_slice()),
                ([a], [b]) if a.value == b.value
            )
    };
    let [a, b]: [Vec<&Effect>; 2] = [a, b].map(|clip| {
        (clip.effects.iter())
            .filter(|effect| effect.name == "transform")
            .collect()
    });
    a.len() == b.len()
        && a.iter().zip(&b).all(|(a, b)| {
            a.enabled == b.enabled
                && a.parameters == b.parameters
                && a.keyframes.keys().eq(b.keyframes.keys())
                && (a.keyframes.values().zip(b.keyframes.values())).all(|(a, b)| same_curve(a, b))
                && match (&a.enabled_curve, &b.enabled_curve) {
                    (Some(a), Some(b)) => same_curve(a, b),
                    (a, b) => a.is_none() && b.is_none(),
                }
        })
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

/// The clips that an edit moved in time against a parent that moves, so that
/// they are now carried elsewhere. Clips the edit gave another parent, or an
/// offset, are left out.
#[must_use]
pub fn slipped_layers(before: &Document, after: &Document) -> Vec<ClipId> {
    let mut slipped = Vec::new();
    for new in after.timelines() {
        let children: Vec<_> = (new.video_clips())
            .filter(|clip| clip.parent_clip().is_some())
            .collect();
        if children.is_empty() {
            continue;
        }
        let Some(old) = before.timelines().find(|timeline| timeline.id == new.id) else {
            continue;
        };
        let ids: BTreeSet<_> = children.iter().map(|clip| clip.id).collect();
        let were: BTreeMap<_, _> = (old.video_clips())
            .filter(|clip| ids.contains(&clip.id))
            .map(|clip| (clip.id, clip))
            .collect();
        let parents = [
            Parents::of(old, were.values().copied()),
            Parents::of(new, children.iter().copied()),
        ];
        slipped.extend(
            (children.iter())
                .filter(|child| {
                    were.get(&child.id).is_some_and(|was| {
                        was.parent == child.parent && slid(&parents, [was, child])
                    })
                })
                .map(|child| child.id),
        );
    }
    slipped
}

/// Whether the keys of a parent up the chain lie at another distance from the
/// clip than they did, because one of the two was moved in time.
fn slid(parents: &[Parents<'_>; 2], clips: [&Clip; 2]) -> bool {
    let distance = |parent: &Clip, clip: &Clip| {
        let first = (parent.effects.iter())
            .filter(|effect| effect.name == "transform")
            .flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
            .filter(|curve| curve.keyframes.len() > 1)
            .filter_map(|curve| curve.keyframes.first())
            .map(|key| key.at.0)
            .min()?;
        let own = clip.timeline_start.0;
        Some(parent.timeline_start.0.saturating_add(first) - own)
    };
    // The frame of its source a clip shows first moves with a trimmed start.
    let trimmed = clips[0].source_range.start != clips[1].source_range.start;
    let mut up = clips;
    for _ in 0..PARENT_DEPTH_MAX {
        let next = [0, 1].map(|side| {
            (up[side].parent_clip()).and_then(|id| parents[side].clips.get(&id).copied())
        });
        let [Some(old), Some(new)] = next else {
            return false;
        };
        let moved = old.timeline_start != new.timeline_start
            || clips[0].timeline_start != clips[1].timeline_start;
        if moved && !trimmed && old.id == new.id {
            let pair = [distance(old, clips[0]), distance(new, clips[1])];
            if let [Some(old), Some(new)] = pair
                && old != new
            {
                return true;
            }
        }
        up = [old, new];
    }
    false
}
