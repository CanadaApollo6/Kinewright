use kinewright_core::{
    AssetId, Clip, Document, MAIN_TIMELINE, MediaAsset, Operation, SyncGroup, TimeCode, Track,
    TrackKind, map_frames, sync_offset_limit,
};

use super::context::{
    clip_range, clip_referenced, group_member, has_clip_edits, origin_matches, plays_own_sound,
    ranges_overlap, slip_source_in, sound_clip_is_whole, sound_range, take_at, take_span,
};
use crate::timeline::{NextSelection, Timeline, sync_rate};

fn group_reused(root: &Document, doc: &Document, group: &SyncGroup, take_origin: i64) -> bool {
    root.reachable_tracks().into_iter().any(|track| {
        let local = doc.tracks.iter().any(|open| open.id == track.id);
        track.clips.iter().any(|clip| {
            clip.content.is_media()
                && group_member(group, clip.asset).is_some()
                && (!local
                    || (clip.link.is_none()
                        && clip.plays_in_real_time()
                        && !origin_matches(doc, group, clip, take_origin)))
        })
    })
}

fn shifted_sound(
    doc: &Document,
    clip: &Clip,
    media: &MediaAsset,
    delta: i64,
) -> Result<(TimeCode, std::ops::Range<TimeCode>), String> {
    let old_in = clip.source_range.start;
    let skip = map_frames(old_in, media.fps, doc.fps).map_err(|e| e.to_string())?;
    let start = clip
        .timeline_start
        .checked_sub(skip)
        .and_then(|t| t.checked_add(TimeCode(delta)))
        .ok_or("Invalid position")?;
    let length = map_frames(media.duration, media.fps, doc.fps).map_err(|e| e.to_string())?;
    let end = start.checked_add(length).ok_or("Invalid position")?;
    sound_range(doc, media, start.0..end.0)
}

fn adjust_sound(
    doc: &Document,
    track: &Track,
    clip: &Clip,
    media: &MediaAsset,
    delta: i64,
) -> Result<Vec<Operation>, String> {
    if !sound_clip_is_whole(clip, media) {
        return Err("Sound clip was trimmed or split".into());
    }
    let old_in = clip.source_range.start;
    let (new_in, range) = shifted_sound(doc, clip, media, delta)?;
    let move_to = |to| Operation::MoveClip {
        clip: clip.id,
        to_track: track.id,
        to,
    };
    if new_in == old_in {
        return Ok(vec![move_to(range.start)]);
    }
    if has_clip_edits(clip) || clip_referenced(doc, clip.id) {
        return Err("Sound clip is modified".into());
    }
    let trim = Operation::TrimClip {
        clip: clip.id,
        new_source: new_in..media.duration,
    };
    if new_in < old_in {
        let later = clip
            .timeline_start
            .checked_add(TimeCode(delta))
            .ok_or("Invalid position")?;
        Ok(vec![move_to(later), trim])
    } else {
        Ok(vec![trim, move_to(range.start)])
    }
}

fn is_whole_media_clip(clip: &Clip, asset_duration: TimeCode) -> bool {
    clip.source_range.start == TimeCode::ZERO && clip.source_range.end == asset_duration
}

impl Timeline {
    pub fn step_camera(
        &mut self,
        at: TimeCode,
        asset: AssetId,
        direction: i64,
    ) -> Result<(), String> {
        let doc = self.editable()?;
        let media = doc.asset(asset).ok_or("Missing source")?;
        if media.fps == doc.fps {
            return self.nudge_camera(at, asset, direction);
        }
        let take = take_at(doc, at)?;
        let mut targets = Vec::new();
        for track in &doc.tracks {
            for clip in &track.clips {
                if clip.asset == asset && origin_matches(doc, take.group, clip, take.origin) {
                    targets.push((track.kind, clip));
                }
            }
        }
        for distance in 1..=super::FRAME_SEARCH_LIMIT {
            let delta = direction.signum() * distance;
            let fits = targets.iter().all(|&(kind, clip)| {
                if kind == TrackKind::Audio {
                    shifted_sound(doc, clip, media, delta).is_ok()
                } else {
                    is_whole_media_clip(clip, media.duration)
                        || slip_source_in(doc, clip, media, delta).is_ok()
                }
            });
            if fits {
                return self.nudge_camera(at, asset, delta);
            }
        }
        Err("No common sync step within source handles".into())
    }

