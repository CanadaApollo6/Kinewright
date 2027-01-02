use kinewright_core::{
    OpError, Operation, TimeCode, TimeMappingError, map_frames, map_project_duration_to_source,
};

use super::context::{
    clip_end, clip_referenced, group_member, has_clip_edits, origin_matches, plays_own_sound,
    take_at, track_by_id,
};
use crate::timeline::{NextSelection, Timeline};

impl Timeline {
    pub fn refine_switch(&mut self, at: TimeCode, delta: i64) -> Result<TimeCode, String> {
        let doc = self.editable()?;
        let take = take_at(doc, at)?;
        let shot_id = take.here.shot.ok_or("No shot here")?;
        let track = track_by_id(doc, take.here.track).ok_or("Missing track")?;
        let right_index = track
            .clips
            .iter()
            .position(|clip| clip.id == shot_id)
            .ok_or("Missing clip")?;
        if right_index == 0 {
            return Err("No preceding switch".into());
        }
        let left = &track.clips[right_index - 1];
        let right = &track.clips[right_index];
        let left_end = clip_end(doc, left)?;
        let right_end = clip_end(doc, right)?;
        if left_end != right.timeline_start {
            return Err("No preceding switch".into());
        }
        if group_member(take.group, left.asset).is_none() {
            return Err("Preceding clip is not in this sync group".into());
        }
        if !left.content.is_media() || !right.content.is_media() {
            return Err("Switch involves non-media clip".into());
        }
        if !left.plays_in_real_time() || !right.plays_in_real_time() {
            return Err("Switch involves retimed clip".into());
        }
        if left.link.is_some() || right.link.is_some() {
            return Err("Switch involves linked clip".into());
        }
        if plays_own_sound(doc, track.id, left) || plays_own_sound(doc, track.id, right) {
            return Err("Shot plays its own sound".into());
        }
        if !left.enabled {
            return Err("Preceding shot is disabled".into());
        }
        if !origin_matches(doc, take.group, left, take.origin)
            || !origin_matches(doc, take.group, right, take.origin)
        {
            return Err("Adjacent shot is out of sync".into());
        }
        if right.transition_in.is_some() {
            return Err("Switch has a transition".into());
        }

        let left_asset = doc.asset(left.asset).ok_or("Missing source")?;
        let right_asset = doc.asset(right.asset).ok_or("Missing source")?;
        if delta == 0 {
            if has_clip_edits(right) {
                return Err("Current shot is modified".into());
            }
            if clip_referenced(doc, right.id) {
                return Err("Current shot is referenced by another edit".into());
            }
            let new_duration = right_end
                .checked_sub(left.timeline_start)
                .ok_or("Invalid position")?;
            let max_left = map_frames(left_asset.duration, left_asset.fps, doc.fps)
                .map_err(|e| e.to_string())?
                .0
                .checked_sub(
                    map_frames(left.source_range.start, left_asset.fps, doc.fps)
                        .map_err(|e| e.to_string())?
                        .0,
                )
                .ok_or("Invalid position")?;
            if new_duration.0 > max_left {
                return Err("Outside source handles".into());
            }
            let new_source_out =
                if left.asset == right.asset && left.source_range.end == right.source_range.start {
                    right.source_range.end
                } else {
                    match map_project_duration_to_source(
                        left.source_range.start,
                        new_duration,
                        left_asset.fps,
                        doc.fps,
                    ) {
                        Ok(end) if end <= left_asset.duration => end,
                        Ok(_) => return Err("Outside source handles".into()),
                        Err(TimeMappingError::InexactDuration { .. }) => {
                            return Err("Frame rate cannot cover this shot exactly".into());
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                };
            let boundary = right.timeline_start;
            self.apply(
                vec![
                    Operation::DeleteClip { clip: right.id },
                    Operation::TrimClip {
                        clip: left.id,
                        new_source: left.source_range.start..new_source_out,
                    },
                ],
                NextSelection::Single(left.id),
            )?;
            return Ok(boundary);
        }

        let to = right
            .timeline_start
            .checked_add(TimeCode(delta))
            .ok_or("Invalid position")?;
        if to <= left.timeline_start || to >= right_end {
            return Err("Switch cannot move past adjacent cut".into());
        }
        if let Some(transition) = &left.transition_in
            && to.0
                < left
                    .timeline_start
                    .0
                    .checked_add(transition.duration.0)
                    .ok_or("Invalid position")?
        {
            return Err("Cut is inside a transition".into());
        }
        let new_left_duration = to
            .checked_sub(left.timeline_start)
            .ok_or("Invalid position")?;
        let new_right_duration = right_end.checked_sub(to).ok_or("Invalid position")?;
        if delta > 0 {
            let max_left = map_frames(left_asset.duration, left_asset.fps, doc.fps)
                .map_err(|e| e.to_string())?
                .0
                .checked_sub(
                    map_frames(left.source_range.start, left_asset.fps, doc.fps)
                        .map_err(|e| e.to_string())?
                        .0,
                )
                .ok_or("Invalid position")?;
            if new_left_duration.0 > max_left {
                return Err("Outside source handles".into());
            }
        } else {
            let max_right = map_frames(right.source_range.end, right_asset.fps, doc.fps)
                .map_err(|e| e.to_string())?
                .0;
            if new_right_duration.0 > max_right {
                return Err("Outside source handles".into());
            }
        }

        let op = Operation::RollEdit {
            left_clip: left.id,
            right_clip: right.id,
            to,
        };
        let mut preview = doc.clone();
        if let Err(error) = op.apply(&mut preview) {
            return Err(match error {
                OpError::UnrepresentableEditBoundary { .. } => {
                    "Frame rate cannot place cut here".into()
                }
                other => other.to_string(),
            });
        }
        self.apply(vec![op], NextSelection::Single(right.id))?;
        Ok(to)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{asset, equal_rate_rig as rig, timeline};
    use kinewright_core::{AssetId, Command, MediaKind, Operation, TimeCode, Transition};

    #[test]
    fn refine_switch_moves_and_removes_switches_preserving_later_cuts_and_sound() {
        let mut base = rig();
        base.media_pool
            .push(asset(5, "Main", MediaKind::Video, (60, 1), 300));
        let mut t = timeline(base);
        t.append_cameras(
            &[(4, TimeCode(40)), (1, TimeCode(40)), (2, TimeCode(60))],
            1,
            2,
        )
        .unwrap();
        t.switch_camera(TimeCode(130), 1, false).unwrap();
        t.switch_camera(TimeCode(200), 2, false).unwrap();
        let initial = t.document().clone();
        let sound_track = initial.tracks[1].clone();
        let later_cut = initial.tracks[0].clips[3].clone();

        let moved = t.refine_switch(TimeCode(150), 1).unwrap();
        assert_eq!(moved, TimeCode(131));
        let after_plus = t.document().clone();
        assert_eq!(after_plus.tracks[1], sound_track);
        assert_eq!(after_plus.tracks[0].clips[3], later_cut);
        assert_eq!(
            after_plus.tracks[0].clips[1].source_range,
            TimeCode(0)..TimeCode(41)
        );
        assert_eq!(after_plus.tracks[0].clips[2].timeline_start, TimeCode(131));
        assert_eq!(
            after_plus.tracks[0].clips[2].source_range,
            TimeCode(41)..TimeCode(110)
        );
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &initial);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &after_plus);

        let back = t.refine_switch(moved, -1).unwrap();
        assert_eq!(back, TimeCode(130));
        assert_eq!(t.document(), &initial);

        let removed_at = t.refine_switch(TimeCode(150), 0).unwrap();
        assert_eq!(removed_at, TimeCode(130));
        let after_remove = t.document().clone();
        assert_eq!(after_remove.tracks[1], sound_track);
        assert_eq!(after_remove.tracks[0].clips.len(), 3);
        assert_eq!(after_remove.tracks[0].clips[2], later_cut);
        assert_eq!(after_remove.tracks[0].clips[1].asset, AssetId(2));
        assert_eq!(after_remove.tracks[0].clips[1].timeline_start, TimeCode(90));
        assert_eq!(
            after_remove.tracks[0].clips[1].source_range,
            TimeCode(0)..TimeCode(110)
        );
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &initial);
    }

