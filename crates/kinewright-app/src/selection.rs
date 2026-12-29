//! Timeline selection and edits to selected clips.
//!
//! One clip is the main one: the inspector shows it, and tools that work on a
//! single clip use it. A clip is selected together with the clips linked to
//! it, so a shot's picture and sound are never edited apart by accident.

use std::collections::BTreeSet;
use std::ops::Range;

use kinewright_core::{Clip, ClipId, Document, MarkerId, Operation, TimeCode, TrackId};

use crate::project::ProjectSession;
use crate::{
    parent_ui::letting_go,
    timeline_ui::{is_internal_marker, linked_delete_operations, linked_members},
};

/// How a click or a drawn box joins what is already selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    /// Only this.
    One,
    /// Add it, or let go of it when it is selected.
    Toggle,
    /// Everything on its track from the selection to it.
    Extend,
}

impl Pick {
    pub(crate) fn from_modifiers(modifiers: eframe::egui::Modifiers) -> Self {
        if modifiers.shift {
            Self::Extend
        } else if modifiers.command {
            Self::Toggle
        } else {
            Self::One
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Selection {
    #[default]
    Empty,
    Marker(MarkerId),
    Clips {
        main: ClipId,
        others: BTreeSet<ClipId>,
    },
}

impl Selection {
    pub(crate) fn one(clip: ClipId) -> Self {
        Self::of([clip])
    }

    pub(crate) fn of(clips: impl IntoIterator<Item = ClipId>) -> Self {
        let mut clips = clips.into_iter();
        let Some(main) = clips.next() else {
            return Self::Empty;
        };
        Self::Clips {
            main,
            others: clips.filter(|clip| *clip != main).collect(),
        }
    }

    pub(crate) fn main(&self) -> Option<ClipId> {
        match self {
            Self::Clips { main, .. } => Some(*main),
            _ => None,
        }
    }

    pub(crate) fn has_others(&self) -> bool {
        matches!(self, Self::Clips { others, .. } if !others.is_empty())
    }

    pub(crate) fn clips_only(&self) -> Self {
        match self {
            Self::Marker(_) => Self::Empty,
            _ => self.clone(),
        }
    }

    fn iter(&self) -> impl Iterator<Item = ClipId> + '_ {
        match self {
            Self::Clips { main, others } => {
                Some(std::iter::once(*main).chain(others.iter().copied()))
            }
            _ => None,
        }
        .into_iter()
        .flatten()
    }

    /// Every selected clip with the clips linked to it.
    pub(crate) fn with_links(&self, document: &Document) -> BTreeSet<ClipId> {
        self.iter()
            .flat_map(|clip| linked_members(document, clip))
            .map(|(_, clip)| clip.id)
            .collect()
    }

    /// What clicking `clip` selects.
    pub(crate) fn clicked(&self, document: &Document, clip: ClipId, pick: Pick) -> Self {
        match pick {
            Pick::One => Self::one(clip),
            Pick::Toggle => self.toggled(document, clip),
            Pick::Extend => self.extended(document, clip),
        }
    }

    fn toggled(&self, document: &Document, clip: ClipId) -> Self {
        let group: BTreeSet<ClipId> = linked_members(document, clip)
            .into_iter()
            .map(|(_, clip)| clip.id)
            .collect();
        if self.with_links(document).contains(&clip) {
            return Self::of(self.iter().filter(|held| !group.contains(held)));
        }
        // The clip just picked is the one the person wants to look at.
        Self::of(std::iter::once(clip).chain(self.iter()))
    }

    fn extended(&self, document: &Document, clip: ClipId) -> Self {
        let Some(track) = document
            .tracks
            .iter()
            .find(|track| track.clips.iter().any(|held| held.id == clip))
        else {
            return self.clone();
        };
        let held = self.with_links(document);
        let place = |id: ClipId| track.clips.iter().position(|other| other.id == id);
        let Some(to) = place(clip) else {
            return self.clone();
        };
        // From the main clip when it is on this track, else from the nearest
        // selected clip that is.
        let from = self.main().and_then(place).or_else(|| {
            track
                .clips
                .iter()
                .enumerate()
                .filter(|(_, other)| held.contains(&other.id))
                .map(|(index, _)| index)
                .min_by_key(|index| index.abs_diff(to))
        });
        let Some(from) = from else {
            return Self::of(self.iter().chain([clip]));
        };
        let between = &track.clips[from.min(to)..=from.max(to)];
        Self::of(self.iter().chain(between.iter().map(|clip| clip.id)))
    }

    /// What drawing a box over `boxed` selects. `adding` keeps the selection.
    pub(crate) fn boxed(&self, boxed: &[ClipId], adding: bool) -> Self {
        if adding {
            Self::of(self.iter().chain(boxed.iter().copied()))
        } else {
            Self::of(boxed.iter().copied())
        }
    }

    /// Every clip on the timeline, keeping the main one.
    pub(crate) fn all(&self, document: &Document) -> Self {
        let clips = document.tracks.iter().flat_map(|track| &track.clips);
        Self::of(self.main().into_iter().chain(clips.map(|clip| clip.id)))
    }

    pub(crate) fn still_in(&self, document: &Document) -> Self {
        if let Self::Marker(id) = self {
            return document
                .marker(*id)
                .filter(|marker| !is_internal_marker(marker))
                .map_or(Self::Empty, |marker| Self::Marker(marker.id));
        }
        Self::of(self.iter().filter(|clip| document.clip(*clip).is_some()))
    }
}

impl ProjectSession {
    pub(crate) fn select_clip(&mut self, clip: ClipId) {
        self.selection = Selection::one(clip);
    }

    /// Every selected clip on the open timeline, linked clips included.
    pub(crate) fn selected_clips(&self) -> BTreeSet<ClipId> {
        self.selection.with_links(self.view())
    }
}

/// Delete the selection as one edit.
///
/// Rippling closes the time the selection covered, once, however many clips
/// covered it. Layers that follow a deleted clip are let go, and stay where they
/// are on screen at `at`.
pub(crate) fn delete_operations(
    document: &Document,
    selection: &Selection,
    ripple: bool,
    at: TimeCode,
) -> Result<Vec<Operation>, String> {
    let mut groups: Vec<ClipId> = Vec::new();
    let mut covered = BTreeSet::new();
    for clip in selection.iter() {
        if document.clip(clip).is_some() && !covered.contains(&clip) {
            covered.extend(
                linked_members(document, clip)
                    .into_iter()
                    .map(|(_, clip)| clip.id),
            );
            groups.push(clip);
        }
    }
    let operations = match groups.as_slice() {
        [] => return Ok(Vec::new()),
        [only] => linked_delete_operations(document, *only, ripple),
        _ if ripple => return ripple_operations(document, &groups, &covered, at),
        _ => (covered.into_iter())
            .map(|clip| Operation::DeleteClip { clip })
            .collect(),
    };
    Ok(letting_go(document, at, operations))
}

/// A piece of the time to close, and the clip that closes it.
struct Closing {
    clip: ClipId,
    /// Set when an earlier piece already closes the clip's beginning.
    from: Option<TimeCode>,
}

fn ripple_operations(
    document: &Document,
    groups: &[ClipId],
    selected: &BTreeSet<ClipId>,
    at: TimeCode,
) -> Result<Vec<Operation>, String> {
    let mut spans = groups
        .iter()
        .filter_map(|id| document.clip(*id))
        .map(|clip| Ok((span(document, clip)?, clip.id)))
        .collect::<Result<Vec<_>, String>>()?;
    spans.sort_by_key(|(span, clip)| (span.start, std::cmp::Reverse(span.end), *clip));
    let mut closings = Vec::new();
    let mut closed = TimeCode(i64::MIN);
    for (span, clip) in spans {
        if span.end <= closed {
            continue;
        }
        closings.push(Closing {
            clip,
            from: (span.start < closed).then_some(closed),
        });
        closed = span.end;
    }
    let closers: BTreeSet<ClipId> = closings.iter().map(|closing| closing.clip).collect();
    // The rest go first, so that closing the time cannot push a clip that is
    // leaving into one that stays.
    let rest = selected
        .iter()
        .filter(|clip| !closers.contains(clip))
        .map(|clip| Operation::DeleteClip { clip: *clip })
        .collect();
    let mut operations = letting_go(document, at, rest);
    let mut working = document.clone();
    // Often every selected clip closes some of the time, and none is left over.
    if !operations.is_empty() {
        kinewright_core::apply_batch(&mut working, &operations)
            .map_err(|error| error.to_string())?;
    }
    let mut send = |operation: Operation, working: &mut Document| {
        let planned = letting_go(working, at, vec![operation]);
        kinewright_core::apply_batch(working, &planned).map_err(|error| error.to_string())?;
        operations.extend(planned);
        Ok::<_, String>(())
    };
    // A clip that overlaps an earlier piece keeps only the part after it.
    let mut last_first = Vec::new();
    for closing in closings {
        let Some(from) = closing.from else {
            last_first.push(closing.clip);
            continue;
        };
        let track = track_of(&working, closing.clip)
            .ok_or_else(|| format!("Clip {} no longer exists", closing.clip))?;
        send(
            Operation::SplitClip {
                clip: closing.clip,
                at: from,
            },
            &mut working,
        )?;
        let after = working
            .tracks
            .iter()
            .find(|candidate| candidate.id == track)
            .and_then(|track| track.clips.iter().find(|clip| clip.timeline_start == from))
            .map(|clip| clip.id)
            .ok_or("The selection could not be cut where two clips overlap")?;
        send(Operation::DeleteClip { clip: closing.clip }, &mut working)?;
        last_first.push(after);
    }
    // From the end back, so closing one piece does not move the next.
    for clip in last_first.into_iter().rev() {
        send(Operation::RippleDeleteClip { clip }, &mut working)?;
    }
    Ok(operations)
}

fn span(document: &Document, clip: &Clip) -> Result<Range<TimeCode>, String> {
    let duration = document
        .clip_duration(clip)
        .map_err(|error| error.to_string())?;
    let end = clip
        .timeline_start
        .checked_add(duration)
        .ok_or("Clip end overflowed")?;
    Ok(clip.timeline_start..end)
}

fn track_of(document: &Document, clip: ClipId) -> Option<TrackId> {
    document
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|held| held.id == clip))
        .map(|track| track.id)
}

