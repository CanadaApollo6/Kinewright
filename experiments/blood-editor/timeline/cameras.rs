mod context;
pub(crate) use context::member_offset;
mod nudge;
mod refine;
mod sound;

use std::collections::HashSet;

use kinewright_core::{
    AngleChange, AngleError, ClipId, MediaAsset, MediaKind, Operation, SyncGroup, SyncGroupId,
    SyncGroupMember, TimeCode, TrackKind, angles_at, apply_batch, map_frames, place_synced_set,
    plan_angle_switch,
};

use super::{NextSelection, Timeline};
use crate::cut;

const FRAME_SEARCH_LIMIT: i64 = 240;

fn is_camera(kind: MediaKind) -> bool {
    matches!(kind, MediaKind::Video | MediaKind::AudioVideo)
}

fn angle_error(error: AngleError) -> String {
    match error {
        AngleError::NoSyncedCameras(_) => "No synced cameras here".into(),
        AngleError::MissingGroup(_) => "Missing sync group".into(),
        AngleError::NotACamera(_) => "Source is not a camera".into(),
        AngleError::NotAMicrophone(_) => "Source has no audio".into(),
        AngleError::UnknownAngle(number) => format!("No camera {number}"),
        AngleError::AmbiguousAngle(name) => format!("Multiple cameras named {name}"),
        AngleError::AlreadyShowing(name) => format!("{name} is already showing"),
        AngleError::Gap { name, .. } => format!("{name} has no picture here"),
        AngleError::ShotNotCovered { name, .. } => {
            format!("{name} does not cover the whole shot")
        }
        AngleError::NoShot(_) => "No shot here".into(),
        AngleError::TrackOccupied(_) => "Camera track is occupied".into(),
        AngleError::PlaysItsOwnSound => "Shot plays its own sound".into(),
        AngleError::InsideTransition(_) => "Cut is inside a transition".into(),
        AngleError::FrameRate(name) => format!("{name} does not match this shot's frame grid"),
        AngleError::NotApplicable(message) => message,
    }
}

fn same_offsets(existing: &SyncGroup, planned: &[(&MediaAsset, i64)]) -> bool {
    if existing.members.len() != planned.len() {
        return false;
    }
    let mut origin: Option<i128> = None;
    for &(asset, sync_in) in planned {
        let Some(member) = existing.members.iter().find(|m| m.asset == asset.id) else {
            return false;
        };
        let value = i128::from(member.offset.0) + i128::from(sync_in);
        if *origin.get_or_insert(value) != value {
            return false;
        }
    }
    true
}

