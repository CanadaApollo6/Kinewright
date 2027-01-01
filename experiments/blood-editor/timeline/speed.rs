use std::collections::HashMap;

use kinewright_core::{
    Clip, ClipId, Document, FrameSampling, LinkId, MediaKind, PointSide, SPEED_POINT_MAX,
    SpeedLine, SpeedPoint, TIME_REMAP_FRAMES_MAX, TimeCode,
};

use super::{NextSelection, Timeline};
use crate::cut;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpeedEdit {
    Constant(u32),
    Add(TimeCode),
    Remove(usize),
    Move(usize, i64, i64),
    Freeze(TimeCode, i64),
    Reverse,
    Sampling(FrameSampling),
}

fn read_line(doc: &Document, clip: &Clip) -> Result<SpeedLine, String> {
    SpeedLine::of(doc, clip).map_err(|e| e.to_string())
}

fn level_line(doc: &Document, clip: &Clip, percent: u32) -> Result<SpeedLine, String> {
    if !(10..=1_000).contains(&percent) {
        return Err("Speed must be from 10% to 1000%".into());
    }
    let mut level = clip.clone();
    level.speed_percent = percent;
    if let Some(mut remap) = level.time_remap.take()
        && remap.sampling == FrameSampling::Blend
    {
        remap.sampling = FrameSampling::Nearest;
        level.source_range = remap.source_range(Some(clip.source_range.end))?;
    }
    read_line(doc, &level)
}

fn local_frame(clip: &Clip, line: &SpeedLine, at: TimeCode) -> Result<TimeCode, String> {
    at.checked_sub(clip.timeline_start)
        .filter(|at| (TimeCode::ZERO..line.duration()).contains(at))
        .ok_or_else(|| "Position is outside the clip".into())
}

fn speed_point(line: &SpeedLine, index: usize) -> Result<SpeedPoint, String> {
    line.points()
        .find(|point| point.index == index)
        .ok_or_else(|| "Missing speed point".into())
}

fn move_point(line: &mut SpeedLine, index: usize, frames: i64, speed: i64) -> Result<(), String> {
    let SpeedPoint { before, after, .. } = speed_point(line, index)?;
    if !(-SPEED_POINT_MAX..=SPEED_POINT_MAX).contains(&speed) {
        let most = SPEED_POINT_MAX / 100;
        return Err(format!("Speed must be from -{most}% to {most}%"));
    }
    let moved = if before == after {
        line.move_point(index, PointSide::Both, frames, speed)
    } else {
        let (side, kept) = if frames > 0 {
            (PointSide::Before, before)
        } else {
            (PointSide::After, speed)
        };
        line.move_point(index, PointSide::After, 0, speed)
            && line.move_point(index, side, frames, kept)
    };
    moved
        .then_some(())
        .ok_or_else(|| "Cannot move this point".into())
}

fn check_blend(doc: &Document, clip: &Clip, sampling: FrameSampling) -> Result<(), String> {
    super::video_clip(doc, clip.id)
        .filter(|clip| clip.content.is_media())
        .and_then(|clip| doc.asset(clip.asset))
        .filter(|asset| asset.kind != MediaKind::Image)
        .ok_or("Select a video clip")?;
    if sampling == FrameSampling::Blend && clip.plays_in_real_time() {
        return Err("Change the speed before blending frames".into());
    }
    Ok(())
}

fn edited_line(doc: &Document, clip: &Clip, edit: SpeedEdit) -> Result<SpeedLine, String> {
    let mut line = read_line(doc, clip)?;
    match edit {
        SpeedEdit::Constant(percent) => return level_line(doc, clip, percent),
        SpeedEdit::Add(at) => {
            let at = local_frame(clip, &line, at)?;
            line.add_point(at).ok_or("Cannot add a point here")?;
        }
        SpeedEdit::Remove(index) => {
            speed_point(&line, index)?;
            if !line.remove_point(index) {
                return Err("Cannot remove this point".into());
            }
        }
        SpeedEdit::Move(index, frames, speed) => move_point(&mut line, index, frames, speed)?,
        SpeedEdit::Freeze(at, frames) => {
            let at = local_frame(clip, &line, at)?;
            if !(1..=TIME_REMAP_FRAMES_MAX - line.duration().0).contains(&frames) {
                return Err("Invalid hold duration".into());
            }
            if !line.freeze(at, frames) {
                return Err("Cannot hold this frame".into());
            }
        }
        SpeedEdit::Reverse => line.reverse()?,
        SpeedEdit::Sampling(sampling) => {
            check_blend(doc, clip, sampling)?;
            line.set_sampling(sampling);
        }
    }
    Ok(line)
}

