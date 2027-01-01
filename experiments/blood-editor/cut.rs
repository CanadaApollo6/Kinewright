use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use kinewright_core::{
    BatchError, Clip, ClipId, Document, LinkId, OpError, Operation, TimeCode, Track, TrackId,
};

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Split,
    TrimIn,
    TrimOut,
    Move,
}

pub(super) struct SelectedGroup {
    pub primary: ClipId,
    pub clips: BTreeSet<ClipId>,
}

pub(super) struct Plan {
    pub operations: Vec<Operation>,
    pub selected: Option<SelectedGroup>,
}

pub(super) fn link_group(doc: &Document, clip: ClipId) -> Vec<ClipId> {
    let Some(primary) = doc.clip(clip) else {
        return Vec::new();
    };
    let Some(link) = primary.link else {
        return vec![clip];
    };
    doc.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|member| member.link == Some(link))
        .map(|member| member.id)
        .collect()
}

pub(super) fn expand_selection<'a>(
    doc: &'a Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
) -> Result<Vec<(&'a Track, &'a Clip)>, String> {
    if !selected.contains(&primary) || doc.clip(primary).is_none() {
        return Err("Missing clip".into());
    }
    let mut links = HashSet::new();
    for &id in selected {
        let clip = doc.clip(id).ok_or("Missing clip")?;
        if let Some(link) = clip.link {
            links.insert(link);
        }
    }
    let mut group = Vec::new();
    for track in &doc.tracks {
        let mut seen_links = HashSet::new();
        for member in &track.clips {
            let included = selected.contains(&member.id)
                || member.link.is_some_and(|link| links.contains(&link));
            if !included {
                continue;
            }
            if let Some(link) = member.link
                && !seen_links.insert(link)
            {
                return Err("Multiple linked clips on one track".into());
            }
            if member.sample_audio().is_some() {
                return Err("This recording needs sample editing".into());
            }
            group.push((track, member));
        }
    }
    Ok(group)
}

pub(super) fn is_single_unit(doc: &Document, primary: ClipId, members: &[(&Track, &Clip)]) -> bool {
    let Some(clip) = doc.clip(primary) else {
        return false;
    };
    members.iter().all(|(_, member)| {
        member.id == primary || (clip.link.is_some() && member.link == clip.link)
    })
}

fn check_linked_spans(doc: &Document, members: &[(&Track, &Clip)]) -> Result<(), String> {
    let mut spans = HashMap::<LinkId, (TimeCode, TimeCode)>::new();
    for &(_, member) in members {
        let Some(link) = member.link else {
            continue;
        };
        let duration = doc.clip_duration(member).map_err(|e| e.to_string())?;
        let span = (member.timeline_start, duration);
        if spans.insert(link, span).is_some_and(|other| other != span) {
            return Err("Linked clips have different spans".into());
        }
    }
    Ok(())
}

pub(super) fn batch_error(error: BatchError) -> String {
    match error {
        BatchError::OperationFailed {
            error: OpError::ClipOverlap { .. },
            ..
        } => "Clips would overlap".into(),
        BatchError::OperationFailed { error, .. } => error.to_string(),
        BatchError::Empty => "Missing cut".into(),
    }
}

fn frame_members<'a>(
    doc: &'a Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
) -> Result<Vec<(&'a Track, &'a Clip)>, String> {
    let members = expand_selection(doc, primary, selected)?;
    if members
        .iter()
        .any(|(_, clip)| !clip.content.is_media() || clip.time_remap.is_some())
    {
        return Err("This edit needs media without speed curves".into());
    }
    Ok(members)
}