impl Timeline {
    pub fn append_cameras(
        &mut self,
        sources: &[(usize, TimeCode)],
        picture: usize,
        sound: usize,
    ) -> Result<(), String> {
        let doc = self.editable()?;
        if sources.len() < 2 {
            return Err("Select at least 2 sources".into());
        }
        let sync_fps = crate::timeline::sync_rate(doc);
        let mut chosen = HashSet::with_capacity(sources.len());
        let mut planned = Vec::with_capacity(sources.len());
        let mut cameras = 0usize;
        let mut picture_id = None;
        let mut sound_id = None;
        let mut anchor = None;
        for &(index, mark) in sources {
            let asset = doc.media_pool.get(index).ok_or("Missing source")?;
            if !chosen.insert(asset.id) {
                return Err("Duplicate source".into());
            }
            if !is_camera(asset.kind) && asset.kind != MediaKind::Audio {
                return Err("Unsupported source type".into());
            }
            if asset.duration <= TimeCode::ZERO {
                return Err("Source has no frames".into());
            }
            if mark < TimeCode::ZERO || mark >= asset.duration {
                return Err("Source In is outside clip".into());
            }
            if is_camera(asset.kind) {
                cameras += 1;
            }
            let sync_in = map_frames(mark, asset.fps, sync_fps)
                .map_err(|e| e.to_string())?
                .0;
            if index == picture {
                picture_id = Some(asset.id);
            }
            if index == sound {
                sound_id = Some(asset.id);
                anchor = Some(sync_in);
            }
            planned.push((asset, sync_in));
        }
        if cameras < 2 {
            return Err("Select at least 2 cameras".into());
        }
        let picture_asset = doc
            .media_pool
            .get(picture)
            .ok_or("Missing picture source")?;
        let picture_id = picture_id.ok_or("Picture must be selected")?;
        if !is_camera(picture_asset.kind) {
            return Err("Choose a camera for picture".into());
        }
        let sound_asset = doc.media_pool.get(sound).ok_or("Missing sound source")?;
        let sound_id = sound_id.ok_or("Sound must be selected")?;
        if !sound_asset.kind.supports(TrackKind::Audio) {
            return Err("Choose a sound source".into());
        }
        let anchor = anchor.ok_or("Sound must be selected")?;

        let overlapping: Vec<&SyncGroup> = doc
            .catalog
            .sync_groups
            .iter()
            .filter(|group| group.members.iter().any(|m| chosen.contains(&m.asset)))
            .collect();
        let mut working = doc.clone();
        let mut operations = Vec::new();
        let group_id = if overlapping.is_empty() {
            let id = doc
                .catalog
                .sync_groups
                .iter()
                .map(|group| group.id.0)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .map(SyncGroupId)
                .ok_or("No sync group IDs left")?;
            let members = planned
                .iter()
                .enumerate()
                .map(|(i, &(asset, sync_in))| {
                    let offset = anchor.checked_sub(sync_in).ok_or("Sync offset overflow")?;
                    let name = asset.name.trim();
                    let angle_name = if name.is_empty() {
                        format!("Angle {}", i + 1)
                    } else {
                        name.to_owned()
                    };
                    Ok(SyncGroupMember {
                        asset: asset.id,
                        offset: TimeCode(offset),
                        angle_name,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let upsert = Operation::UpsertSyncGroup {
                sync_group: SyncGroup {
                    id,
                    name: format!("Multicam {}", id.0),
                    members,
                },
            };
            upsert.apply(&mut working).map_err(|e| e.to_string())?;
            operations.push(upsert);
            id
        } else if let [existing] = overlapping.as_slice()
            && same_offsets(existing, &planned)
        {
            existing.id
        } else {
            return Err("Source belongs to another sync group".into());
        };

        let existing_clips: HashSet<ClipId> = working
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .map(|clip| clip.id)
            .collect();
        let at = working.duration;
        let placed =
            place_synced_set(&working, group_id, picture_id, sound_id, at).map_err(angle_error)?;
        apply_batch(&mut working, &placed).map_err(cut::batch_error)?;
        let opening = working
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
            .find(|clip| !existing_clips.contains(&clip.id) && clip.asset == picture_id)
            .map(|clip| clip.id)
            .ok_or("Missing opening picture")?;
        operations.extend(placed);
        self.apply(operations, NextSelection::Single(opening))
    }

    pub fn live_cut(
        &mut self,
        shown: TimeCode,
        now: TimeCode,
        number: usize,
    ) -> Result<(), String> {
        let doc = self.editable()?;
        let target = |at| {
            let set = angles_at(doc, at)?;
            let angle = set.angles.iter().find(|angle| angle.number == number)?;
            Some((set.group, set.track, angle.asset, angle.covers.start))
        };
        if now < shown || now >= doc.duration || target(shown) != target(now) {
            return Err("Camera set changed".into());
        }
        self.switch_camera(now, number, false)
    }

    pub fn switch_camera(
        &mut self,
        at: TimeCode,
        number: usize,
        whole: bool,
    ) -> Result<(), String> {
        let change = if whole {
            AngleChange::WholeShot
        } else {
            AngleChange::CutHere
        };
        let plan = plan_angle_switch(self.editable()?, at, number, change).map_err(angle_error)?;
        self.apply(plan.operations, NextSelection::Single(plan.clip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::tests::linked;
    use kinewright_core::{
        AssetId, Command, Document, LutAsset, LutAssetId, LutAssetKind, LutAssetSource, Rational,
        Transition, WorkingSpace,
    };
    use kinewright_project::bundle::BundleWriteAdmission;

    pub(super) fn timeline(doc: Document) -> Timeline {
        doc.validate().unwrap();
        Timeline::new(BundleWriteAdmission::new_document(), doc.into())
    }

    pub(super) fn asset(
        id: u64,
        name: &str,
        kind: MediaKind,
        fps: (u32, u32),
        frames: i64,
    ) -> MediaAsset {
        MediaAsset {
            id: AssetId(id),
            name: name.into(),
            path: format!("{name}.mov").into(),
            kind,
            fps: Rational::new(fps.0, fps.1).unwrap(),
            duration: TimeCode(frames),
            ..linked().media_pool.remove(0)
        }
    }

    pub(super) fn equal_rate_rig() -> Document {
        let mut doc = linked();
        doc.media_pool
            .push(asset(2, "Side", MediaKind::Video, (60, 1), 300));
        doc.media_pool
            .push(asset(3, "Recorder", MediaKind::Audio, (60, 1), 480));
        doc.media_pool
            .push(asset(4, "Close", MediaKind::AudioVideo, (30, 1), 150));
        doc
    }

    fn rig() -> Document {
        let mut doc = linked();
        doc.media_pool
            .push(asset(2, "Side", MediaKind::Video, (24, 1), 120));
        doc.media_pool
            .push(asset(3, "Recorder", MediaKind::Audio, (60, 1), 480));
        doc.media_pool
            .push(asset(4, "Still", MediaKind::Image, (60, 1), 1));
        doc.media_pool
            .push(asset(5, "Close", MediaKind::AudioVideo, (30, 1), 160));
        doc
    }

    #[test]
    fn append_syncs_by_source_in_without_trims_and_reuses_matching_set() {
        let base = rig();
        let mut t = timeline(base.clone());
        t.append_cameras(
            &[(0, TimeCode(20)), (1, TimeCode(12)), (2, TimeCode(60))],
            1,
            2,
        )
        .unwrap();

        let after_first = t.document().clone();
        assert_eq!(after_first.catalog.sync_groups.len(), 1);
        let group = &after_first.catalog.sync_groups[0];
        assert_eq!(
            group
                .members
                .iter()
                .map(|m| (m.asset, m.offset))
                .collect::<Vec<_>>(),
            vec![
                (AssetId(1), TimeCode(20)),
                (AssetId(2), TimeCode(30)),
                (AssetId(3), TimeCode(0)),
            ]
        );
        assert_eq!(after_first.tracks[0].clips[0], base.tracks[0].clips[0]);
        assert_eq!(after_first.tracks[1].clips[0], base.tracks[1].clips[0]);
        let picture = &after_first.tracks[0].clips[1];
        let sound = &after_first.tracks[1].clips[1];
        assert_eq!(picture.asset, AssetId(2));
        assert_eq!(picture.timeline_start, TimeCode(100));
        assert_eq!(picture.source_range, TimeCode::ZERO..TimeCode(120));
        assert!(!picture.picture_only && picture.link.is_none());
        assert_eq!(sound.asset, AssetId(3));
        assert_eq!(sound.timeline_start, TimeCode(70));
        assert_eq!(sound.source_range, TimeCode::ZERO..TimeCode(480));
        assert!(sound.link.is_none());
        assert_eq!(t.inspected(), Some(picture.id));
        assert_eq!(after_first.duration, TimeCode(550));

        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document().as_ref(), &base);
        assert_eq!(t.selected(), 0);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &after_first);

        t.append_cameras(
            &[(1, TimeCode(24)), (2, TimeCode(90)), (0, TimeCode(35))],
            0,
            0,
        )
        .unwrap();
        let after_second = t.document();
        assert_eq!(after_second.catalog.sync_groups.len(), 1);
        assert_eq!(after_second.tracks[0].clips.len(), 3);
        assert_eq!(after_second.tracks[1].clips.len(), 3);
        let second_pic = &after_second.tracks[0].clips[2];
        let second_snd = &after_second.tracks[1].clips[2];
        assert_eq!(second_pic.asset, AssetId(1));
        assert_eq!(second_snd.asset, AssetId(1));
        assert_eq!(second_pic.timeline_start, TimeCode(550));
        assert_eq!(second_snd.timeline_start, TimeCode(550));
        assert_eq!(second_pic.source_range, TimeCode::ZERO..TimeCode(200));
        assert_eq!(second_snd.source_range, TimeCode::ZERO..TimeCode(200));
        assert!(second_pic.picture_only && second_pic.link.is_none());
        assert!(second_snd.link.is_none());
        assert_eq!(t.inspected(), Some(second_pic.id));
        assert_eq!(after_second.duration, TimeCode(950));

        let mut empty = Document {
            fps: Rational::new(60, 1).unwrap(),
            media_pool: vec![
                asset(1, "A", MediaKind::AudioVideo, (30, 1), 120),
                asset(2, "B", MediaKind::AudioVideo, (30, 1), 120),
            ],
            ..Document::default()
        };
        empty.duration = TimeCode::ZERO;
        let mut fresh = timeline(empty);
        fresh
            .append_cameras(&[(0, TimeCode(10)), (1, TimeCode(25))], 0, 0)
            .unwrap();
        let doc = fresh.document();
        assert_eq!(doc.tracks.len(), 2);
        let opening = &doc.tracks[0].clips[0];
        let audio = &doc.tracks[1].clips[0];
        assert_eq!(opening.timeline_start, TimeCode::ZERO);
        assert_eq!(audio.timeline_start, TimeCode::ZERO);
        assert!(opening.picture_only && opening.link.is_none() && audio.link.is_none());
        assert_eq!(fresh.inspected(), Some(opening.id));
    }

    #[test]
    fn live_switch_uses_the_audio_clock_and_refuses_a_different_take() {
        let mut t = timeline(rig());
        let sources = [(0, TimeCode::ZERO), (4, TimeCode::ZERO)];
        t.append_cameras(&sources, 0, 0).unwrap();
        let first = t.document().duration;
        t.append_cameras(&sources, 0, 0).unwrap();
        let before = t.document().clone();
        assert!(t.live_cut(TimeCode(first.0 - 2), first, 2).is_err());
        assert!(t.live_cut(first, TimeCode(80), 2).is_err());
        assert!(t.live_cut(first, before.duration, 2).is_err());
        assert_eq!(t.document(), &before);
        t.live_cut(TimeCode(80), TimeCode(86), 2).unwrap();
        let doc = t.document();
        assert_eq!(doc.duration, before.duration);
        assert_eq!(doc.tracks[1], before.tracks[1]);
        let shot = doc.clip(t.inspected().unwrap()).unwrap();
        assert_eq!(shot.timeline_start, TimeCode(86));
        assert_eq!(shot.asset, AssetId(5));
        assert!(shot.picture_only);
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &before);
    }

    #[test]
    fn switch_camera_cuts_replaces_whole_shot_preserves_sound_and_undoes() {
        let mut t = timeline(rig());
        t.append_cameras(
            &[
                (0, TimeCode(20)),
                (1, TimeCode(12)),
                (4, TimeCode(0)),
                (2, TimeCode(60)),
            ],
            1,
            2,
        )
        .unwrap();
        let initial = t.document().clone();
        let sound_track = initial.tracks[1].clone();

        t.switch_camera(TimeCode(130), 1, false).unwrap();
        let cut_doc = t.document().clone();
        assert_eq!(cut_doc.tracks[1], sound_track);
        assert_eq!(cut_doc.tracks[0].clips.len(), 3);
        let left = &cut_doc.tracks[0].clips[1];
        let right = &cut_doc.tracks[0].clips[2];
        assert_eq!(left.asset, AssetId(2));
        assert_eq!(left.timeline_start, TimeCode(100));
        assert_eq!(left.source_range, TimeCode::ZERO..TimeCode(12));
        assert_eq!(right.asset, AssetId(1));
        assert_eq!(right.timeline_start, TimeCode(130));
        assert_eq!(right.source_range, TimeCode(20)..TimeCode(155));
        assert_eq!(t.inspected(), Some(right.id));

        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &initial);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &cut_doc);

        t.switch_camera(TimeCode(200), 3, true).unwrap();
        let whole_doc = t.document().clone();
        assert_eq!(whole_doc.tracks[1], sound_track);
        assert_eq!(whole_doc.tracks[0].clips.len(), 3);
        let replaced = &whole_doc.tracks[0].clips[2];
        assert_eq!(replaced.asset, AssetId(5));
        assert_eq!(replaced.timeline_start, TimeCode(130));
        assert_eq!(replaced.source_range, TimeCode::ZERO..TimeCode(135));
        assert_eq!(t.inspected(), Some(replaced.id));

        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &cut_doc);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &whole_doc);

        assert_eq!(
            t.switch_camera(TimeCode(90), 1, true).unwrap_err(),
            "No shot here"
        );
        t.switch_camera(TimeCode(90), 1, false).unwrap();
        let filled = t.document().clone();
        assert_eq!(filled.tracks[1], sound_track);
        let fill = &filled.tracks[0].clips[1];
        assert_eq!(fill.asset, AssetId(1));
        assert_eq!(fill.timeline_start, TimeCode(90));
        assert_eq!(fill.source_range, TimeCode::ZERO..TimeCode(5));
        assert_eq!(t.inspected(), Some(fill.id));

        for (at, number, whole, expected) in [
            (TimeCode(-1), 1, false, "No synced cameras here"),
            (TimeCode(550), 1, false, "No synced cameras here"),
            (TimeCode(200), 0, false, "No camera 0"),
            (TimeCode(200), 99, false, "No camera 99"),
            (TimeCode(200), 3, false, "Close is already showing"),
            (TimeCode(80), 1, false, "shot has no picture here"),
        ] {
            let err = t.switch_camera(at, number, whole).unwrap_err();
            assert_eq!(err, expected);
            assert_eq!(t.document(), &filled);
        }

        let mut uncovered_tl = timeline(initial.as_ref().clone());
        assert_eq!(
            uncovered_tl
                .switch_camera(TimeCode(130), 3, true)
                .unwrap_err(),
            "Close does not cover the whole shot"
        );

        let mut with_transition = initial.as_ref().clone();
        let opening_id = with_transition.tracks[0].clips[1].id;
        Operation::AddTransition {
            clip: opening_id,
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(20),
            },
        }
        .apply(&mut with_transition)
        .unwrap();
        let mut trans_tl = timeline(with_transition);
        assert_eq!(
            trans_tl.switch_camera(TimeCode(110), 1, false).unwrap_err(),
            "Cut is inside a transition"
        );

