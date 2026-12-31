use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};

use kinewright_core::{
    AssetId, BatchError, ClipId, Document, LinkId, MediaKind, Operation, ThreePointMode, TimeCode,
    TrackId, TrackKind,
};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Append,
    Insert,
    Overwrite,
}

pub(super) fn plan(
    doc: &Document,
    asset: AssetId,
    source: Range<TimeCode>,
    at: TimeCode,
    video: Option<TrackId>,
    audio: Option<TrackId>,
    mode: Mode,
) -> Result<(Vec<Operation>, ClipId), String> {
    let media = doc.asset(asset).ok_or("Missing asset")?;
    if media.kind == MediaKind::Image {
        if !matches!(mode, Mode::Append) || source != (TimeCode::ZERO..media.duration) {
            return Err("Append the whole image".into());
        }
        let (Some(track), None) = (video, audio) else {
            return Err("Choose one video track".into());
        };
        if !doc
            .tracks
            .iter()
            .any(|t| t.id == track && t.kind == TrackKind::Video)
        {
            return Err("No video track".into());
        }
        return crate::append::still(doc, media, track);
    }
    let (at, mode) = match mode {
        Mode::Append => (doc.duration, ThreePointMode::Overwrite),
        Mode::Insert => (at, ThreePointMode::Insert),
        Mode::Overwrite => (at, ThreePointMode::Overwrite),
    };
    let edit = Operation::PatchedThreePointEdit {
        asset,
        source_in: Some(source.start),
        source_out: Some(source.end),
        timeline_in: Some(at),
        timeline_out: None,
        mode,
        video_track: video,
        audio_track: audio,
    };
    let mut placed = doc.clone();
    let preview = |op: &Operation, doc: &mut Document| {
        op.apply_to_unpublished(doc).map_err(|e| match e {
            BatchError::OperationFailed { error, .. } => error.to_string(),
            BatchError::Empty => "Missing edit".into(),
        })
    };
    preview(&edit, &mut placed)?;
    let selected = placed
        .tracks
        .iter()
        .filter(|track| Some(track.id) == video.or(audio))
        .flat_map(|track| &track.clips)
        .find(|clip| clip.timeline_start == at && clip.asset == asset)
        .ok_or("Missing placed clip")?;
    let id = selected.id;
    let mut operations = vec![edit];
    if at < doc.duration {
        let duration = placed.clip_duration(selected).map_err(|e| e.to_string())?;
        let end = at.checked_add(duration).ok_or("Invalid position")?;
        let touched = operations[0].indirect_span_edits(doc).into_iter().collect();
        for op in separate_links(doc, &placed, &touched, at..end, mode)? {
            preview(&op, &mut placed)?;
            operations.push(op);
        }
    }
    Ok((operations, id))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Partner {
    Left,
    Right,
    Inside,
}

#[derive(Default)]
struct Fragments {
    left: Vec<ClipId>,
    right: Vec<ClipId>,
    partner: Option<Partner>,
}

fn separate_links(
    before: &Document,
    after: &Document,
    touched: &HashSet<ClipId>,
    span: Range<TimeCode>,
    mode: ThreePointMode,
) -> Result<Vec<Operation>, String> {
    let mut groups = BTreeMap::<LinkId, Fragments>::new();
    let mut untouched = HashSet::new();
    for clip in before.tracks.iter().flat_map(|track| &track.clips) {
        if let Some(link) = clip.link {
            if touched.contains(&clip.id) {
                groups.entry(link).or_default();
            } else {
                untouched.insert(clip.id);
            }
        }
    }
    for clip in after.tracks.iter().flat_map(|track| &track.clips) {
        if !untouched.contains(&clip.id)
            && let Some(group) = clip.link.and_then(|link| groups.get_mut(&link))
        {
            if clip.timeline_start < span.start {
                group.left.push(clip.id);
            } else {
                group.right.push(clip.id);
            }
        }
    }
    for track in &before.tracks {
        let mut seen = HashSet::new();
        for clip in &track.clips {
            let Some(link) = clip.link else { continue };
            let Some(group) = groups.get_mut(&link) else {
                continue;
            };
            if !seen.insert(link) {
                return Err("Multiple linked clips on one track".into());
            }
            if untouched.contains(&clip.id) {
                let length = before.clip_duration(clip).map_err(|e| e.to_string())?;
                let end = clip
                    .timeline_start
                    .checked_add(length)
                    .ok_or("Invalid position")?;
                if mode == ThreePointMode::Insert && (end > span.start || group.left.is_empty()) {
                    return Err("Ripple would move linked clips apart".into());
                }
                let partner = match (clip.timeline_start < span.start, end > span.end) {
                    (true, true) => continue,
                    (true, false) => Partner::Left,
                    (false, true) => Partner::Right,
                    (false, false) => Partner::Inside,
                };
                if group
                    .partner
                    .replace(partner)
                    .is_some_and(|old| old != partner)
                {
                    return Err("Cannot separate these linked clips".into());
                }
            }
        }
    }
    let mut operations = Vec::new();
    let mut separate = |clips: Vec<ClipId>| match clips.len() {
        0 => (),
        1 => operations.push(Operation::UnlinkClips { clips }),
        _ => operations.push(Operation::LinkClips { clips }),
    };
    for Fragments {
        left,
        right,
        partner,
    } in groups.into_values()
    {
        match partner {
            Some(Partner::Inside) => {
                separate(left);
                separate(right);
            }
            Some(Partner::Left) => separate(right),
            Some(Partner::Right) => separate(left),
            None if left.is_empty() || right.is_empty() => (),
            None if left.len() == 1 && right.len() > 1 => separate(left),
            None => separate(right),
        }
    }
    Ok(operations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{self, Edit, tests::linked};
    use kinewright_core::{
        ClipContent, Command, MediaAsset, apply_batch,
        undo::{History, RetentionPolicy, RoleBounds},
    };

    const SHOT: AssetId = AssetId(1);
    const V1: Option<TrackId> = Some(TrackId(1));
    const A1: Option<TrackId> = Some(TrackId(2));
    const V2: Option<TrackId> = Some(TrackId(3));
    const A2: Option<TrackId> = Some(TrackId(4));

    fn two_pairs() -> Document {
        let mut doc = linked();
        for mut track in linked().tracks {
            track.id.0 += 2;
            track.clips.clear();
            doc.tracks.push(track);
        }
        doc
    }

    #[test]
    fn first_append_keeps_the_last_source_frame_and_plays_sound_once() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            track.clips.clear();
        }
        doc.duration = TimeCode::ZERO;
        doc.tracks.reverse();
        let marks = TimeCode(199)..TimeCode(200);
        let (ops, selected) = plan(
            &doc,
            SHOT,
            marks.clone(),
            TimeCode(43),
            V1,
            A1,
            Mode::Append,
        )
        .unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(doc.duration, TimeCode(2));
        let audio = &doc.tracks[0].clips[0];
        let video = &doc.tracks[1].clips[0];
        assert_eq!(selected, video.id);
        assert!(video.link.is_some() && video.link == audio.link);
        assert!(!doc.clip_plays_media(video) && doc.clip_plays_media(audio));
        for clip in [video, audio] {
            assert_eq!(clip.timeline_start, TimeCode::ZERO);
            assert_eq!(clip.source_range, marks);
        }
    }

    #[test]
    fn inserting_or_overwriting_inside_a_pair_leaves_three_editable_pairs() {
        for (mode, end, right_in) in [(Mode::Insert, 80, 110), (Mode::Overwrite, 70, 115)] {
            let mut history =
                History::new(linked(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
            let marks = TimeCode(7)..TimeCode(12);
            let (ops, selected) =
                plan(history.document(), SHOT, marks, TimeCode(30), V1, A1, mode).unwrap();
            history.execute(Command::DoBatch(ops)).unwrap();
            let doc = history.document();
            assert_eq!(doc.duration, TimeCode(end));
            let video = &doc.tracks[0].clips;
            assert_eq!(selected, video[1].id);
            for track in &doc.tracks {
                let [left, new, right] = track.clips.as_slice() else {
                    panic!()
                };
                for (clip, picture) in track.clips.iter().zip(video) {
                    assert!(clip.link.is_some() && clip.link == picture.link);
                }
                assert_ne!(left.link, new.link);
                assert_ne!(new.link, right.link);
                assert_ne!(left.link, right.link);
                assert_eq!(left.id, ClipId(track.id.0));
                assert_eq!(left.source_range, TimeCode(100)..TimeCode(110));
                assert_eq!(new.timeline_start, TimeCode(30));
                assert_eq!(new.source_range, TimeCode(7)..TimeCode(12));
                assert_eq!(right.timeline_start, TimeCode(40));
                assert_eq!(right.source_range, TimeCode(right_in)..TimeCode(130));
            }
            let (trim, _) = cut::plan(doc, video[2].id, TimeCode(44), Edit::TrimIn).unwrap();
            history.execute(Command::DoBatch(trim)).unwrap();
            for track in &history.document().tracks {
                assert_eq!(track.clips[2].source_range.start, TimeCode(right_in + 2));
                assert_eq!(track.clips[0].source_range, TimeCode(100)..TimeCode(110));
            }
            history.execute(Command::Undo).unwrap();
            history.execute(Command::Undo).unwrap();
            assert_eq!(history.document().as_ref(), &linked());
        }
    }

    #[test]
    fn secondary_routes_respect_disabled_streams_and_leave_the_first_pair_alone() {
        let mut doc = two_pairs();
        for (at, video, audio, lane) in [(10, V2, None, 2), (20, None, A2, 3), (30, V2, A2, 2)] {
            let marks = TimeCode(5)..TimeCode(10);
            let (ops, selected) = plan(
                &doc,
                SHOT,
                marks,
                TimeCode(at),
                video,
                audio,
                Mode::Overwrite,
            )
            .unwrap();
            apply_batch(&mut doc, &ops).unwrap();
            assert_eq!(doc.tracks[lane].clips.last().unwrap().id, selected);
        }
        assert_eq!(doc.tracks[..2], linked().tracks);
        let [picture, video] = doc.tracks[2].clips.as_slice() else {
            panic!()
        };
        let [sound, audio] = doc.tracks[3].clips.as_slice() else {
            panic!()
        };
        assert!(picture.picture_only && picture.link.is_none());
        assert!(doc.clip_plays_media(sound) && sound.link.is_none());
        assert!(video.link.is_some() && video.link == audio.link);
    }

    #[test]
    fn picture_only_overwrite_never_cuts_the_sound_or_groups_two_pictures() {
        let mut doc = linked();
        let marks = TimeCode(5)..TimeCode(10);
        let (ops, _) = plan(&doc, SHOT, marks, TimeCode(30), V1, None, Mode::Overwrite).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(doc.tracks[1], linked().tracks[1]);
        let [left, patch, right] = doc.tracks[0].clips.as_slice() else {
            panic!()
        };
        assert_eq!(left.link, doc.tracks[1].clips[0].link);
        assert!(right.link.is_none() && patch.link.is_none());
        assert!(doc.tracks[0].clips.iter().all(|c| c.picture_only));
    }

    #[test]
    fn a_still_appends_fitted_to_the_requested_video_track_only() {
        let mut doc = two_pairs();
        let image = AssetId(2);
        doc.media_pool.push(MediaAsset {
            id: image,
            kind: MediaKind::Image,
            duration: TimeCode(1),
            ..doc.media_pool[0].clone()
        });
        let place = |mode, video, audio| {
            plan(
                &doc,
                image,
                TimeCode::ZERO..TimeCode(1),
                TimeCode(10),
                video,
                audio,
                mode,
            )
        };
        assert!(place(Mode::Insert, V2, None).is_err());
        assert!(place(Mode::Overwrite, V2, None).is_err());
        assert!(place(Mode::Append, A1, None).is_err());
        assert!(place(Mode::Append, V2, A2).is_err());
        let (ops, selected) = place(Mode::Append, V2, None).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let still = &doc.tracks[2].clips[0];
        assert_eq!(still.id, selected);
        assert!(matches!(still.content, ClipContent::Freeze(_)));
        assert_eq!(still.timeline_start, TimeCode(70));
        assert_eq!(doc.duration, TimeCode(370));
        assert_eq!(still.effects[0].name, "transform");
        assert_eq!(doc.tracks[..2], linked().tracks);
    }

    #[test]
    fn bad_routes_and_bounds_do_not_fall_back_to_the_whole_source() {
        let doc = linked();
        let at = TimeCode(20);
        for (video, audio) in [(None, None), (A1, V1), (V1, V1), (V2, A1)] {
            let marks = TimeCode(5)..TimeCode(10);
            assert!(plan(&doc, SHOT, marks, at, video, audio, Mode::Append).is_err());
        }
        for (start, end) in [(-1, 10), (5, 5), (199, 201)] {
            let marks = TimeCode(start)..TimeCode(end);
            assert!(plan(&doc, SHOT, marks, at, V1, A1, Mode::Insert).is_err());
        }
    }

    #[test]
    fn a_staggered_cut_keeps_the_returning_pair_when_the_lead_in_is_deleted() {
        let mut staggered = linked();
        let marks = TimeCode(0)..TimeCode(10);
        let (ops, _) = plan(
            &staggered,
            SHOT,
            marks,
            TimeCode(10),
            V1,
            None,
            Mode::Overwrite,
        )
        .unwrap();
        apply_batch(&mut staggered, &ops).unwrap();
        for (mode, at, len, audio_at, audio_in, video_in) in [
            (Mode::Overwrite, 20, 10, 40, 115, 115),
            (Mode::Insert, 20, 5, 30, 105, 110),
            (Mode::Insert, 30, 5, 40, 110, 110),
        ] {
            let mut doc = staggered.clone();
            let marks = TimeCode(0)..TimeCode(len);
            let (ops, _) = plan(&doc, SHOT, marks, TimeCode(at), V1, A1, mode).unwrap();
            apply_batch(&mut doc, &ops).unwrap();
            let lead = doc.tracks[1].clips[0].id;
            let video = doc.tracks[0].clips.last().unwrap().clone();
            let audio = doc.tracks[1].clips.last().unwrap().clone();
            let delete = cut::delete(&doc, lead, false).unwrap();
            apply_batch(&mut doc, &delete).unwrap();
            assert_eq!(doc.clip(video.id), Some(&video));
            assert_eq!(doc.clip(audio.id), Some(&audio));
            assert!(video.link.is_some() && video.link == audio.link);
            assert_eq!(video.timeline_start, TimeCode(40));
            assert_eq!(audio.timeline_start, TimeCode(audio_at));
            assert_eq!(video.source_range, TimeCode(video_in)..TimeCode(130));
            assert_eq!(audio.source_range, TimeCode(audio_in)..TimeCode(130));
        }
    }

    #[test]
    fn an_unpatched_late_partner_stays_with_the_returning_picture() {
        for start in [36, 40, 48] {
            let mut doc = linked();
            let audio = &mut doc.tracks[1].clips[0];
            audio.timeline_start = TimeCode(start);
            audio.source_range.start = TimeCode(100 + (start - 10) / 2);
            let original = audio.clone();
            let marks = TimeCode(0)..TimeCode(5);
            let (ops, _) =
                plan(&doc, SHOT, marks, TimeCode(30), V1, None, Mode::Overwrite).unwrap();
            apply_batch(&mut doc, &ops).unwrap();
            let [left, _, right] = doc.tracks[0].clips.as_slice() else {
                panic!()
            };
            assert_eq!(right.link, original.link);
            assert_ne!(left.link, right.link);
            assert_eq!(doc.tracks[1].clips, [original]);
        }
    }

    #[test]
    fn an_insert_cannot_ripple_only_one_partner_even_from_another_lane() {
        for (lock_v, lock_a, video, audio) in [
            (true, false, V1, None),
            (false, false, V1, None),
            (true, false, V2, None),
            (false, true, None, A2),
        ] {
            let mut doc = two_pairs();
            doc.tracks[0].sync_lock = lock_v;
            doc.tracks[1].sync_lock = lock_a;
            for at in [0, 30] {
                let marks = TimeCode(1)..TimeCode(6);
                assert!(plan(&doc, SHOT, marks, TimeCode(at), video, audio, Mode::Insert).is_err());
            }
        }
    }

    #[test]
    fn paired_ripples_follow_the_target_lanes_and_sync_locks() {
        for (lock, video, audio, start) in [
            (true, V2, None, 20),
            (false, V2, None, 10),
            (false, V1, A1, 20),
        ] {
            let mut doc = two_pairs();
            for t in &mut doc.tracks {
                t.sync_lock = lock;
            }
            let marks = TimeCode(1)..TimeCode(6);
            let (ops, _) =
                plan(&doc, SHOT, marks, TimeCode(0), video, audio, Mode::Insert).unwrap();
            apply_batch(&mut doc, &ops).unwrap();
            for id in [ClipId(1), ClipId(2)] {
                let clip = doc.clip(id).unwrap();
                assert_eq!(clip.timeline_start, TimeCode(start));
                assert_eq!(clip.source_range, TimeCode(100)..TimeCode(130));
            }
        }
    }

    #[test]
    fn split_link_exhaustion_fails_while_planning() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            track.clips[0].link = Some(kinewright_core::LinkId(u64::MAX - 1));
        }
        let marks = TimeCode(1)..TimeCode(6);
        assert!(plan(&doc, SHOT, marks, TimeCode(30), V1, A1, Mode::Insert).is_err());
    }

    #[test]
    fn a_continuous_partner_keeps_its_only_surviving_picture() {
        let mut doc = linked();
        let video = &mut doc.tracks[0].clips[0];
        video.timeline_start = TimeCode(30);
        video.source_range.start = TimeCode(110);
        let marks = TimeCode(0)..TimeCode(10);
        let (ops, _) = plan(&doc, SHOT, marks, TimeCode(20), V1, None, Mode::Overwrite).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(doc.tracks[1], linked().tracks[1]);
        let right = &doc.tracks[0].clips[1];
        assert_eq!(right.timeline_start, TimeCode(40));
        assert_eq!(right.link, doc.tracks[1].clips[0].link);
    }

    #[test]
    fn a_partner_entirely_inside_the_cut_has_no_matching_survivor() {
        let mut doc = linked();
        let audio = &mut doc.tracks[1].clips[0];
        audio.timeline_start = TimeCode(32);
        audio.source_range = TimeCode(111)..TimeCode(114);
        let marks = TimeCode(0)..TimeCode(5);
        let original = audio.clone();
        let (ops, _) = plan(&doc, SHOT, marks, TimeCode(30), V1, None, Mode::Overwrite).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(doc.tracks[1].clips, [original]);
        assert!(doc.tracks[0].clips.iter().all(|c| c.link.is_none()));
    }

    #[test]
    fn an_edit_with_multiple_linked_clips_on_one_lane_is_refused() {
        let mut doc = linked();
        Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(30),
        }
        .apply(&mut doc)
        .unwrap();
        let marks = TimeCode(0)..TimeCode(5);
        assert!(plan(&doc, SHOT, marks, TimeCode(40), V1, A1, Mode::Overwrite).is_err());
    }

    #[test]
    fn an_insert_cannot_change_the_offset_between_disjoint_linked_streams() {
        let mut doc = linked();
        doc.tracks[0].clips[0].source_range.end = TimeCode(105);
        doc.tracks[1].clips[0].timeline_start = TimeCode(40);
        doc.tracks[1].clips[0].source_range.start = TimeCode(115);
        doc.validate().unwrap();
        let marks = TimeCode(0)..TimeCode(5);
        assert!(plan(&doc, SHOT, marks, TimeCode(30), V1, A1, Mode::Insert).is_err());
    }

    #[test]
    fn partners_fixed_on_opposite_sides_of_a_cut_are_ambiguous() {
        let mut doc = linked();
        let mut late = doc.tracks[1].clone();
        late.id = TrackId(3);
        late.clips[0].id = ClipId(3);
        late.clips[0].timeline_start = TimeCode(40);
        late.clips[0].source_range.start = TimeCode(115);
        doc.tracks.push(late);
        doc.tracks[1].clips[0].source_range.end = TimeCode(110);
        doc.validate().unwrap();
        let marks = TimeCode(0)..TimeCode(5);
        assert!(plan(&doc, SHOT, marks, TimeCode(30), V1, None, Mode::Overwrite).is_err());
    }
}
