use kinewright_core::{
    AssetId, Clip, ClipId, Document, Operation, ThreePointMode, TimeCode, Track, TrackId, TrackKind,
};

use super::context::{
    clip_contains, clip_end, clip_range, clip_referenced, group_member, has_clip_edits,
    member_span, origin_matches, plays_own_sound, ranges_overlap, sound_clip_is_whole, sound_range,
    take_at, take_span, track_by_id,
};
use crate::timeline::{NextSelection, Timeline};

fn find_take_sound<'a>(
    doc: &'a Document,
    group: &kinewright_core::SyncGroup,
    take_origin: i64,
) -> Result<Option<(TrackId, &'a Clip)>, String> {
    let span = take_span(doc, group, take_origin).ok_or("No synced cameras here")?;
    let mut found: Option<(TrackId, &'a Clip)> = None;
    for track in doc
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
    {
        for clip in &track.clips {
            if group_member(group, clip.asset).is_none() {
                continue;
            }
            if !ranges_overlap(clip_range(doc, clip)?, span.clone()) {
                continue;
            }
            let aligned = origin_matches(doc, group, clip, take_origin);
            if !clip.content.is_media() || !clip.plays_in_real_time() {
                return Err("Sound clip is retimed or modified".into());
            }
            if !aligned {
                return Err("Sound clip is out of sync".into());
            }
            if found.is_some() {
                return Err("Take has multiple sound clips".into());
            }
            found = Some((track.id, clip));
        }
    }
    Ok(found)
}

fn audio_track_free(
    doc: &Document,
    track_id: TrackId,
    range: std::ops::Range<TimeCode>,
    ignore: Option<ClipId>,
) -> bool {
    let Some(track) = track_by_id(doc, track_id) else {
        return false;
    };
    !track.clips.iter().any(|clip| {
        if Some(clip.id) == ignore {
            return false;
        }
        clip_end(doc, clip).is_ok_and(|end| ranges_overlap(clip.timeline_start..end, range.clone()))
    })
}

impl Timeline {
    pub fn camera_sound_at(&self, at: TimeCode) -> Option<AssetId> {
        let doc = self.document();
        let take = take_at(doc, at).ok()?;
        if let Some(shot_id) = take.here.shot {
            let shot = doc.clip(shot_id)?;
            if plays_own_sound(doc, take.here.track, shot) {
                return None;
            }
        }
        let mut active: Option<AssetId> = None;
        for track in doc
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
        {
            for clip in &track.clips {
                if !clip_contains(doc, clip, at) || group_member(take.group, clip.asset).is_none() {
                    continue;
                }
                if !clip.content.is_media()
                    || !clip.plays_in_real_time()
                    || clip.link.is_some()
                    || !origin_matches(doc, take.group, clip, take.origin)
                {
                    return None;
                }
                if let Some(existing) = active
                    && existing != clip.asset
                {
                    return None;
                }
                active = Some(clip.asset);
            }
        }
        active
    }

    pub fn camera_sound(&mut self, at: TimeCode, asset: AssetId) -> Result<(), String> {
        let doc = self.editable()?;
        let take = take_at(doc, at)?;
        if let Some(shot_id) = take.here.shot {
            let shot = doc.clip(shot_id).ok_or("Missing clip")?;
            if plays_own_sound(doc, take.here.track, shot) {
                return Err("Shot plays its own sound".into());
            }
        }
        let member = group_member(take.group, asset).ok_or("Source is not in this sync group")?;
        let new_media = doc.asset(asset).ok_or("Missing source")?;
        if new_media.duration <= TimeCode::ZERO {
            return Err("Source has no frames".into());
        }
        if !new_media.kind.supports(TrackKind::Audio) {
            return Err("Source has no audio".into());
        }
        let raw_span = member_span(doc, take.origin, member, new_media)?;
        if !(raw_span.start <= at.0 && at.0 < raw_span.end) {
            return Err(format!("{} has no sound here", member.angle_name));
        }

        if !self.shot_routes_audio() {
            return Err("Shot has no audio output".into());
        }
        let current = find_take_sound(doc, take.group, take.origin)?;
        if let Some((_, clip)) = current {
            if clip.link.is_some() {
                return Err("Sound clip is linked".into());
            }
            if has_clip_edits(clip) {
                return Err("Sound clip is modified".into());
            }
            if clip_referenced(doc, clip.id) {
                return Err("Sound clip is referenced by another edit".into());
            }
            let old_media = doc.asset(clip.asset).ok_or("Missing source")?;
            if !sound_clip_is_whole(clip, old_media) {
                return Err("Sound clip was trimmed or split".into());
            }
            if clip.asset == asset {
                return Ok(());
            }
        }

        let (new_source_in, range) = sound_range(doc, new_media, raw_span)?;
        let mut operations = Vec::with_capacity(2);
        let audio_track = if let Some((track_id, clip)) = current {
            if !audio_track_free(doc, track_id, range.clone(), Some(clip.id)) {
                return Err("Audio track is occupied".into());
            }
            operations.push(Operation::DeleteClip { clip: clip.id });
            track_id
        } else if let Some(track) = doc
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
        {
            if !audio_track_free(doc, track.id, range.clone(), None) {
                return Err("Audio track is occupied".into());
            }
            track.id
        } else {
            let id = doc.next_track_id().map_err(|e| e.to_string())?;
            operations.push(Operation::AddTrack {
                track: Track {
                    id,
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            });
            id
        };
        operations.push(Operation::PatchedThreePointEdit {
            asset,
            source_in: Some(new_source_in),
            source_out: Some(new_media.duration),
            timeline_in: Some(range.start),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
            video_track: None,
            audio_track: Some(audio_track),
        });
        self.apply(operations, NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{asset, timeline};
    use crate::cut::tests::linked;
    use kinewright_core::{AssetId, Command, Document, MediaKind, Operation, Rational, TimeCode};

    fn rig() -> Document {
        let mut doc = linked();
        doc.media_pool
            .push(asset(2, "Side", MediaKind::Video, (24, 1), 120));
        doc.media_pool
            .push(asset(3, "Recorder", MediaKind::Audio, (60, 1), 480));
        doc.media_pool
            .push(asset(4, "Close", MediaKind::AudioVideo, (30, 1), 160));
        doc
    }

    #[test]
    fn camera_sound_needs_audio_placements_all_the_way_to_the_main_timeline() {
        let mut t = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (60, 1), 200),
            ],
            ..Document::default()
        });
        let sources = [(0, TimeCode::ZERO), (1, TimeCode::ZERO)];
        t.append_cameras(&sources, 0, 0).unwrap();
        t.select_all();
        t.make_shot().unwrap();
        t.enter_shot().unwrap();
        t.camera_sound(TimeCode(50), AssetId(2)).unwrap();
        assert_eq!(t.camera_sound_at(TimeCode(50)), Some(AssetId(2)));

        t.select(1);
        t.make_shot().unwrap();
        t.enter_shot().unwrap();
        t.append_cameras(&sources, 0, 1).unwrap();
        t.select_all();
        t.make_shot().unwrap();
        t.enter_shot().unwrap();
        let before = t.root_document().clone();
        assert_eq!(t.camera_sound_at(TimeCode(250)), Some(AssetId(2)));
        assert_eq!(
            t.camera_sound(TimeCode(250), AssetId(1)).unwrap_err(),
            "Shot has no audio output"
        );
        assert_eq!(t.root_document(), &before);
    }

    #[test]
    fn camera_sound_switches_between_external_and_camera_audio_and_undoes() {
        let base = rig();
        let mut t = timeline(base.clone());
        assert_eq!(t.camera_sound_at(TimeCode(20)), None);
        t.append_cameras(
            &[
                (0, TimeCode(20)),
                (1, TimeCode(12)),
                (2, TimeCode(60)),
                (3, TimeCode(0)),
            ],
            1,
            2,
        )
        .unwrap();
        t.switch_camera(TimeCode(130), 1, false).unwrap();
        let initial = t.document().clone();
        let video_track = initial.tracks[0].clone();
        assert_eq!(t.camera_sound_at(TimeCode(150)), Some(AssetId(3)));
        assert_eq!(t.camera_sound_at(TimeCode(5)), None);
        assert_eq!(t.camera_sound_at(TimeCode(10)), None);
        assert_eq!(t.camera_sound_at(TimeCode(600)), None);

        t.camera_sound(TimeCode(150), AssetId(1)).unwrap();
        let after_a = t.document().clone();
        assert_eq!(after_a.tracks[0], video_track);
        assert_eq!(after_a.tracks[1].clips[0], base.tracks[1].clips[0]);
        let snd_a = &after_a.tracks[1].clips[1];
        assert_eq!(snd_a.asset, AssetId(1));
        assert_eq!(snd_a.timeline_start, TimeCode(90));
        assert_eq!(snd_a.source_range, TimeCode::ZERO..TimeCode(200));
        assert!(snd_a.link.is_none());
        assert_eq!(t.camera_sound_at(TimeCode(150)), Some(AssetId(1)));
        assert_eq!(t.camera_sound_at(TimeCode(80)), None);

        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &initial);
        assert_eq!(t.camera_sound_at(TimeCode(150)), Some(AssetId(3)));
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &after_a);

        t.camera_sound(TimeCode(150), AssetId(4)).unwrap();
        let after_close = t.document().clone();
        assert_eq!(after_close.tracks[0], video_track);
        let snd_close = &after_close.tracks[1].clips[1];
        assert_eq!(snd_close.asset, AssetId(4));
        assert_eq!(snd_close.timeline_start, TimeCode(130));
        assert_eq!(snd_close.source_range, TimeCode::ZERO..TimeCode(160));
        assert_eq!(t.camera_sound_at(TimeCode(150)), Some(AssetId(4)));

        t.camera_sound(TimeCode(110), AssetId(3)).unwrap();
        assert_eq!(t.camera_sound_at(TimeCode(110)), Some(AssetId(3)));
        assert_eq!(t.document().tracks[1].clips[1].timeline_start, TimeCode(70));

        t.camera_sound(TimeCode(110), AssetId(3)).unwrap();
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &after_close);
    }

    #[test]
    fn camera_sound_trims_preroll_at_frame_zero_and_refuses_unsafe_switches() {
        let mut t = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode::ZERO,
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (30, 1), 150),
                asset(3, "Silent", MediaKind::Video, (60, 1), 200),
            ],
            ..Document::default()
        });
        t.append_cameras(
            &[(0, TimeCode::ZERO), (1, TimeCode(15)), (2, TimeCode::ZERO)],
            0,
            0,
        )
        .unwrap();
        t.camera_sound(TimeCode(50), AssetId(2)).unwrap();
        let doc = t.document();
        assert_eq!(doc.tracks[1].clips[0].timeline_start, TimeCode::ZERO);
        assert_eq!(
            doc.tracks[1].clips[0].source_range,
            TimeCode(15)..TimeCode(150)
        );
        assert_eq!(t.camera_sound_at(TimeCode(50)), Some(AssetId(2)));

        assert_eq!(
            t.camera_sound(TimeCode(50), AssetId(3)).unwrap_err(),
            "Source has no audio"
        );
        let before = t.document().clone();
        t.step_camera(TimeCode(50), AssetId(2), 1).unwrap();
        assert_eq!(
            t.document().tracks[1].clips[0].source_range,
            TimeCode(14)..TimeCode(150)
        );
        t.step_camera(TimeCode(50), AssetId(2), -1).unwrap();
        assert_eq!(t.document(), &before);
        for _ in 0..15 {
            t.step_camera(TimeCode(50), AssetId(2), 1).unwrap();
        }
        let whole = t.document().clone();
        assert_eq!(
            whole.tracks[1].clips[0].source_range,
            TimeCode::ZERO..TimeCode(150)
        );
        t.step_camera(TimeCode(50), AssetId(2), -1).unwrap();
        assert_eq!(
            t.document().tracks[1].clips[0].source_range,
            TimeCode(1)..TimeCode(150)
        );
        t.step_camera(TimeCode(50), AssetId(2), 1).unwrap();
        assert_eq!(t.document(), &whole);
        let mut odd = timeline(Document {
            fps: Rational::new(60, 1).unwrap(),
            duration: TimeCode::ZERO,
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (60, 1), 200),
                asset(2, "B", MediaKind::AudioVideo, (24, 1), 120),
            ],
            ..Document::default()
        });
        odd.append_cameras(&[(0, TimeCode(29)), (1, TimeCode(12))], 0, 0)
            .unwrap();
        assert_eq!(
            odd.camera_sound(TimeCode(50), AssetId(2)).unwrap_err(),
            "Source frame rate cannot start at timeline frame 0"
        );

        let mut guarded = timeline(rig());
        guarded
            .append_cameras(
                &[
                    (0, TimeCode(20)),
                    (1, TimeCode(12)),
                    (2, TimeCode(60)),
                    (3, TimeCode(0)),
                ],
                1,
                2,
            )
            .unwrap();
        let before = guarded.document().clone();
        assert_eq!(
            guarded.camera_sound(TimeCode(110), AssetId(4)).unwrap_err(),
            "Close has no sound here"
        );
        guarded.toggle_lock(1).unwrap();
        assert_eq!(
            guarded.camera_sound(TimeCode(150), AssetId(1)).unwrap_err(),
            "Track is locked"
        );
        assert_eq!(guarded.document(), &before);
        guarded.toggle_lock(1).unwrap();
        guarded.toggle_lock(0).unwrap();
        guarded.camera_sound(TimeCode(150), AssetId(1)).unwrap();
        assert_eq!(guarded.document().tracks[0], before.tracks[0]);
        guarded.execute(Command::Undo).unwrap();

        let mut gained = before.as_ref().clone();
        let sound_id = gained.tracks[1].clips[1].id;
        Operation::SetClipAudio {
            clip: sound_id,
            gain_tenth_db: -30,
            fade_in_frames: TimeCode::ZERO,
            fade_out_frames: TimeCode::ZERO,
        }
        .apply(&mut gained)
        .unwrap();
        let mut gained_tl = timeline(gained);
        assert_eq!(
            gained_tl
                .camera_sound(TimeCode(150), AssetId(1))
                .unwrap_err(),
            "Sound clip is modified"
        );

        let mut trimmed = before.as_ref().clone();
        let sound_id = trimmed.tracks[1].clips[1].id;
        Operation::TrimClip {
            clip: sound_id,
            new_source: TimeCode(10)..TimeCode(480),
        }
        .apply(&mut trimmed)
        .unwrap();
        let mut trimmed_tl = timeline(trimmed);
        assert_eq!(
            trimmed_tl
                .camera_sound(TimeCode(150), AssetId(1))
                .unwrap_err(),
            "Sound clip was trimmed or split"
        );

        let mut own = before.as_ref().clone();
        own.tracks[0].clips[1].asset = AssetId(1);
        own.tracks[0].clips[1].picture_only = false;
        own.tracks[0].clips[1].source_range = TimeCode(5)..TimeCode(65);
        let mut own_tl = timeline(own);
        assert_eq!(own_tl.camera_sound_at(TimeCode(120)), None);
        assert_eq!(
            own_tl.camera_sound(TimeCode(120), AssetId(1)).unwrap_err(),
            "Shot plays its own sound"
        );

        let mut two_sounds = before.as_ref().clone();
        let mut extra_track = two_sounds.tracks[1].clone();
        extra_track.id = two_sounds.next_track_id().unwrap();
        extra_track.clips = vec![two_sounds.tracks[1].clips[1].clone()];
        extra_track.clips[0].id = two_sounds.next_clip_id().unwrap();
        extra_track.clips[0].asset = AssetId(1);
        extra_track.clips[0].timeline_start = TimeCode(90);
        extra_track.clips[0].source_range = TimeCode::ZERO..TimeCode(200);
        two_sounds.tracks.push(extra_track);
        let mut retimed = two_sounds.clone();
        retimed.tracks[2].clips[0].timeline_start = TimeCode(200);
        retimed.tracks[2].clips[0].speed_percent = 200;
        assert_eq!(
            timeline(retimed)
                .camera_sound(TimeCode(150), AssetId(1))
                .unwrap_err(),
            "Sound clip is retimed or modified"
        );
        let mut two_tl = timeline(two_sounds);
        assert_eq!(two_tl.camera_sound_at(TimeCode(150)), None);
        assert_eq!(
            two_tl.camera_sound(TimeCode(150), AssetId(4)).unwrap_err(),
            "Take has multiple sound clips"
        );

        let mut occ_tl = timeline(before.as_ref().clone());
        occ_tl.camera_sound(TimeCode(150), AssetId(4)).unwrap();
        let mut occupied = occ_tl.document().as_ref().clone();
        occupied.tracks[1].clips[0].source_range = TimeCode(100)..TimeCode(145);
        let mut occ_tl = timeline(occupied);
        assert_eq!(
            occ_tl.camera_sound(TimeCode(150), AssetId(1)).unwrap_err(),
            "Audio track is occupied"
        );

        let mut missing_snd = before.as_ref().clone();
        let sound_id = missing_snd.tracks[1].clips[1].id;
        Operation::DeleteClip { clip: sound_id }
            .apply(&mut missing_snd)
            .unwrap();
        let mut ms_tl = timeline(missing_snd);
        assert_eq!(ms_tl.camera_sound_at(TimeCode(150)), None);
        ms_tl.camera_sound(TimeCode(150), AssetId(1)).unwrap();
        assert_eq!(ms_tl.camera_sound_at(TimeCode(150)), Some(AssetId(1)));
    }
}