#[cfg(test)]
mod tests {
    use kinewright_core::{
        AssetId, ClipContent, LinkId, MediaAsset, MediaKind, Rational, Track, TrackKind,
    };

    use super::*;

    fn clip(id: u64, at: i64, link: Option<u64>) -> Clip {
        let mut clip = Clip::showing(
            ClipId(id),
            ClipContent::Media,
            TimeCode(0)..TimeCode(10),
            TimeCode(at),
        );
        clip.asset = AssetId(1);
        clip.link = link.map(LinkId);
        clip
    }

    /// Three linked pairs side by side with gaps between, 1+11, 2+12 and 3+13,
    /// then clip 4 alone, and clip 5 on a second video track over clip 2.
    fn document() -> Document {
        let track = |id, kind, clips| Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips,
        };
        let document = Document {
            tracks: vec![
                track(
                    1,
                    TrackKind::Video,
                    vec![
                        clip(1, 0, Some(1)),
                        clip(2, 20, Some(2)),
                        clip(3, 40, Some(3)),
                        clip(4, 60, None),
                    ],
                ),
                track(
                    2,
                    TrackKind::Audio,
                    vec![
                        clip(11, 0, Some(1)),
                        clip(12, 20, Some(2)),
                        clip(13, 40, Some(3)),
                    ],
                ),
                track(3, TrackKind::Video, vec![clip(5, 25, None)]),
            ],
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "shot.mp4".into(),
                name: "shot.mp4".to_owned(),
                duration: TimeCode(400),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::AudioVideo,
                resolution: Some((1_920, 1_080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1_920, 1_080),
            duration: TimeCode(70),
            ..Document::default()
        };
        document.validate().expect("the fixture is a legal project");
        document
    }

