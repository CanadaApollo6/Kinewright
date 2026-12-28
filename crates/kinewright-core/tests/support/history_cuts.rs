//! Infer compound cuts from the timeline intervals in the history fixtures.
//! The production kernel records splits as they happen.
use kinewright_core::{Clip, ClipId, Document, Operation, ThreePointMode};
use std::collections::BTreeSet;

#[derive(Default)]
pub struct Cuts {
    pub reused: BTreeSet<ClipId>,
    pub pieces: Vec<(ClipId, Clip)>,
}

pub fn observe(before: &Document, after: &Document, edit: &Operation) -> Cuts {
    let mut cuts = Cuts::default();
    let last = |n| {
        let mut ids: Vec<_> = after.every_clip().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.into_iter().rev().take(n).collect::<BTreeSet<_>>()
    };
    let (mode, placed) = match edit.edit() {
        Operation::ThreePointEdit { mode, .. } => (*mode, last(1)),
        Operation::PatchedThreePointEdit {
            mode,
            video_track,
            audio_track,
            ..
        } => (
            *mode,
            last(usize::from(video_track.is_some()) + usize::from(audio_track.is_some())),
        ),
        Operation::PasteClips { mode, clips, .. } => {
            (*mode, clips.iter().map(|p| p.clip.id).collect())
        }
        Operation::OverwriteMove { moves } => (
            ThreePointMode::Overwrite,
            moves.iter().map(|m| m.clip).collect(),
        ),
        _ => return cuts,
    };
    if !matches!(edit.edit(), Operation::OverwriteMove { .. }) {
        cuts.reused.extend(
            before
                .every_clip()
                .map(|c| c.id)
                .filter(|id| placed.contains(id)),
        );
    }
    for (old, timeline) in before.timelines().zip(after.timelines()) {
        assert_eq!(old.id, timeline.id);
        let duration = |c: &Clip| timeline.clip_duration(c).unwrap().0;
        let inserted = || {
            timeline
                .tracks
                .iter()
                .flat_map(|t| &t.clips)
                .filter(|c| placed.contains(&c.id))
        };
        let gap = if mode == ThreePointMode::Insert {
            inserted()
                .map(|c| c.timeline_start.0 + duration(c))
                .max()
                .unwrap_or(0)
                - inserted().map(|c| c.timeline_start.0).min().unwrap_or(0)
        } else {
            0
        };
        for track in timeline.tracks {
            let prior = old.tracks.iter().find(|t| t.id == track.id).unwrap();
            for piece in track.clips.iter().filter(|c| !placed.contains(&c.id)) {
                let kept = prior.clips.iter().find(|c| c.id == piece.id);
                let at = piece.timeline_start.0 - gap;
                let parent = kept.unwrap_or_else(|| {
                    prior
                        .clips
                        .iter()
                        .find(|c| {
                            let start = c.timeline_start.0;
                            start < at && at < start + old.clip_duration(c).unwrap().0
                        })
                        .expect("new piece lies within the old placement")
                });
                if duration(piece) < old.clip_duration(parent).unwrap().0 {
                    if piece.id != parent.id && before.every_clip().any(|c| c.id == piece.id) {
                        cuts.reused.insert(piece.id);
                    }
                    cuts.pieces.push((parent.id, piece.clone()));
                }
            }
        }
    }
    cuts
}