pub(super) fn slip_selection(
    doc: &Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
    delta: TimeCode,
) -> Result<Vec<Operation>, String> {
    let fps = |clip: &Clip| doc.asset(clip.asset).map(|asset| asset.fps);
    let shift = |at: TimeCode| at.checked_add(delta).ok_or("Invalid position");
    let duration = |clip: &Clip| doc.clip_duration(clip).map_err(|e| e.to_string());
    let members = frame_members(doc, primary, selected)?;
    let mut rates = HashMap::new();
    let mut operations = Vec::new();
    for (_, member) in members {
        if let Some(link) = member.link {
            let rate = (fps(member), member.speed_percent);
            if rates.insert(link, rate).is_some_and(|other| other != rate) {
                return Err("Linked clips have different playback rates".into());
            }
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

pub(super) fn roll_selection(
    doc: &Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
    delta: TimeCode,
) -> Result<Vec<Operation>, String> {
    let members = expand_selection(doc, primary, selected)?;
    if !is_single_unit(doc, primary, &members) {
        return Err("Roll requires a single clip".into());
    }
    let pair = doc
        .tracks
        .iter()
        .flat_map(|track| track.clips.windows(2))
        .find(|pair| pair[0].id == primary)
        .ok_or("No next clip")?;
    let outgoing = frame_members(doc, pair[0].id, &BTreeSet::from([pair[0].id]))?;
    let incoming = frame_members(doc, pair[1].id, &BTreeSet::from([pair[1].id]))?;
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

pub(super) fn delete_selection(
    doc: &Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
    ripple: bool,
) -> Result<Vec<Operation>, String> {
    let members = expand_selection(doc, primary, selected)?;
    if !ripple {
        return Ok(members
            .into_iter()
            .map(|(_, member)| Operation::DeleteClip { clip: member.id })
            .collect());
    }
    check_linked_spans(doc, &members)?;
    let mut slots = BTreeMap::<(TimeCode, TimeCode), Vec<(TrackId, bool, ClipId)>>::new();
    for (track, member) in members {
        let duration = doc.clip_duration(member).map_err(|e| e.to_string())?;
        let end = member
            .timeline_start
            .checked_add(duration)
            .ok_or("Invalid position")?;
        slots
            .entry((member.timeline_start, end))
            .or_default()
            .push((track.id, track.sync_lock, member.id));
    }
    let slots: Vec<_> = slots.into_iter().collect();
    if slots.windows(2).any(|pair| pair[0].0.1 > pair[1].0.0) {
        return Err("Selected clips overlap in time".into());
    }
    let primary_link = doc.clip(primary).and_then(|clip| clip.link);
    let mut working = doc.clone();
    let mut operations = Vec::new();
    for ((_, end), clips) in slots.into_iter().rev() {
        let single_linked_slot = clips.iter().all(|(_, _, id)| {
            doc.clip(*id).is_some_and(|clip| {
                clip.id == primary || (primary_link.is_some() && clip.link == primary_link)
            })
        });
        let &(driver_track, _, driver_id) = if single_linked_slot {
            clips
                .iter()
                .find(|(_, _, id)| *id == primary)
                .unwrap_or(&clips[0])
        } else {
            clips
                .iter()
                .find(|(_, locked, _)| !*locked)
                .or_else(|| clips.iter().find(|(_, _, id)| *id == primary))
                .unwrap_or(&clips[0])
        };
        let mut unlocked = HashSet::new();
        for &(track_id, locked, _) in &clips {
            if !locked {
                unlocked.insert(track_id);
            }
        }
        if !single_linked_slot
            && unlocked.len() > 1
            && working.tracks.iter().any(|track| {
                unlocked.contains(&track.id)
                    && track.id != driver_track
                    && track.clips.iter().any(|clip| clip.timeline_start >= end)
            })
        {
            return Err("Cannot ripple delete across multiple unlocked tracks".into());
        }
        for (_, _, id) in clips {
            if id != driver_id {
                let op = Operation::DeleteClip { clip: id };
                op.apply_to_unpublished(&mut working).map_err(batch_error)?;
                operations.push(op);
            }
        }
        let op = ripple_delete(&working, driver_id)?;
        op.apply_to_unpublished(&mut working).map_err(batch_error)?;
        operations.push(op);
    }
    Ok(operations)
}

pub(super) fn plan_selection(
    doc: &Document,
    primary: ClipId,
    selected: &BTreeSet<ClipId>,
    at: TimeCode,
    edit: Edit,
) -> Result<Plan, String> {
    let members = expand_selection(doc, primary, selected)?;
    let primary_clip = doc.clip(primary).ok_or("Missing clip")?;
    let duration = |member| doc.clip_duration(member).map_err(|error| error.to_string());
    match edit {
        Edit::Move => {
            let delta = at
                .checked_sub(primary_clip.timeline_start)
                .ok_or("Invalid position")?;
            if delta == TimeCode::ZERO {
                return Err("Invalid position".into());
            }
            let mut moves = Vec::with_capacity(members.len());
            for (track, member) in members {
                let length = duration(member)?;
                let end = member
                    .timeline_start
                    .checked_add(length)
                    .ok_or("Invalid move")?;
                let to = member
                    .timeline_start
                    .checked_add(delta)
                    .ok_or("Invalid move")?;
                if to < TimeCode::ZERO || to.checked_add(length).is_none() {
                    return Err("Invalid move".into());
                }
                moves.push((track.id, member.id, member.timeline_start, end, to));
            }
            if delta > TimeCode::ZERO {
                moves.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.2.cmp(&a.2)));
            } else {
                moves.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.3.cmp(&b.3)));
            }
            let operations = moves
                .into_iter()
                .map(|(to_track, clip, _, _, to)| Operation::MoveClip { clip, to_track, to })
                .collect();
            Ok(Plan {
                operations,
                selected: None,
            })
        }
        Edit::Split => {
            let mut straddling_links = HashSet::new();
            let mut straddling_any = false;
            for &(_, member) in &members {
                let end = member
                    .timeline_start
                    .checked_add(duration(member)?)
                    .ok_or("Invalid position")?;
                if member.timeline_start < at && at < end {
                    straddling_any = true;
                    if let Some(link) = member.link {
                        straddling_links.insert(link);
                    }
                }
            }
            if !straddling_any {
                return Err("Invalid position".into());
            }
            let touched_linked: Vec<_> = members
                .iter()
                .copied()
                .filter(|(_, member)| {
                    member
                        .link
                        .is_some_and(|link| straddling_links.contains(&link))
                })
                .collect();
            check_linked_spans(doc, &touched_linked)?;
            let mut working = doc.clone();
            let mut operations = Vec::new();
            let mut after_by_link = BTreeMap::<LinkId, Vec<ClipId>>::new();
            let mut rights = BTreeSet::new();
            let mut primary_right = None;
            let mut first_right = None;
            for (_, member) in members {
                let end = member
                    .timeline_start
                    .checked_add(duration(member)?)
                    .ok_or("Invalid position")?;
                if !(member.timeline_start < at && at < end) {
                    continue;
                }
                let right = working.next_clip_id().map_err(|error| error.to_string())?;
                let split = Operation::SplitClip {
                    clip: member.id,
                    at,
                };
                split
                    .apply_to_unpublished(&mut working)
                    .map_err(batch_error)?;
                operations.push(split);
                rights.insert(right);
                if first_right.is_none() {
                    first_right = Some(right);
                }
                if member.id == primary {
                    primary_right = Some(right);
                }
                if let Some(link) = member.link {
                    after_by_link.entry(link).or_default().push(right);
                }
            }
            for group in after_by_link.into_values() {
                let op = if group.len() == 1 {
                    Operation::UnlinkClips { clips: group }
                } else {
                    Operation::LinkClips { clips: group }
                };
                op.apply_to_unpublished(&mut working).map_err(batch_error)?;
                operations.push(op);
            }
            let next_primary = primary_right.or(first_right).ok_or("Missing cut")?;
            Ok(Plan {
                operations,
                selected: Some(SelectedGroup {
                    primary: next_primary,
                    clips: rights,
                }),
            })
        }
        Edit::TrimIn | Edit::TrimOut => {
            if !is_single_unit(doc, primary, &members) {
                return Err("Trim requires a single clip".into());
            }
            let length = duration(primary_clip)?;
            let delta = at
                .checked_sub(primary_clip.timeline_start)
                .ok_or("Invalid position")?;
            if delta == TimeCode::ZERO || !(TimeCode::ZERO..length).contains(&delta) {
                return Err("Invalid position".into());
            }
            check_linked_spans(doc, &members)?;
            let mut working = doc.clone();
            let mut operations = Vec::new();
            for (_, member) in members {
                if member.time_remap.is_some() {
                    return Err("Cannot trim a speed curve".into());
                }
                if matches!(edit, Edit::TrimIn) && member.transition_in.is_some() {
                    Operation::RemoveTransition { clip: member.id }
                        .apply_to_unpublished(&mut working)
                        .map_err(|e| e.to_string())?;
                }
                let right = working.next_clip_id().map_err(|error| error.to_string())?;
                Operation::SplitClip {
                    clip: member.id,
                    at,
                }
                .apply_to_unpublished(&mut working)
                .map_err(batch_error)?;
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
            Ok(Plan {
                operations,
                selected: None,
            })
        }
    }
}

#[cfg(test)]
pub(super) fn delete(doc: &Document, clip: ClipId, ripple: bool) -> Result<Vec<Operation>, String> {
    delete_selection(doc, clip, &BTreeSet::from([clip]), ripple)
}

#[cfg(test)]
pub(super) fn plan(
    doc: &Document,
    clip: ClipId,
    at: TimeCode,
    edit: Edit,
) -> Result<(Vec<Operation>, ClipId), String> {
    let planned = plan_selection(doc, clip, &BTreeSet::from([clip]), at, edit)?;
    Ok((
        planned.operations,
        planned.selected.map_or(clip, |group| group.primary),
    ))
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

    #[test]
    fn expand_selection_deduplicates_linked_partners_and_rejects_ambiguous_links() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            let mut next = track.clips[0].clone();
            next.id = ClipId(next.id.0 + 2);
            next.link = Some(LinkId(2));
            next.timeline_start = TimeCode(70);
            track.clips.push(next);
        }
        doc.duration = TimeCode(130);
        doc.validate().unwrap();
        let both = BTreeSet::from([ClipId(1), ClipId(2), ClipId(3)]);
        let expanded: Vec<_> = expand_selection(&doc, ClipId(1), &both)
            .unwrap()
            .into_iter()
            .map(|(_, clip)| clip.id)
            .collect();
        assert_eq!(expanded, [ClipId(1), ClipId(3), ClipId(2), ClipId(4)]);
        doc.tracks[0].clips[1].link = Some(LinkId(1));
        assert_eq!(
            expand_selection(&doc, ClipId(1), &BTreeSet::from([ClipId(1)])).unwrap_err(),
            "Multiple linked clips on one track"
        );
    }

    #[test]
    fn multi_clip_move_orders_adjoining_clips_in_both_directions() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            let mut next = track.clips[0].clone();
            next.id = ClipId(next.id.0 + 2);
            next.link = Some(LinkId(2));
            next.timeline_start = TimeCode(70);
            track.clips.push(next);
        }
        doc.duration = TimeCode(130);
        doc.validate().unwrap();
        let group = BTreeSet::from([ClipId(1), ClipId(2), ClipId(3), ClipId(4)]);
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        let right = plan_selection(
            history.document(),
            ClipId(3),
            &group,
            TimeCode(85),
            Edit::Move,
        )
        .unwrap();
        assert!(right.selected.is_none());
        assert_eq!(right.operations.len(), 4);
        history.execute(Command::DoBatch(right.operations)).unwrap();
        for (id, start) in [
            (ClipId(1), 25),
            (ClipId(2), 25),
            (ClipId(3), 85),
            (ClipId(4), 85),
        ] {
            assert_eq!(
                history.document().clip(id).unwrap().timeline_start,
                TimeCode(start)
            );
        }
        let left = plan_selection(
            history.document(),
            ClipId(3),
            &group,
            TimeCode(60),
            Edit::Move,
        )
        .unwrap();
        history.execute(Command::DoBatch(left.operations)).unwrap();
        for (id, start) in [
            (ClipId(1), 0),
            (ClipId(2), 0),
            (ClipId(3), 60),
            (ClipId(4), 60),
        ] {
            assert_eq!(
                history.document().clip(id).unwrap().timeline_start,
                TimeCode(start)
            );
        }
        assert!(
            plan_selection(
                history.document(),
                ClipId(3),
                &group,
                TimeCode(59),
                Edit::Move
            )
            .is_err()
        );
        history.execute(Command::Undo).unwrap();
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &doc);
    }

    #[test]
    fn multi_clip_split_assigns_distinct_links_per_group_and_keeps_unlinked_clips_separate() {
        let mut doc = linked();
        let mut v2 = doc.tracks[0].clone();
        v2.id = TrackId(3);
        v2.clips[0].id = ClipId(3);
        v2.clips[0].link = Some(LinkId(2));
        v2.clips[0].timeline_start = TimeCode(20);
        let mut a2 = doc.tracks[1].clone();
        a2.id = TrackId(4);
        a2.clips[0].id = ClipId(4);
        a2.clips[0].link = Some(LinkId(2));
        a2.clips[0].timeline_start = TimeCode(20);
        let mut bed = doc.tracks[1].clone();
        bed.id = TrackId(5);
        bed.clips[0].id = ClipId(5);
        bed.clips[0].link = None;
        bed.clips[0].timeline_start = TimeCode(0);
        doc.tracks.extend([v2, a2, bed]);
        doc.duration = TimeCode(80);
        doc.validate().unwrap();
        let group = BTreeSet::from([ClipId(1), ClipId(2), ClipId(3), ClipId(4), ClipId(5)]);
        let planned = plan_selection(&doc, ClipId(3), &group, TimeCode(40), Edit::Split).unwrap();
        let SelectedGroup {
            primary,
            clips: rights,
        } = planned.selected.unwrap();
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        history
            .execute(Command::DoBatch(planned.operations))
            .unwrap();
        let after = history.document();
        assert_eq!(rights.len(), 5);
        assert_eq!(primary, after.tracks[2].clips[1].id);
        let link1 = after.tracks[0].clips[1].link.unwrap();
        let link2 = after.tracks[2].clips[1].link.unwrap();
        assert_eq!(after.tracks[1].clips[1].link, Some(link1));
        assert_eq!(after.tracks[3].clips[1].link, Some(link2));
        assert_ne!(link1, link2);
        assert_ne!(link1, LinkId(1));
        assert_ne!(link2, LinkId(2));
        assert_eq!(after.tracks[4].clips[1].link, None);
        for track in &after.tracks {
            assert_eq!(track.clips.len(), 2);
            assert!(rights.contains(&track.clips[1].id));
        }
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &doc);
    }
}