fn clips(doc: &Document) -> impl Iterator<Item = &Clip> {
    doc.tracks.iter().flat_map(|track| &track.clips)
}

fn check_timing(before: &Document, after: &Document, edited: Option<LinkId>) -> Result<(), String> {
    let updated: HashMap<_, _> = clips(after).map(|clip| (clip.id, clip)).collect();
    let mut edges = HashMap::new();
    let mut shifts = HashMap::new();
    let mut groups = HashMap::new();
    for group in &before.catalog.sync_groups {
        for member in &group.members {
            groups
                .entry(member.asset)
                .or_insert_with(Vec::new)
                .push(group.id);
        }
    }
    let mut synced = Vec::new();
    for old in clips(before) {
        let new = updated.get(&old.id).ok_or("Missing clip")?;
        let shift = new.timeline_start.0 - old.timeline_start.0;
        if let Some(link) = old.link {
            if Some(link) == edited {
                let start = (old.timeline_start.0, new.timeline_start.0);
                let end = (
                    start.0 + before.clip_duration(old).map_err(|e| e.to_string())?.0,
                    start.1 + after.clip_duration(new).map_err(|e| e.to_string())?.0,
                );
                for (from, to) in [start, end] {
                    if edges.insert(from, to).is_some_and(|other| other != to) {
                        return Err("Speed change would split a linked cut".into());
                    }
                }
            } else if shifts
                .insert(link, shift)
                .is_some_and(|other| other != shift)
            {
                return Err("Speed change would move linked clips apart".into());
            }
        }
        if old.content.is_media()
            && let Some(ids) = groups.get(&old.asset)
        {
            let start = old.timeline_start.0;
            let end = start + before.clip_duration(old).map_err(|e| e.to_string())?.0;
            for id in ids {
                synced.push((id.0, start, end, shift));
            }
        }
    }
    synced.sort_unstable();
    let mut active = None;
    for (id, start, end, shift) in synced {
        if let Some((group, until, delta)) = active
            && id == group
            && start < until
        {
            if shift != delta {
                return Err("Speed change would move synced clips apart".into());
            }
            active = Some((id, end.max(until), shift));
        } else {
            active = Some((id, end, shift));
        }
    }
    Ok(())
}

impl Timeline {
    fn speed_target(&self) -> Result<(&Document, &Clip, Vec<ClipId>), String> {
        let doc = self.editable()?;
        let id = self.selected.ok_or("Select a clip")?;
        let members = cut::expand_selection(doc, id, &self.selection)?;
        if !cut::is_single_unit(doc, id, &members) {
            return Err("Speed requires a single clip".into());
        }
        let clip = doc.clip(id).ok_or("Missing clip")?;
        Ok((doc, clip, members.iter().map(|(_, clip)| clip.id).collect()))
    }

    pub fn speed_line(&self) -> Result<SpeedLine, String> {
        let (doc, clip, _) = self.speed_target()?;
        read_line(doc, clip)
    }