    #[test]
    fn refine_switch_refuses_handles_mixed_clocks_locks_transitions_and_modified_shots() {
        let mut t = timeline(rig());
        t.append_cameras(
            &[
                (0, TimeCode(20)),
                (1, TimeCode(40)),
                (2, TimeCode(60)),
                (3, TimeCode(10)),
            ],
            1,
            2,
        )
        .unwrap();
        t.switch_camera(TimeCode(130), 3, false).unwrap();
        t.switch_camera(TimeCode(200), 2, false).unwrap();
        let before = t.document().clone();

        assert_eq!(
            t.refine_switch(TimeCode(110), 1).unwrap_err(),
            "No preceding switch"
        );
        let mut non_group = before.as_ref().clone();
        let mut blocker = non_group.tracks[0].clips[0].clone();
        blocker.id = non_group.next_clip_id().unwrap();
        blocker.link = None;
        blocker.timeline_start = TimeCode(70);
        blocker.source_range = TimeCode(100)..TimeCode(110);
        blocker.asset = AssetId(99);
        non_group
            .media_pool
            .push(asset(99, "Broll", MediaKind::Video, (30, 1), 120));
        non_group.tracks[0].clips.insert(1, blocker);
        let mut non_group_tl = timeline(non_group);
        assert_eq!(
            non_group_tl.refine_switch(TimeCode(110), 1).unwrap_err(),
            "Preceding clip is not in this sync group"
        );
        assert_eq!(
            t.refine_switch(TimeCode(130), 1).unwrap_err(),
            "Frame rate cannot place cut here"
        );
        let moved = t.refine_switch(TimeCode(130), 2).unwrap();
        assert_eq!(moved, TimeCode(132));
        t.execute(Command::Undo).unwrap();

        t.toggle_lock(0).unwrap();
        assert_eq!(
            t.refine_switch(TimeCode(130), 2).unwrap_err(),
            "Track is locked"
        );
        assert_eq!(t.document(), &before);
        t.toggle_lock(0).unwrap();

        t.toggle_lock(1).unwrap();
        t.refine_switch(TimeCode(130), 2).unwrap();
        assert_eq!(t.document().tracks[1], before.tracks[1]);
        t.execute(Command::Undo).unwrap();

        let mut with_transition = before.as_ref().clone();
        let right_id = with_transition.tracks[0].clips[2].id;
        Operation::AddTransition {
            clip: right_id,
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(10),
            },
        }
        .apply(&mut with_transition)
        .unwrap();
        let mut trans_tl = timeline(with_transition);
        assert_eq!(
            trans_tl.refine_switch(TimeCode(140), 2).unwrap_err(),
            "Switch has a transition"
        );
        assert_eq!(
            trans_tl.refine_switch(TimeCode(140), 0).unwrap_err(),
            "Switch has a transition"
        );