    fn ids(clips: &BTreeSet<ClipId>) -> Vec<u64> {
        clips.iter().map(|clip| clip.0).collect()
    }

    fn selected(selection: &Selection, document: &Document) -> Vec<u64> {
        ids(&selection.with_links(document))
    }

    #[test]
    fn a_plain_click_selects_one_clip_with_its_linked_sound() {
        let document = document();
        let all = Selection::default().all(&document);
        let one = all.clicked(&document, ClipId(2), Pick::One);
        assert_eq!(one, Selection::one(ClipId(2)));
        assert_eq!(selected(&one, &document), [2, 12]);
    }

    #[test]
    fn a_toggle_adds_a_pair_and_takes_it_away_by_either_half() {
        let document = document();
        let one = Selection::one(ClipId(1));
        let two = one.clicked(&document, ClipId(3), Pick::Toggle);
        assert_eq!(
            two.main(),
            Some(ClipId(3)),
            "the one just picked is the main"
        );
        assert_eq!(selected(&two, &document), [1, 3, 11, 13]);
        let back = two.clicked(&document, ClipId(13), Pick::Toggle);
        assert_eq!(selected(&back, &document), [1, 11]);
        assert_eq!(back.main(), Some(ClipId(1)), "another clip takes over");
        let none = back.clicked(&document, ClipId(1), Pick::Toggle);
        assert_eq!(none, Selection::default());
    }