    pub fn change_speed(&mut self, edit: SpeedEdit) -> Result<(), String> {
        let (doc, clip, members) = self.speed_target()?;
        let operations = edited_line(doc, clip, edit)?
            .operations(doc, clip.id, &members)
            .map_err(|e| e.to_string())?;
        let preview = self.preview_ops(operations.clone())?;
        if preview.as_ref() == doc {
            return Ok(());
        }
        check_timing(doc, &preview, clip.link)?;
        self.apply(operations, NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::tests::linked;
    use kinewright_core::{
        ClipContent, Command, Marker, MarkerId, SolidColor, Track, TrackId, TrackKind, Transition,
    };
    use kinewright_project::bundle::BundleWriteAdmission;

    const VIDEO: ClipId = ClipId(1);
    const AUDIO: ClipId = ClipId(2);

    fn open(doc: &Document) -> Timeline {
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::new_document(), doc.clone().into());
        timeline.select(1);
        timeline
    }

    fn followed(starts: [i64; 2]) -> Document {
        let mut doc = linked();
        for (track, start) in doc.tracks.iter_mut().zip(starts) {
            let mut next = track.clips[0].clone();
            next.id = ClipId(next.id.0 + 2);
            next.link = Some(LinkId(2));
            next.timeline_start = TimeCode(start);
            track.clips.push(next);
        }
        doc.duration = TimeCode(starts[0].max(starts[1]) + 60);
        doc.markers.push(Marker {
            id: MarkerId(1),
            position: TimeCode(90),
            label: "Cue".into(),
            color_token: 0,
        });
        doc
    }

    fn spans(timeline: &Timeline) -> Vec<(u64, u64)> {
        let segments = timeline.segments.iter();
        segments.map(|s| (s.start, s.duration)).collect()
    }

    fn points(timeline: &Timeline) -> Vec<(i64, i64, i64)> {
        let line = timeline.speed_line().unwrap();
        line.points().map(|p| (p.at.0, p.before, p.after)).collect()
    }

    fn index(timeline: &Timeline, nth: usize) -> usize {
        let line = timeline.speed_line().unwrap();
        line.points().nth(nth).unwrap().index
    }

    fn in_step(doc: &Document) {
        let [video, audio] = [VIDEO, AUDIO].map(|id| doc.clip(id).unwrap());
        let [shown, heard] = [video, audio].map(|clip| SpeedLine::of(doc, clip).unwrap());
        let start = video.timeline_start.max(audio.timeline_start).0;
        let end = [(video, &shown), (audio, &heard)]
            .map(|(clip, line)| clip.timeline_start.0 + line.duration().0)
            .into_iter()
            .min()
            .unwrap();
        assert!(start < end);
        for at in start..end {
            let frame = |clip: &Clip, line: &SpeedLine| {
                line.frame_at(TimeCode(at - clip.timeline_start.0)).0
            };
            assert!(
                frame(video, &shown).abs_diff(frame(audio, &heard)) <= 1,
                "{at}"
            );
        }
    }

    fn undo_and_redo(timeline: &mut Timeline, before: &Document) {
        let after = timeline.document().clone();
        after.validate().unwrap();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), before);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(*timeline.document(), after);
        assert_eq!(timeline.selected(), 1);
    }

    fn refuses(timeline: &mut Timeline, edit: SpeedEdit, reason: &str) {
        let (before, selected) = (timeline.document().clone(), timeline.selected());
        let (undo, redo) = (timeline.can_undo(), timeline.can_redo());
        let error = timeline.change_speed(edit).unwrap_err();
        assert!(error.contains(reason), "{edit:?}: {error}");
        assert_eq!(*timeline.document(), before);
        assert_eq!(timeline.selected(), selected);
        assert_eq!((timeline.can_undo(), timeline.can_redo()), (undo, redo));
    }

    #[test]
    fn constant_speed_retimes_the_linked_pair_and_makes_room_in_one_step() {
        let doc = followed([70, 70]);
        let mut timeline = open(&doc);
        timeline.change_speed(SpeedEdit::Constant(50)).unwrap();
        assert_eq!(
            spans(&timeline),
            [(10, 120), (130, 60), (10, 120), (130, 60)]
        );
        assert_eq!(timeline.markers, [TimeCode(150)]);
        for id in [VIDEO, AUDIO] {
            let clip = timeline.document().clip(id).unwrap();
            assert_eq!((clip.speed_percent, &clip.time_remap), (50, &None));
        }
        assert!(timeline.is_selected(1) && timeline.is_selected(3));
        undo_and_redo(&mut timeline, &doc);

        timeline.execute(Command::Undo).unwrap();
        timeline.change_speed(SpeedEdit::Constant(100)).unwrap();
        assert!(!timeline.can_undo() && timeline.can_redo());
        for percent in [0, 9, 1_001, u32::MAX] {
            refuses(&mut timeline, SpeedEdit::Constant(percent), "10% to 1000%");
        }
        timeline.change_speed(SpeedEdit::Constant(200)).unwrap();
        assert_eq!(spans(&timeline), [(10, 30), (70, 60), (10, 30), (70, 60)]);
    }

    #[test]
    fn resetting_a_fast_curve_keeps_the_source_tail_between_samples() {
        let mut doc = linked();
        doc.fps = doc.media_pool[0].fps;
        doc.duration = TimeCode(40);
        let mut timeline = open(&doc);
        timeline.change_speed(SpeedEdit::Constant(400)).unwrap();
        timeline.change_speed(SpeedEdit::Add(TimeCode(14))).unwrap();
        let fast = timeline.document();
        let video = fast.clip(VIDEO).unwrap();
        assert!(video.time_remap.is_some());
        assert_eq!(video.source_range, TimeCode(100)..TimeCode(130));
        let reset = level_line(fast, video, 100).unwrap();
        assert_eq!(reset.duration(), TimeCode(30));
        assert_eq!(reset.frame_at(TimeCode(29)), TimeCode(129));
    }

    #[test]
    fn points_ramp_both_clips_and_removing_them_restores_plain_playback() {
        let doc = linked();
        let mut timeline = open(&doc);
        timeline.change_speed(SpeedEdit::Add(TimeCode(30))).unwrap();
        assert_eq!(points(&timeline), [(20, 10_000, 10_000)]);
        assert_eq!(spans(&timeline), [(10, 60), (10, 60)]);
        let added = timeline.document().clone();
        let first = index(&timeline, 0);

        timeline
            .change_speed(SpeedEdit::Move(first, 5, 5_000))
            .unwrap();
        assert_eq!(points(&timeline), [(25, 5_000, 5_000)]);
        in_step(timeline.document());
        assert_eq!(timeline.segments[0].duration, timeline.segments[1].duration);
        undo_and_redo(&mut timeline, &added);

        timeline.execute(Command::Undo).unwrap();
        timeline.change_speed(SpeedEdit::Add(TimeCode(30))).unwrap();
        timeline
            .change_speed(SpeedEdit::Move(first, 0, 10_000))
            .unwrap();
        assert!(timeline.can_redo());
        timeline.change_speed(SpeedEdit::Remove(first)).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
    }

    #[test]
    fn a_hold_keeps_its_edges_when_they_move_and_constant_speed_clears_it() {
        let doc = linked();
        let mut timeline = open(&doc);
        timeline
            .change_speed(SpeedEdit::Freeze(TimeCode(30), 12))
            .unwrap();
        assert_eq!(points(&timeline), [(20, 10_000, 0), (32, 0, 10_000)]);
        assert_eq!(spans(&timeline), [(10, 72), (10, 72)]);
        in_step(timeline.document());
        undo_and_redo(&mut timeline, &doc);

        let end = index(&timeline, 1);
        timeline
            .change_speed(SpeedEdit::Move(end, 6, 10_000))
            .unwrap();
        assert_eq!(points(&timeline), [(20, 10_000, 0), (38, 0, 10_000)]);
        assert_eq!(spans(&timeline), [(10, 78), (10, 78)]);
        timeline
            .change_speed(SpeedEdit::Move(end, -8, 5_000))
            .unwrap();
        assert_eq!(points(&timeline), [(20, 10_000, 0), (30, 0, 5_000)]);
        assert_eq!(spans(&timeline), [(10, 110), (10, 110)]);
        in_step(timeline.document());

        timeline.change_speed(SpeedEdit::Constant(100)).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
    }

    #[test]
    fn reverse_turns_both_clips_round_and_back() {
        let doc = linked();
        let mut timeline = open(&doc);
        timeline.change_speed(SpeedEdit::Reverse).unwrap();
        let line = timeline.speed_line().unwrap();
        assert_eq!(line.speed_range(), (-10_000, -10_000));
        assert_eq!(line.frame_at(TimeCode(0)), TimeCode(129));
        assert_eq!(line.frame_at(TimeCode(59)), TimeCode(100));
        in_step(timeline.document());
        timeline.change_speed(SpeedEdit::Reverse).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
    }

    #[test]
    fn blending_changes_only_the_picture_and_needs_a_speed_change() {
        let mut timeline = open(&linked());
        let blend = SpeedEdit::Sampling(FrameSampling::Blend);
        refuses(&mut timeline, blend, "before blending");
        timeline.change_speed(SpeedEdit::Constant(50)).unwrap();
        let slow = timeline.document().clone();
        timeline.change_speed(blend).unwrap();
        let blended = timeline.document().clone();
        let sampling = timeline.speed_line().unwrap().sampling();
        assert_eq!(sampling, FrameSampling::Blend);
        assert_eq!(spans(&timeline), [(10, 120), (10, 120)]);
        assert_eq!(blended.tracks[1], slow.tracks[1]);
        timeline
            .change_speed(SpeedEdit::Sampling(FrameSampling::Nearest))
            .unwrap();
        assert_eq!(*timeline.document(), slow);
        timeline.execute(Command::Undo).unwrap();
        timeline.change_speed(blend).unwrap();
        assert!(timeline.can_redo());
        timeline.select(2);
        refuses(&mut timeline, blend, "video clip");
        timeline.select(1);
        timeline.change_speed(SpeedEdit::Constant(100)).unwrap();
        assert_eq!(timeline.document().as_ref(), &linked());
    }

    #[test]
    fn sound_that_starts_early_stays_in_step() {
        let mut doc = linked();
        let audio = &mut doc.tracks[1].clips[0];
        audio.timeline_start = TimeCode(2);
        audio.source_range.start = TimeCode(96);
        let mut timeline = open(&doc);
        for edit in [
            SpeedEdit::Constant(50),
            SpeedEdit::Freeze(TimeCode(40), 9),
            SpeedEdit::Constant(200),
        ] {
            timeline.change_speed(edit).unwrap();
            assert_eq!(timeline.segments[0].start, 10);
            assert_eq!(timeline.segments[1].start, 2);
            in_step(timeline.document());
        }
        timeline.change_speed(SpeedEdit::Constant(100)).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
    }

    #[test]
    fn invalid_points_and_positions_change_nothing_and_keep_redo() {
        let mut timeline = open(&linked());
        timeline.change_speed(SpeedEdit::Add(TimeCode(30))).unwrap();
        let point = index(&timeline, 0);
        timeline.change_speed(SpeedEdit::Reverse).unwrap();
        timeline.execute(Command::Undo).unwrap();
        for at in [i64::MIN, 0, 9, 70, i64::MAX] {
            let at = TimeCode(at);
            refuses(&mut timeline, SpeedEdit::Add(at), "outside");
            refuses(&mut timeline, SpeedEdit::Freeze(at, 5), "outside");
        }
        for frames in [i64::MIN, 0, TIME_REMAP_FRAMES_MAX, i64::MAX] {
            let hold = SpeedEdit::Freeze(TimeCode(30), frames);
            refuses(&mut timeline, hold, "hold duration");
        }
        for missing in [0, point + 1, usize::MAX] {
            refuses(&mut timeline, SpeedEdit::Remove(missing), "Missing");
            refuses(&mut timeline, SpeedEdit::Move(missing, 1, 5_000), "Missing");
        }
        for speed in [i64::MIN, -100_001, 100_001, i64::MAX] {
            let fast = SpeedEdit::Move(point, 0, speed);
            refuses(&mut timeline, fast, "-1000% to 1000%");
        }
        let forward = SpeedEdit::Move(point, i64::MAX, 10_000);
        timeline.change_speed(forward).unwrap();
        assert!(points(&timeline)[0].0 < timeline.segments[0].duration as i64);
        let back = SpeedEdit::Move(index(&timeline, 0), i64::MIN, 10_000);
        timeline.change_speed(back).unwrap();
        assert_eq!(points(&timeline), [(1, 10_000, 10_000)]);
    }

    #[test]
    fn locked_tracks_refuse_partner_and_ripple_changes() {
        for lane in [0, 1] {
            let mut timeline = open(&followed([70, 70]));
            timeline.change_speed(SpeedEdit::Constant(50)).unwrap();
            timeline.execute(Command::Undo).unwrap();
            timeline.toggle_lock(lane).unwrap();
            refuses(&mut timeline, SpeedEdit::Constant(50), "locked");
            refuses(&mut timeline, SpeedEdit::Reverse, "locked");
            timeline.change_speed(SpeedEdit::Constant(100)).unwrap();
            timeline.toggle_lock(lane).unwrap();
            timeline.execute(Command::Redo).unwrap();
        }

        let mut doc = followed([70, 70]);
        let mut titles = doc.tracks[0].clone();
        titles.id = TrackId(3);
        titles.clips.remove(0);
        titles.clips[0].id = ClipId(5);
        titles.clips[0].link = None;
        doc.tracks.push(titles);
        let mut timeline = open(&doc);
        timeline.toggle_lock(2).unwrap();
        refuses(&mut timeline, SpeedEdit::Constant(50), "locked");
        timeline.change_speed(SpeedEdit::Constant(200)).unwrap();
        assert_eq!(timeline.document().tracks[2], doc.tracks[2]);
    }

    #[test]
    fn room_never_moves_a_later_linked_pair_apart() {
        let mut doc = followed([80, 71]);
        let mut timeline = open(&doc);
        timeline.change_speed(SpeedEdit::Constant(50)).unwrap();
        let start = |id| timeline.document().clip(ClipId(id)).unwrap().timeline_start;
        assert_eq!(start(3).0 - start(4).0, 9);

        doc.tracks[1].clips.remove(0);
        doc.tracks[1].clips[0].timeline_start = TimeCode(64);
        doc.tracks[0].clips[0].link = None;
        let mut timeline = open(&doc);
        refuses(&mut timeline, SpeedEdit::Constant(50), "linked clips apart");
        timeline.change_speed(SpeedEdit::Constant(200)).unwrap();
    }

    #[test]
    fn ambiguous_selections_and_clips_without_a_source_are_refused() {
        let mut doc = followed([70, 70]);
        let mut solid = Clip::showing(
            ClipId(5),
            ClipContent::Solid(SolidColor::default()),
            TimeCode(0)..TimeCode(40),
            TimeCode(10),
        );
        solid.link = None;
        doc.tracks.push(Track {
            id: TrackId(3),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![solid],
        });
        let mut timeline = open(&doc);
        timeline.toggle_selection(2);
        assert!(timeline.speed_line().is_err());
        refuses(&mut timeline, SpeedEdit::Reverse, "single clip");
        assert!((1..=4).all(|index| timeline.is_selected(index)));
        timeline.select(5);
        assert!(timeline.speed_line().is_err());
        refuses(&mut timeline, SpeedEdit::Reverse, "no playback speed");
        timeline.select(0);
        assert!(timeline.speed_line().is_err());
        refuses(&mut timeline, SpeedEdit::Reverse, "Select a clip");
    }

    #[test]
    fn a_speed_too_fast_for_the_transition_is_refused() {
        let mut doc = linked();
        doc.tracks[0].clips[0].transition_in = Some(Transition {
            name: "crossfade".into(),
            duration: TimeCode(40),
        });
        let mut timeline = open(&doc);
        refuses(&mut timeline, SpeedEdit::Constant(200), "transition");
        timeline.change_speed(SpeedEdit::Constant(150)).unwrap();
        assert_eq!(spans(&timeline), [(10, 40), (10, 40)]);
        undo_and_redo(&mut timeline, &doc);
    }

    #[test]
    fn rounding_cannot_split_a_linked_out_point() {
        let mut doc = linked();
        doc.fps = kinewright_core::Rational::new(30, 1).unwrap();
        doc.media_pool[0].fps = kinewright_core::Rational::new(25, 1).unwrap();
        for track in &mut doc.tracks {
            track.clips[0].source_range = TimeCode(100)..TimeCode(106);
        }
        doc.duration = TimeCode(17);
        let mut t = open(&doc);
        t.change_speed(SpeedEdit::Constant(350)).unwrap();
        t.change_speed(SpeedEdit::Add(TimeCode(11))).unwrap();
        t.change_speed(SpeedEdit::Move(1, 2, -58300)).unwrap();
        t.change_speed(SpeedEdit::Remove(1)).unwrap();
        t.change_speed(SpeedEdit::Reverse).unwrap();
        t.change_speed(SpeedEdit::Constant(70)).unwrap();
        t.change_speed(SpeedEdit::Freeze(TimeCode(34), 8)).unwrap();
        t.change_speed(SpeedEdit::Move(1, 2, -49500)).unwrap();
        t.change_speed(SpeedEdit::Remove(1)).unwrap();
        refuses(&mut t, SpeedEdit::Move(1, -2, 43400), "linked");
    }
}