        let mut left_trans = before.as_ref().clone();
        let left_id = left_trans.tracks[0].clips[1].id;
        Operation::AddTransition {
            clip: left_id,
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(39),
            },
        }
        .apply(&mut left_trans)
        .unwrap();
        let mut left_trans_tl = timeline(left_trans);
        assert_eq!(
            left_trans_tl.refine_switch(TimeCode(140), -2).unwrap_err(),
            "Cut is inside a transition"
        );

        let mut no_handle = rig();
        no_handle.media_pool[1].duration = TimeCode(40);
        let mut nh_tl = timeline(no_handle);
        nh_tl
            .append_cameras(
                &[(0, TimeCode(0)), (1, TimeCode(20)), (2, TimeCode(40))],
                1,
                2,
            )
            .unwrap();
        nh_tl.switch_camera(TimeCode(130), 1, false).unwrap();
        assert_eq!(
            nh_tl.refine_switch(TimeCode(150), 1).unwrap_err(),
            "Outside source handles"
        );
        assert_eq!(
            nh_tl.refine_switch(TimeCode(150), 0).unwrap_err(),
            "Outside source handles"
        );

        let mut modified = before.as_ref().clone();
        let close_id = modified.tracks[0].clips[2].id;
        let descriptor = kinewright_core::effect_descriptor("opacity").unwrap();
        let parameters = descriptor
            .parameters
            .iter()
            .map(|p| {
                (
                    p.name.to_owned(),
                    kinewright_core::ParamValue::Integer(p.neutral),
                )
            })
            .collect();
        Operation::AddEffect {
            clip: close_id,
            effect: kinewright_core::Effect {
                id: kinewright_core::EffectId(1),
                name: "opacity".into(),
                parameters,
                keyframes: Default::default(),
                enabled: true,
                enabled_curve: None,
            },
        }
        .apply(&mut modified)
        .unwrap();
        let mut mod_tl = timeline(modified);
        assert_eq!(
            mod_tl.refine_switch(TimeCode(140), 0).unwrap_err(),
            "Current shot is modified"
        );

        let mut odd_remove = rig();
        odd_remove
            .media_pool
            .push(asset(5, "Main", MediaKind::Video, (60, 1), 300));
        let mut odd_tl = timeline(odd_remove);
        odd_tl
            .append_cameras(
                &[(0, TimeCode(20)), (4, TimeCode(40)), (2, TimeCode(60))],
                0,
                2,
            )
            .unwrap();
        odd_tl.switch_camera(TimeCode(130), 2, false).unwrap();
        let mut odd_doc = odd_tl.document().as_ref().clone();
        let main_id = odd_doc.tracks[0].clips[2].id;
        Operation::SplitClip {
            clip: main_id,
            at: TimeCode(131),
        }
        .apply(&mut odd_doc)
        .unwrap();
        let mut odd_tl = timeline(odd_doc);
        assert_eq!(
            odd_tl.refine_switch(TimeCode(130), 0).unwrap_err(),
            "Frame rate cannot cover this shot exactly"
        );

        let mut split_doc = before.as_ref().clone();
        let left_id = split_doc.tracks[0].clips[1].id;
        Operation::SplitClip {
            clip: left_id,
            at: TimeCode(110),
        }
        .apply(&mut split_doc)
        .unwrap();
        let mut th_tl = timeline(split_doc);
        assert_eq!(
            th_tl.refine_switch(TimeCode(115), 0).unwrap(),
            TimeCode(110)
        );
        assert_eq!(
            th_tl.document().tracks[0].clips[1].source_range,
            TimeCode(0)..TimeCode(40)
        );
    }
}