    fn nudge_camera(&mut self, at: TimeCode, asset: AssetId, delta: i64) -> Result<(), String> {
        let doc = self.editable()?;
        let take = take_at(doc, at)?;
        let main_fps = sync_rate(doc);
        if doc.timeline_id() != MAIN_TIMELINE && main_fps != doc.fps {
            return Err("Switch to the main timeline to nudge sync".into());
        }
        let member_index = take
            .group
            .members
            .iter()
            .position(|member| member.asset == asset)
            .ok_or("Source is not in this sync group")?;
        let media = doc.asset(asset).ok_or("Missing source")?;
        if media.duration <= TimeCode::ZERO {
            return Err("Source has no frames".into());
        }
        let old_offset = take.group.members[member_index].offset.0;
        let new_offset = old_offset.checked_add(delta).ok_or("Invalid sync offset")?;
        let limit = sync_offset_limit(main_fps).0;
        if !(-limit..=limit).contains(&new_offset) {
            return Err("Sync offset is more than a day".into());
        }
        if group_reused(self.root_document(), doc, take.group, take.origin) {
            return Err("Source is used in another take of this group".into());
        }
        let span = take_span(doc, take.group, take.origin).ok_or("No synced cameras here")?;

        let mut moves = Vec::new();
        let mut adjustments = Vec::new();
        for track in &doc.tracks {
            for clip in &track.clips {
                if clip.asset != asset {
                    continue;
                }
                let Ok(range) = clip_range(doc, clip) else {
                    if origin_matches(doc, take.group, clip, take.origin) {
                        return Err("Synced clip is damaged".into());
                    }
                    continue;
                };
                let aligned = origin_matches(doc, take.group, clip, take.origin);
                if !aligned {
                    if ranges_overlap(range, span.clone())
                        && (track.id == take.here.track || track.kind == TrackKind::Audio)
                    {
                        if !clip.content.is_media() || !clip.plays_in_real_time() {
                            return Err("Synced clip is retimed or modified".into());
                        }
                        return Err("Synced clip is out of sync".into());
                    }
                    continue;
                }
                if !clip.content.is_media() || !clip.plays_in_real_time() {
                    return Err("Synced clip is retimed or modified".into());
                }
                if clip.link.is_some() {
                    return Err("Synced clip is linked".into());
                }
                if track.kind == TrackKind::Video && plays_own_sound(doc, track.id, clip) {
                    return Err("Shot plays its own sound".into());
                }
                if track.kind == TrackKind::Audio {
                    adjustments.extend(adjust_sound(doc, track, clip, media, delta)?);
                } else if is_whole_media_clip(clip, media.duration) {
                    let to = clip
                        .timeline_start
                        .checked_add(TimeCode(delta))
                        .ok_or("Invalid position")?;
                    if to < TimeCode::ZERO {
                        return Err("Clip would start before timeline start".into());
                    }
                    let duration = doc.clip_duration(clip).map_err(|e| e.to_string())?;
                    to.checked_add(duration).ok_or("Invalid position")?;
                    moves.push((track.id, clip.id, range.start, range.end, to));
                } else {
                    let new_source_in = slip_source_in(doc, clip, media, delta)?;
                    adjustments.push(Operation::SlipClip {
                        clip: clip.id,
                        new_source_in,
                    });
                }
            }
        }
        if delta == 0 {
            return Ok(());
        }
        if delta > 0 {
            moves.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.2.cmp(&a.2)));
        } else {
            moves.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.3.cmp(&b.3)));
        }

        let mut updated = take.group.clone();
        updated.members[member_index].offset = TimeCode(new_offset);
        let mut operations = Vec::with_capacity(moves.len() + adjustments.len() + 1);
        for (to_track, clip, _, _, to) in moves {
            operations.push(Operation::MoveClip { clip, to_track, to });
        }
        operations.extend(adjustments);
        operations.push(Operation::UpsertSyncGroup {
            sync_group: updated,
        });
        self.apply(operations, NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{asset, equal_rate_rig as rig, timeline};
    use kinewright_core::{AssetId, Command, Document, MediaKind, Operation, Rational, TimeCode};

    #[test]
    fn nudge_moves_whole_clips_slips_cut_shots_updates_group_and_undoes() {
        let base = rig();
        let mut t = timeline(base.clone());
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
        t.switch_camera(TimeCode(130), 1, false).unwrap();
        t.switch_camera(TimeCode(200), 2, false).unwrap();
        let before = t.document().clone();

        assert_eq!(
            t.nudge_camera(TimeCode(150), AssetId(2), 5).unwrap_err(),
            "Outside source handles"
        );
        assert_eq!(t.document(), &before);

        t.switch_camera(TimeCode(160), 3, false).unwrap();
        let cut = t.document().clone();
        t.nudge_camera(TimeCode(150), AssetId(4), 2).unwrap();
        let after_close = t.document().clone();
        assert_eq!(after_close.tracks[0].clips[0], base.tracks[0].clips[0]);
        assert_eq!(after_close.tracks[1].clips[0], base.tracks[1].clips[0]);
        assert_eq!(after_close.tracks[1].clips[1], cut.tracks[1].clips[1]);
        assert_eq!(
            after_close.catalog.sync_groups[0].members[3].offset,
            TimeCode(42)
        );
        assert_eq!(after_close.tracks[0].clips[1], cut.tracks[0].clips[1]);
        assert_eq!(after_close.tracks[0].clips[2], cut.tracks[0].clips[2]);
        assert_eq!(after_close.tracks[0].clips[4], cut.tracks[0].clips[4]);
        let close = &after_close.tracks[0].clips[3];
        assert_eq!(close.timeline_start, TimeCode(160));
        assert_eq!(close.source_range, TimeCode(24)..TimeCode(44));
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &cut);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &after_close);

        t.nudge_camera(TimeCode(150), AssetId(3), 4).unwrap();
        let after_sound = t.document().clone();
        assert_eq!(after_sound.tracks[0], after_close.tracks[0]);
        assert_eq!(after_sound.tracks[1].clips[1].timeline_start, TimeCode(74));
        assert_eq!(
            after_sound.tracks[1].clips[1].source_range,
            TimeCode::ZERO..TimeCode(480)
        );
        assert_eq!(
            after_sound.catalog.sync_groups[0].members[2].offset,
            TimeCode(4)
        );
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &after_close);

        let two_doc = Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode::ZERO,
            media_pool: vec![
                asset(1, "A", MediaKind::Video, (60, 1), 300),
                asset(2, "B", MediaKind::Video, (60, 1), 300),
                asset(3, "R", MediaKind::Audio, (60, 1), 300),
            ],
            ..Document::default()
        };
        let mut multi = timeline(two_doc);
        multi
            .append_cameras(
                &[(0, TimeCode(60)), (1, TimeCode(60)), (2, TimeCode(60))],
                0,
                2,
            )
            .unwrap();
        multi.switch_camera(TimeCode(100), 2, false).unwrap();
        multi.switch_camera(TimeCode(150), 1, false).unwrap();
        multi.switch_camera(TimeCode(200), 2, false).unwrap();
        multi.switch_camera(TimeCode(250), 1, false).unwrap();
        let multi_before = multi.document().clone();
        multi.nudge_camera(TimeCode(120), AssetId(2), 5).unwrap();
        let multi_after = multi.document().clone();
        assert_eq!(
            multi_after.catalog.sync_groups[0].members[1].offset,
            TimeCode(5)
        );
        assert_eq!(
            multi_after.tracks[0].clips[1].source_range,
            TimeCode(95)..TimeCode(145)
        );
        assert_eq!(
            multi_after.tracks[0].clips[3].source_range,
            TimeCode(195)..TimeCode(245)
        );
        assert_eq!(
            multi_after.tracks[0].clips[0],
            multi_before.tracks[0].clips[0]
        );
        assert_eq!(
            multi_after.tracks[0].clips[2],
            multi_before.tracks[0].clips[2]
        );
        assert_eq!(
            multi_after.tracks[0].clips[4],
            multi_before.tracks[0].clips[4]
        );
        multi.execute(Command::Undo).unwrap();
        assert_eq!(multi.document(), &multi_before);

        multi.nudge_camera(TimeCode(120), AssetId(2), -5).unwrap();
        let multi_neg = multi.document().clone();
        assert_eq!(
            multi_neg.catalog.sync_groups[0].members[1].offset,
            TimeCode(-5)
        );
        assert_eq!(
            multi_neg.tracks[0].clips[1].source_range,
            TimeCode(105)..TimeCode(155)
        );
        assert_eq!(
            multi_neg.tracks[0].clips[3].source_range,
            TimeCode(205)..TimeCode(255)
        );
        multi.nudge_camera(TimeCode(120), AssetId(2), 0).unwrap();
        assert_eq!(multi.document(), &multi_neg);
        multi.execute(Command::Undo).unwrap();
        assert_eq!(multi.document(), &multi_before);

        assert_eq!(
            multi
                .nudge_camera(TimeCode(120), AssetId(2), -51)
                .unwrap_err(),
            "Outside source handles"
        );
        assert_eq!(multi.document(), &multi_before);

        multi.nudge_camera(TimeCode(120), AssetId(3), 4).unwrap();
        assert_eq!(
            multi.document().tracks[1].clips[0].timeline_start,
            TimeCode(4)
        );
        multi.nudge_camera(TimeCode(120), AssetId(3), -4).unwrap();
        assert_eq!(
            multi.document().tracks[1].clips[0].timeline_start,
            TimeCode::ZERO
        );
        let mut blocked = multi.document().as_ref().clone();
        let mut extra = blocked.tracks[1].clips[0].clone();
        extra.id = blocked.next_clip_id().unwrap();
        extra.timeline_start = TimeCode(300);
        extra.asset = AssetId(99);
        extra.source_range = TimeCode::ZERO..TimeCode(20);
        blocked
            .media_pool
            .push(asset(99, "Bed", MediaKind::Audio, (60, 1), 20));
        blocked.tracks[1].clips.push(extra);
        blocked.duration = TimeCode(320);
        let mut blocked_tl = timeline(blocked);
        assert_eq!(
            blocked_tl
                .nudge_camera(TimeCode(120), AssetId(3), 1)
                .unwrap_err(),
            "Clips would overlap"
        );
    }

    #[test]
    fn a_sync_change_cannot_leave_recordings_in_a_parent_or_nested_shot_behind() {
        let mut t = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (60, 1), 200),
            ],
            ..Document::default()
        });
        t.append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 1)
            .unwrap();
        t.switch_camera(TimeCode(40), 2, false).unwrap();
        t.switch_camera(TimeCode(80), 1, false).unwrap();
        t.select(2);
        t.make_shot().unwrap();
        let root = t.root_document().clone();
        assert!(t.step_camera(TimeCode(10), AssetId(2), 1).is_err());
        t.enter_shot().unwrap();
        assert!(t.step_camera(TimeCode(10), AssetId(2), 1).is_err());
        assert_eq!(t.root_document(), &root);

        t.leave_shot().unwrap();
        t.copy().unwrap();
        t.break_shot().unwrap();
        let expanded = t.document().clone();
        assert_eq!(expanded.composites.len(), 1);
        t.step_camera(TimeCode(10), AssetId(2), 1).unwrap();
        assert_eq!(
            t.document().tracks[0].clips[1].source_range,
            TimeCode(39)..TimeCode(79)
        );
        let after = t.document().clone();
        assert_eq!(
            t.paste(after.duration).unwrap_err(),
            "Camera sync has changed"
        );
        assert_eq!(t.document(), &after);
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &expanded);
        t.paste(expanded.duration).unwrap();
        assert!(t.step_camera(TimeCode(10), AssetId(2), 1).is_err());
    }

    #[test]
    fn a_camera_step_finds_a_common_frame_for_an_odd_cut_and_preroll_sound() {
        let mut t = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (24, 1), 120),
            ],
            ..Document::default()
        });
        t.append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode(12))], 0, 0)
            .unwrap();
        t.switch_camera(TimeCode(40), 2, false).unwrap();
        t.switch_camera(TimeCode(88), 1, false).unwrap();
        t.camera_sound(TimeCode(50), AssetId(2)).unwrap();
        let before = t.document().clone();
        assert_eq!(
            before.tracks[0].clips[1].source_range,
            TimeCode(28)..TimeCode(47)
        );
        t.step_camera(TimeCode(50), AssetId(2), 1).unwrap();
        assert_eq!(
            t.document().catalog.sync_groups[0].members[1].offset,
            TimeCode(-25)
        );
        assert_eq!(
            t.document().tracks[0].clips[1].source_range,
            TimeCode(26)..TimeCode(45)
        );
        assert_eq!(
            t.document().tracks[1].clips[0].source_range,
            TimeCode(10)..TimeCode(120)
        );
        t.step_camera(TimeCode(50), AssetId(2), -1).unwrap();
        assert_eq!(t.document(), &before);
    }

    #[test]
    fn nudge_moves_uncut_opening_camera_and_updates_both_video_and_sound() {
        let doc = Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode::ZERO,
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (60, 1), 200),
            ],
            ..Document::default()
        };
        let mut t = timeline(doc);
        t.append_cameras(&[(0, TimeCode(20)), (1, TimeCode(40))], 0, 0)
            .unwrap();
        let before = t.document().clone();
        t.nudge_camera(TimeCode(50), AssetId(1), 6).unwrap();
        let after = t.document();
        assert_eq!(after.tracks[0].clips[0].timeline_start, TimeCode(6));
        assert_eq!(after.tracks[1].clips[0].timeline_start, TimeCode(6));
        assert_eq!(after.catalog.sync_groups[0].members[0].offset, TimeCode(6));
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &before);
    }

    #[test]
    fn nudge_enforces_handles_locks_mixed_clocks_other_takes_and_modified_clips() {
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
            t.nudge_camera(TimeCode(150), AssetId(2), 1).unwrap_err(),
            "Outside source handles"
        );
        assert_eq!(t.document(), &before);

        assert_eq!(
            t.nudge_camera(TimeCode(150), AssetId(4), 1).unwrap_err(),
            "Camera frame rate cannot represent this nudge"
        );
        assert_eq!(t.document(), &before);

        t.step_camera(TimeCode(150), AssetId(4), 1).unwrap();
        let nudged_mixed = t.document().clone();
        let close = &nudged_mixed.tracks[0].clips[2];
        assert_eq!(close.timeline_start, TimeCode(130));
        assert_eq!(close.source_range, TimeCode(9)..TimeCode(44));
        assert_eq!(
            nudged_mixed.catalog.sync_groups[0].members[3].offset,
            TimeCode(42)
        );
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &before);

        t.toggle_lock(0).unwrap();
        assert_eq!(
            t.nudge_camera(TimeCode(150), AssetId(4), 2).unwrap_err(),
            "Track is locked"
        );
        assert_eq!(t.document(), &before);
        t.toggle_lock(0).unwrap();

        t.toggle_lock(1).unwrap();
        t.nudge_camera(TimeCode(150), AssetId(4), 2).unwrap();
        assert_eq!(t.document().tracks[1], before.tracks[1]);
        t.execute(Command::Undo).unwrap();

        let mut retimed = before.as_ref().clone();
        let close_id = retimed.tracks[0].clips[2].id;
        Operation::SetClipSpeed {
            clip: close_id,
            speed_percent: 200,
        }
        .apply(&mut retimed)
        .unwrap();
        let mut retimed_tl = timeline(retimed);
        assert_eq!(
            retimed_tl
                .nudge_camera(TimeCode(150), AssetId(4), 2)
                .unwrap_err(),
            "Synced clip is retimed or modified"
        );

        let mut own_sound = before.as_ref().clone();
        own_sound.tracks[0].clips[2].picture_only = false;
        let mut own_tl = timeline(own_sound);
        assert_eq!(
            own_tl
                .nudge_camera(TimeCode(150), AssetId(4), 2)
                .unwrap_err(),
            "Shot plays its own sound"
        );

        let mut tt = timeline(rig());
        let sources = [(0, TimeCode(20)), (1, TimeCode(40)), (2, TimeCode(60))];
        tt.append_cameras(&sources, 1, 2).unwrap();
        tt.append_cameras(&sources, 1, 2).unwrap();
        let two_before = tt.document().clone();
        assert_eq!(
            tt.nudge_camera(TimeCode(150), AssetId(2), 2).unwrap_err(),
            "Source is used in another take of this group"
        );
        assert!(tt.nudge_camera(TimeCode(150), AssetId(1), 2).is_err());
        assert_eq!(tt.document(), &two_before);

        let mut fresh = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode::ZERO,
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 120),
                asset(2, "B", MediaKind::AudioVideo, (60, 1), 120),
            ],
            ..Document::default()
        });
        fresh
            .append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
            .unwrap();
        let fresh_before = fresh.document().clone();
        assert_eq!(
            fresh
                .nudge_camera(TimeCode(10), AssetId(1), -1)
                .unwrap_err(),
            "Clip would start before timeline start"
        );
        assert_eq!(fresh.document(), &fresh_before);
    }
}