    #[test]
    fn extending_selects_every_clip_between_on_the_same_track() {
        let document = document();
        let one = Selection::one(ClipId(1));
        let range = one.clicked(&document, ClipId(3), Pick::Extend);
        assert_eq!(range.main(), Some(ClipId(1)), "the range keeps its start");
        assert_eq!(selected(&range, &document), [1, 2, 3, 11, 12, 13]);
        // From the main clip's linked sound, along the sound track.
        let along = one.clicked(&document, ClipId(12), Pick::Extend);
        assert_eq!(selected(&along, &document), [1, 2, 11, 12]);
        // Nothing on that track is selected yet: only the clip joins.
        let across = one.clicked(&document, ClipId(5), Pick::Extend);
        assert_eq!(selected(&across, &document), [1, 5, 11]);
        let first = Selection::default().clicked(&document, ClipId(4), Pick::Extend);
        assert_eq!(first, Selection::one(ClipId(4)));
    }

    #[test]
    fn a_box_replaces_the_selection_unless_it_adds_to_it() {
        let document = document();
        let one = Selection::one(ClipId(4));
        let boxed = one.boxed(&[ClipId(1), ClipId(2)], false);
        assert_eq!(selected(&boxed, &document), [1, 2, 11, 12]);
        let added = one.boxed(&[ClipId(1)], true);
        assert_eq!(selected(&added, &document), [1, 4, 11]);
        assert_eq!(one.boxed(&[], false), Selection::default());
    }

    #[test]
    fn everything_can_be_selected_and_gone_clips_drop_out() {
        let document = document();
        let all = Selection::one(ClipId(3)).all(&document);
        assert_eq!(all.main(), Some(ClipId(3)));
        assert_eq!(selected(&all, &document), [1, 2, 3, 4, 5, 11, 12, 13]);
        let mut fewer = document.clone();
        fewer.tracks[0].clips.retain(|clip| clip.id != ClipId(3));
        let left = all.still_in(&fewer);
        assert_ne!(left.main(), Some(ClipId(3)));
        assert!(left.main().is_some());
        assert!(!left.with_links(&fewer).contains(&ClipId(3)));
    }

    #[test]
    fn deleting_leaves_gaps_and_rippling_closes_each_covered_time_once() {
        let document = document();
        let selection = Selection::one(ClipId(1)).clicked(&document, ClipId(3), Pick::Toggle);
        let starts = |document: &Document| -> Vec<(u64, i64)> {
            document
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .map(|clip| (clip.id.0, clip.timeline_start.0))
                .collect()
        };
        let mut left = document.clone();
        let delete = delete_operations(&document, &selection, false, TimeCode(0)).unwrap();
        kinewright_core::apply_batch(&mut left, &delete).unwrap();
        assert_eq!(starts(&left), [(2, 20), (4, 60), (12, 20), (5, 25)]);

        let mut closed = document.clone();
        let ripple = delete_operations(&document, &selection, true, TimeCode(0)).unwrap();
        kinewright_core::apply_batch(&mut closed, &ripple).unwrap();
        // Ten frames go before clip 2 and ten more before clip 4.
        assert_eq!(starts(&closed), [(2, 10), (4, 40), (12, 10), (5, 15)]);
    }

    #[test]
    fn rippling_clips_that_overlap_in_time_closes_the_shared_time_once() {
        let document = document();
        // Clip 2 covers 20..30 and clip 5, a track above, 25..35.
        let selection = Selection::one(ClipId(2)).clicked(&document, ClipId(5), Pick::Toggle);
        let mut closed = document.clone();
        let ripple = delete_operations(&document, &selection, true, TimeCode(0)).unwrap();
        kinewright_core::apply_batch(&mut closed, &ripple).unwrap();
        let starts: Vec<(u64, i64)> = closed
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .map(|clip| (clip.id.0, clip.timeline_start.0))
            .collect();
        // Fifteen frames were covered, so what followed moves by fifteen.
        assert_eq!(starts, [(1, 0), (3, 25), (4, 45), (11, 0), (13, 25)]);
        closed.validate().unwrap();
    }
}
