use std::collections::{HashMap, HashSet};

use kinewright_core::{BatchError, Clip, ClipId, Document, Operation, TimeCode, Track};

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Split,
    TrimIn,
    TrimOut,
    Move,
}

fn linked_members<'a>(
    doc: &'a Document,
    primary: &Clip,
    aligned_duration: Option<TimeCode>,
) -> Result<Vec<(&'a Track, &'a Clip)>, String> {
    let mut group = Vec::new();
    for track in &doc.tracks {
        let mut members = track.clips.iter().filter(|member| {
            member.id == primary.id || (primary.link.is_some() && member.link == primary.link)
        });
        let Some(member) = members.next() else {
            continue;
        };
        if members.next().is_some() {
            return Err("Multiple linked clips on one track".into());
        }
        if member.sample_audio().is_some() {
            return Err("This recording needs sample editing".into());
        }
        if let Some(length) = aligned_duration
            && (member.timeline_start != primary.timeline_start
                || doc.clip_duration(member).map_err(|e| e.to_string())? != length)
        {
            return Err("Linked clips have different spans".into());
        }
        group.push((track, member));
    }
    Ok(group)
}

fn frame_members<'a>(
    doc: &'a Document,
    primary: &Clip,
) -> Result<Vec<(&'a Track, &'a Clip)>, String> {
    let members = linked_members(doc, primary, None)?;
    if members
        .iter()
        .any(|(_, clip)| !clip.content.is_media() || clip.time_remap.is_some())
    {
        return Err("This edit needs media without speed curves".into());
    }
    Ok(members)
}

pub(super) fn slip(
    doc: &Document,
    clip: ClipId,
    delta: TimeCode,
) -> Result<Vec<Operation>, String> {
    let primary = doc.clip(clip).ok_or("Missing clip")?;
    let fps = |clip: &Clip| doc.asset(clip.asset).map(|asset| asset.fps);
    let shift = |at: TimeCode| at.checked_add(delta).ok_or("Invalid position");
    let duration = |clip: &Clip| doc.clip_duration(clip).map_err(|e| e.to_string());
    let mut operations = Vec::new();
    for (_, member) in frame_members(doc, primary)? {
        if fps(member) != fps(primary) || member.speed_percent != primary.speed_percent {
            return Err("Linked clips have different playback rates".into());
        }
        let mut slipped = member.clone();
        slipped.source_range = shift(member.source_range.start)?..shift(member.source_range.end)?;
        if duration(&slipped)? != duration(member)? {
            return Err("Slip would change clip duration".into());
        }
        operations.push(Operation::SlipClip {
            clip: member.id,
            new_source_in: slipped.source_range.start,
        });
    }
    Ok(operations)
}

pub(super) fn roll(
    doc: &Document,
    clip: ClipId,
    delta: TimeCode,
) -> Result<Vec<Operation>, String> {
    let pair = doc
        .tracks
        .iter()
        .flat_map(|track| track.clips.windows(2))
        .find(|pair| pair[0].id == clip)
        .ok_or("No next clip")?;
    let outgoing = frame_members(doc, &pair[0])?;
    let incoming = frame_members(doc, &pair[1])?;
    if outgoing
        .iter()
        .map(|(track, _)| track.id)
        .ne(incoming.iter().map(|(track, _)| track.id))
    {
        return Err("Linked clips do not meet on every track".into());
    }
    let mut operations = Vec::new();
    for ((_, left), (_, right)) in outgoing.into_iter().zip(incoming) {
        operations.push(Operation::RollEdit {
            left_clip: left.id,
            right_clip: right.id,
            to: right
                .timeline_start
                .checked_add(delta)
                .ok_or("Invalid position")?,
        });
    }
    Ok(operations)
}

fn ripple_delete(doc: &Document, clip: ClipId) -> Result<Operation, String> {
    let ripple = Operation::RippleDeleteClip { clip };
    let shifted: HashSet<_> = ripple.indirect_span_edits(doc).into_iter().collect();
    let mut links = HashMap::new();
    for member in doc.tracks.iter().flat_map(|track| &track.clips) {
        let Some(link) = member.link else { continue };
        let moves = shifted.contains(&member.id);
        if links
            .insert(link, moves)
            .is_some_and(|other| other != moves)
        {
            return Err("Ripple would move linked clips apart".into());
        }
    }
    Ok(ripple)
}