        let mut own_sound = cut_doc.as_ref().clone();
        own_sound.tracks[0].clips[2].picture_only = false;
        let mut own_tl = timeline(own_sound);
        assert_eq!(
            own_tl.switch_camera(TimeCode(150), 2, false).unwrap_err(),
            "Shot plays its own sound"
        );
    }

    #[test]
    fn slowing_a_shot_cannot_push_the_next_angle_away_from_its_sound() {
        let mut t = timeline(rig());
        t.append_cameras(
            &[(0, TimeCode(20)), (1, TimeCode(12)), (2, TimeCode(60))],
            1,
            2,
        )
        .unwrap();
        t.switch_camera(TimeCode(130), 1, false).unwrap();
        t.select(2);
        let before = t.document().clone();
        assert_eq!(
            t.change_speed(crate::timeline::SpeedEdit::Constant(50))
                .unwrap_err(),
            "Speed change would move synced clips apart"
        );
        assert_eq!(t.document(), &before);
    }

    #[test]
    fn append_and_switch_respect_locks_external_assets_and_validation() {
        let mut t = timeline(rig());
        t.append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
            .unwrap();
        let placed = t.document().clone();
        t.execute(Command::Undo).unwrap();
        t.toggle_lock(0).unwrap();
        assert_eq!(
            t.append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .unwrap_err(),
            "Track is locked"
        );
        assert!(!t.dirty() && t.can_redo() && t.selected() == 0);
        t.toggle_lock(0).unwrap();
        t.toggle_lock(1).unwrap();
        assert_eq!(
            t.append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .unwrap_err(),
            "Track is locked"
        );
        assert!(!t.dirty() && t.can_redo());
        t.toggle_lock(1).unwrap();
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &placed);

        t.toggle_lock(0).unwrap();
        assert_eq!(
            t.switch_camera(TimeCode(100), 2, false).unwrap_err(),
            "Track is locked"
        );
        assert_eq!(t.document(), &placed);
        t.toggle_lock(0).unwrap();
        t.toggle_lock(1).unwrap();
        t.switch_camera(TimeCode(100), 2, false).unwrap();
        assert_eq!(t.document().tracks[1], placed.tracks[1]);

        let mut external = rig();
        external.lut_assets.push(LutAsset {
            id: LutAssetId(1),
            sha256: "a".repeat(64),
            title: "Look".into(),
            kind: LutAssetKind::Cube3d,
            size: 33,
            byte_len: 100,
            domain_min_millionths: [0; 3],
            domain_max_millionths: [1_000_000; 3],
            source: LutAssetSource::Builtin {
                name: "look".into(),
            },
            authored_space: WorkingSpace::Sdr709,
        });
        let mut ext_tl = timeline(external);
        assert!(
            ext_tl
                .append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .is_err()
        );
        assert!(ext_tl.switch_camera(TimeCode(10), 2, false).is_err());

        let mut bad = timeline(rig());
        bad.select(1);
        let original = bad.document().clone();
        for (sources, pic, snd) in [
            (&[][..], 0, 0),
            (&[(0, TimeCode::ZERO)][..], 0, 0),
            (&[(0, TimeCode::ZERO), (2, TimeCode::ZERO)][..], 0, 2),
            (&[(0, TimeCode::ZERO), (0, TimeCode::ZERO)][..], 0, 0),
            (&[(0, TimeCode::ZERO), (9, TimeCode::ZERO)][..], 0, 0),
            (&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)][..], 9, 0),
            (&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)][..], 0, 9),
            (&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)][..], 4, 0),
            (&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)][..], 0, 4),
            (
                &[
                    (0, TimeCode::ZERO),
                    (1, TimeCode::ZERO),
                    (2, TimeCode::ZERO),
                ][..],
                2,
                2,
            ),
            (&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)][..], 1, 1),
            (&[(0, TimeCode::ZERO), (3, TimeCode::ZERO)][..], 0, 0),
            (&[(0, TimeCode(-1)), (1, TimeCode::ZERO)][..], 0, 0),
            (&[(0, TimeCode(200)), (1, TimeCode::ZERO)][..], 0, 0),
        ] {
            assert!(bad.append_cameras(sources, pic, snd).is_err());
            assert_eq!(bad.document(), &original);
            assert_eq!(bad.selected(), 1);
            assert!(!bad.can_undo());
        }

        let mut zero_dur = rig();
        zero_dur.media_pool[1].duration = TimeCode::ZERO;
        let mut zero_tl = Timeline::new(BundleWriteAdmission::new_document(), zero_dur.into());
        assert!(
            zero_tl
                .append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .is_err()
        );

        let mut far = rig();
        far.media_pool[0].duration = TimeCode(10_000_000);
        let mut far_tl = timeline(far);
        assert!(
            far_tl
                .append_cameras(&[(0, TimeCode(5_000_000)), (1, TimeCode::ZERO)], 0, 0)
                .unwrap_err()
                .contains("more than a day")
        );

        let mut grouped = timeline(rig());
        grouped
            .append_cameras(&[(0, TimeCode(10)), (1, TimeCode(0))], 0, 0)
            .unwrap();
        let before = grouped.document().clone();
        assert_eq!(
            grouped
                .append_cameras(&[(0, TimeCode(11)), (1, TimeCode(0))], 0, 0)
                .unwrap_err(),
            "Source belongs to another sync group"
        );
        assert_eq!(
            grouped
                .append_cameras(
                    &[(0, TimeCode(10)), (1, TimeCode(0)), (2, TimeCode::ZERO),],
                    0,
                    2
                )
                .unwrap_err(),
            "Source belongs to another sync group"
        );
        assert_eq!(grouped.document(), &before);

        let mut two_groups = rig();
        two_groups.catalog.sync_groups = vec![
            SyncGroup {
                id: SyncGroupId(1),
                name: "G1".into(),
                members: vec![
                    SyncGroupMember {
                        asset: AssetId(1),
                        offset: TimeCode::ZERO,
                        angle_name: "shot".into(),
                    },
                    SyncGroupMember {
                        asset: AssetId(2),
                        offset: TimeCode::ZERO,
                        angle_name: "Side".into(),
                    },
                ],
            },
            SyncGroup {
                id: SyncGroupId(2),
                name: "G2".into(),
                members: vec![
                    SyncGroupMember {
                        asset: AssetId(1),
                        offset: TimeCode::ZERO,
                        angle_name: "shot".into(),
                    },
                    SyncGroupMember {
                        asset: AssetId(5),
                        offset: TimeCode::ZERO,
                        angle_name: "Close".into(),
                    },
                ],
            },
        ];
        let mut ambig = timeline(two_groups);
        assert_eq!(
            ambig
                .append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .unwrap_err(),
            "Source belongs to another sync group"
        );

        let mut exhausted = rig();
        exhausted.catalog.sync_groups = vec![SyncGroup {
            id: SyncGroupId(u64::MAX),
            name: "Max".into(),
            members: vec![
                SyncGroupMember {
                    asset: AssetId(3),
                    offset: TimeCode::ZERO,
                    angle_name: "Recorder".into(),
                },
                SyncGroupMember {
                    asset: AssetId(5),
                    offset: TimeCode::ZERO,
                    angle_name: "Close".into(),
                },
            ],
        }];
        let mut max_tl = timeline(exhausted);
        assert_eq!(
            max_tl
                .append_cameras(&[(0, TimeCode::ZERO), (1, TimeCode::ZERO)], 0, 0)
                .unwrap_err(),
            "No sync group IDs left"
        );
    }
}