pub(super) fn delete(doc: &Document, clip: ClipId, ripple: bool) -> Result<Vec<Operation>, String> {
    let primary = doc.clip(clip).ok_or("Missing clip")?;
    let length = doc.clip_duration(primary).map_err(|e| e.to_string())?;
    let group = linked_members(doc, primary, ripple.then_some(length))?;
    let clip_count: usize = doc.tracks.iter().map(|track| track.clips.len()).sum();
    if group.len() == clip_count {
        return Err("The timeline needs at least one clip".into());
    }
    let mut operations = group
        .into_iter()
        .filter(|(_, member)| member.id != clip)
        .map(|(_, member)| Operation::DeleteClip { clip: member.id })
        .collect::<Vec<_>>();
    operations.push(if ripple {
        ripple_delete(doc, clip)?
    } else {
        Operation::DeleteClip { clip }
    });
    Ok(operations)
}

pub(super) fn plan(
    doc: &Document,
    clip: ClipId,
    at: TimeCode,
    edit: Edit,
) -> Result<(Vec<Operation>, ClipId), String> {
    let primary = doc.clip(clip).ok_or("Missing clip")?;
    let duration = |member| doc.clip_duration(member).map_err(|error| error.to_string());
    let length = duration(primary)?;
    let delta = at
        .checked_sub(primary.timeline_start)
        .ok_or("Invalid position")?;
    if delta == TimeCode::ZERO
        || (!matches!(edit, Edit::Move) && !(TimeCode::ZERO..length).contains(&delta))
    {
        return Err("Invalid position".into());
    }
    let mut operations = Vec::new();
    let mut selected = clip;
    let mut scratch = None;
    let mut after = Vec::new();
    let span = (!matches!(edit, Edit::Move)).then_some(length);
    for (track, member) in linked_members(doc, primary, span)? {
        if matches!(edit, Edit::Move) {
            let to = member
                .timeline_start
                .checked_add(delta)
                .ok_or("Invalid move")?;
            if to < TimeCode::ZERO || to.checked_add(duration(member)?).is_none() {
                return Err("Invalid move".into());
            }
            operations.push(Operation::MoveClip {
                clip: member.id,
                to_track: track.id,
                to,
            });
            continue;
        }
        if member.time_remap.is_some() && matches!(edit, Edit::TrimIn | Edit::TrimOut) {
            return Err("Cannot trim a speed curve".into());
        }
        let working = scratch.get_or_insert_with(|| doc.clone());
        if matches!(edit, Edit::TrimIn) && member.transition_in.is_some() {
            Operation::RemoveTransition { clip: member.id }
                .apply_to_unpublished(working)
                .map_err(|e| e.to_string())?;
        }
        let right = working.next_clip_id().map_err(|error| error.to_string())?;
        let split = Operation::SplitClip {
            clip: member.id,
            at,
        };
        split
            .apply_to_unpublished(working)
            .map_err(|error| match error {
                BatchError::OperationFailed { error, .. } => error.to_string(),
                BatchError::Empty => "Missing cut".into(),
            })?;
        if matches!(edit, Edit::Split) {
            operations.push(split);
            after.push(right);
            if member.id == clip {
                selected = right;
            }
        } else {
            let keep = if matches!(edit, Edit::TrimIn) {
                right
            } else {
                member.id
            };
            let kept = working.clip(keep).ok_or("Missing cut")?;
            operations.push(Operation::TrimClip {
                clip: member.id,
                new_source: kept.source_range.clone(),
            });
        }
    }
    if primary.link.is_some() && !after.is_empty() {
        operations.push(if after.len() == 1 {
            Operation::UnlinkClips { clips: after }
        } else {
            Operation::LinkClips { clips: after }
        });
    }
    Ok((operations, selected))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use kinewright_core::{
        AssetId, Clip, ClipContent, Command, LinkId, MediaAsset, MediaKind, Rational, Track,
        TrackId, TrackKind,
        undo::{History, RetentionPolicy, RoleBounds},
    };

    const VIDEO: ClipId = ClipId(1);
    const AUDIO: ClipId = ClipId(2);

    pub(crate) fn linked() -> Document {
        let track = |id: ClipId, kind| {
            let mut clip = Clip::showing(
                id,
                ClipContent::Media,
                TimeCode(100)..TimeCode(130),
                TimeCode(10),
            );
            clip.asset = AssetId(1);
            clip.link = Some(LinkId(1));
            clip.picture_only = kind == TrackKind::Video;
            Track {
                id: TrackId(id.0),
                name: None,
                kind,
                sync_lock: true,
                clips: vec![clip],
            }
        };
        Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode(70),
            media_pool: vec![MediaAsset {
                id: AssetId(1),
                path: "shot.mov".into(),
                name: "shot".into(),
                kind: MediaKind::AudioVideo,
                fps: Rational::new(30, 1).unwrap(),
                duration: TimeCode(200),
                resolution: Some((1920, 1080)),
                remote_locator: None,
                source_fingerprint: Default::default(),
                color_description: Default::default(),
                hdr_source_metadata: vec![],
                assumed_from: None,
            }],
            tracks: vec![
                track(VIDEO, TrackKind::Video),
                track(AUDIO, TrackKind::Audio),
            ],
            ..Document::default()
        }
    }

    fn apply(history: &mut History, id: ClipId, at: i64, edit: Edit) -> ClipId {
        let (operations, selected) = plan(history.document(), id, TimeCode(at), edit).unwrap();
        history.execute(Command::DoBatch(operations)).unwrap();
        selected
    }

    #[test]
    fn moving_the_selected_right_half_leaves_the_linked_left_pair_in_place() {
        let mut history =
            History::new(linked(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        let selected = apply(&mut history, AUDIO, 30, Edit::Split);
        assert_eq!(selected, history.document().tracks[1].clips[1].id);
        let cut = history.document().clone();
        assert_eq!(apply(&mut history, selected, 40, Edit::Move), selected);
        for track in &history.document().tracks {
            let [left, right] = track.clips.as_slice() else {
                panic!()
            };
            assert_eq!(left.timeline_start, TimeCode(10));
            assert_eq!(left.source_range, TimeCode(100)..TimeCode(110));
            assert_eq!(right.timeline_start, TimeCode(40));
            assert_eq!(right.source_range, TimeCode(110)..TimeCode(130));
            assert_ne!(left.link, right.link);
        }
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document(), &cut);
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &linked());
    }

    #[test]
    fn trims_preserve_linked_ranges_and_validate_the_transition_on_the_kept_clip() {
        let mut doc = linked();
        let transition = kinewright_core::Transition {
            name: "wipe_left".into(),
            duration: TimeCode(20),
        };
        doc.tracks[0].clips[0].transition_in = Some(transition.clone());
        let mut history = History::new(doc, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        assert_eq!(apply(&mut history, VIDEO, 24, Edit::TrimIn), VIDEO);
        assert_eq!(apply(&mut history, AUDIO, 62, Edit::TrimOut), AUDIO);
        for id in [VIDEO, AUDIO] {
            let clip = history.document().clip(id).unwrap();
            assert_eq!(clip.timeline_start, TimeCode(24));
            assert_eq!(clip.source_range, TimeCode(107)..TimeCode(126));
        }
        assert_eq!(history.document().duration, TimeCode(62));
        let cut = history.document().clone();
        assert_eq!(cut.clip(VIDEO).unwrap().transition_in, Some(transition));
        let (ops, _) = plan(&cut, AUDIO, TimeCode(50), Edit::TrimIn).unwrap();
        assert!(history.execute(Command::DoBatch(ops)).is_err());
        assert_eq!(history.document(), &cut);
    }

    #[test]
    fn linked_moves_preserve_offsets_and_refuse_negative_starts() {
        let mut doc = linked();
        doc.tracks[1].clips[0].timeline_start = TimeCode(5);
        assert!(plan(&doc, VIDEO, TimeCode(4), Edit::Move).is_err());
        assert!(plan(&doc, VIDEO, TimeCode(30), Edit::TrimIn).is_err());
        let mut history = History::new(doc, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        apply(&mut history, VIDEO, 5, Edit::Move);
        assert_eq!(
            history.document().clip(AUDIO).unwrap().timeline_start,
            TimeCode(0)
        );
        assert_eq!(
            history.document().clip(VIDEO).unwrap().timeline_start,
            TimeCode(5)
        );
    }

    #[test]
    fn unlinked_cuts_ignore_other_tracks_and_overlap_rejection_is_atomic() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            track.clips[0].link = None;
        }
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        let selected = apply(&mut history, VIDEO, 30, Edit::Split);
        let cut = history.document().clone();
        assert_eq!(cut.tracks[1], doc.tracks[1]);
        assert_eq!(cut.clip(selected).unwrap().timeline_start, TimeCode(30));
        let (operations, _) = plan(&cut, selected, TimeCode(29), Edit::Move).unwrap();
        assert!(history.execute(Command::DoBatch(operations)).is_err());
        assert_eq!(history.document(), &cut);
    }

    #[test]
    fn refuses_empty_out_of_range_and_unrepresentable_edits() {
        let mut doc = linked();
        let video = &mut doc.tracks[0].clips[0];
        video.speed_percent = 200;
        video.source_range.end = TimeCode(160);
        doc.validate().unwrap();
        for edit in [Edit::Split, Edit::TrimIn, Edit::TrimOut] {
            for at in [0, 10, 31, 70, 80] {
                assert!(plan(&doc, VIDEO, TimeCode(at), edit).is_err());
            }
        }
        assert!(plan(&doc, VIDEO, TimeCode(10), Edit::Move).is_err());
        assert!(plan(&doc, VIDEO, TimeCode(i64::MAX), Edit::Move).is_err());
    }
}
