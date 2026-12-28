use std::path::PathBuf;

use super::*;
use crate::{Effect, EffectId, MediaCatalog, Transition, apply_batch, qa_document};

const WIDE: AssetId = AssetId(1);
const CLOSE: AssetId = AssetId(2);
const GUEST: AssetId = AssetId(3);
const RECORDER: AssetId = AssetId(4);
const GROUP: SyncGroupId = SyncGroupId(1);

fn rate(numerator: u32, denominator: u32) -> Rational {
    Rational::new(numerator, denominator).unwrap()
}

fn asset(id: AssetId, kind: MediaKind, fps: Rational, duration: i64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id,
        path: PathBuf::from(format!("camera-{id}.mp4")),
        name: format!("Camera {id}"),
        duration: TimeCode(duration),
        fps,
        kind,
        resolution: Some((1_280, 720)),
        source_fingerprint: crate::MediaSourceFingerprint::default(),
        color_description: crate::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// Three cameras and a recorder. The members are (rate, frames, offset).
fn synced(project: Rational, cameras: [(Rational, i64, i64); 3]) -> Document {
    let ids = [(WIDE, "Wide"), (CLOSE, "Close"), (GUEST, "Guest")];
    let mut media_pool = vec![asset(RECORDER, MediaKind::Audio, project, 1_800)];
    let mut members = vec![SyncGroupMember {
        asset: RECORDER,
        offset: TimeCode::ZERO,
        angle_name: "Recorder".into(),
    }];
    for ((id, name), (fps, frames, offset)) in ids.into_iter().zip(cameras) {
        media_pool.push(asset(id, MediaKind::AudioVideo, fps, frames));
        members.push(SyncGroupMember {
            asset: id,
            offset: TimeCode(offset),
            angle_name: name.into(),
        });
    }
    Document {
        fps: project,
        resolution: (1_280, 720),
        media_pool,
        catalog: MediaCatalog {
            sync_groups: vec![SyncGroup {
                id: GROUP,
                name: "Interview".into(),
                members,
            }],
            ..MediaCatalog::default()
        },
        ..Document::default()
    }
}

fn placed(mut document: Document, sound: AssetId) -> Document {
    let operations = place_synced_set(&document, GROUP, WIDE, sound, TimeCode::ZERO).unwrap();
    apply_batch(&mut document, &operations).unwrap();
    document
}

fn same_rate() -> Document {
    let fps = rate(30, 1);
    placed(
        synced(fps, [(fps, 1_800, 0), (fps, 900, 300), (fps, 2_000, -12)]),
        RECORDER,
    )
}

fn switch(document: &mut Document, at: i64, number: usize, change: AngleChange) -> AngleSwitch {
    let plan = plan_angle_switch(document, TimeCode(at), number, change).unwrap();
    apply_batch(document, &plan.operations).unwrap();
    plan
}

fn pictures(document: &Document) -> Vec<Clip> {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| track.clips.clone())
        .collect()
}

fn sounds(document: &Document) -> Vec<Clip> {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .flat_map(|track| track.clips.clone())
        .collect()
}

/// Check every frame of every picture against the sound: the frame drawn may
/// be at most `slack` source frames from the one that was being recorded.
fn assert_in_sync(document: &Document, origin: i64, slack: i64) {
    let group = &document.catalog.sync_groups[0];
    for clip in pictures(document) {
        let asset = document.asset(clip.asset).unwrap();
        let offset = member(group, clip.asset).unwrap().offset.0;
        for local in 0..document.clip_duration(&clip).unwrap().0 {
            let floor = |frames| {
                map_frames_with_rounding(
                    TimeCode(frames),
                    document.fps,
                    asset.fps,
                    FrameRounding::Floor,
                )
                .unwrap()
                .0
            };
            let drawn = clip.source_range.start.0 + floor(local);
            let recorded = floor(clip.timeline_start.0 + local - origin - offset);
            assert!(
                (drawn - recorded).abs() <= slack,
                "clip {} frame {local} draws {drawn}, not {recorded}",
                clip.id
            );
            assert!(drawn < clip.source_range.end.0);
        }
    }
}

#[test]
fn picture_timing_measures_a_slip_against_one_shared_camera_clock() {
    let fps = rate(24, 1);
    let mut doc = synced(fps, [(fps, 900, 0), (fps, 900, 40), (fps, 900, -5)]);
    let shot = |asset, start, at| Clip {
        asset,
        ..Clip::showing(
            ClipId(asset.0),
            crate::ClipContent::Media,
            TimeCode(start)..TimeCode(start + 120),
            TimeCode(at),
        )
    };
    let wide = shot(WIDE, 300, 0);
    for (source, step) in [(370, 10), (380, 0), (381, -1)] {
        let close = shot(CLOSE, source, 120);
        assert_eq!(
            picture_timing(&doc, &wide, &close),
            PictureTiming::Measured {
                step_back_frames: step,
                sync_group: Some(GROUP),
                rate_conversion: false,
            }
        );
    }
    let guest = shot(GUEST, 425, 120);
    let mut other = doc.catalog.sync_groups[0].clone();
    other.id = SyncGroupId(2);
    doc.catalog.sync_groups.push(other);
    assert_eq!(
        picture_timing(&doc, &wide, &guest),
        PictureTiming::MultipleGroups
    );
    doc.catalog.sync_groups.clear();
    assert_eq!(
        picture_timing(&doc, &wide, &guest),
        PictureTiming::NoSharedGroup
    );
}

#[test]
fn picture_timing_reports_rounded_sync_offsets_in_an_open_shot() {
    let fps = rate(30, 1);
    let mut doc = synced(rate(24, 1), [(fps, 900, 0), (fps, 900, 1), (fps, 900, -5)]);
    let shot = crate::CompositeId(1);
    Operation::AddComposite {
        composite: shot,
        name: "Interview".into(),
    }
    .apply(&mut doc)
    .unwrap();
    doc.composites[0].fps = fps;
    let mut opened = placed(doc.opened_at(shot).unwrap(), RECORDER);
    switch(&mut opened, 120, 2, AngleChange::CutHere);
    let shots = pictures(&opened);
    // The cameras and the shot all run at 30 fps. Only the saved offset
    // uses the main timeline's 24 fps, so 1.25 frames rounds to one.
    assert_eq!(shots[1].source_range.start, TimeCode(119));
    assert_eq!(
        picture_timing(&opened, &shots[0], &shots[1]),
        PictureTiming::Measured {
            step_back_frames: 0,
            sync_group: Some(GROUP),
            rate_conversion: true,
        }
    );
}

#[test]
fn picture_timing_converts_each_in_point_in_its_own_clock() {
    let fps = rate(24, 1);
    let mut doc = same_rate();
    doc.fps = fps;
    let mut left = pictures(&doc)[0].clone();
    left.source_range = TimeCode(100)..TimeCode(250);
    let mut right = left.clone();
    right.timeline_start = TimeCode(120);
    right.source_range = TimeCode(245)..TimeCode(400);
    // 30 fps, five frames back = four in the 24 fps project.
    assert_eq!(
        picture_timing(&doc, &left, &right),
        PictureTiming::Measured {
            step_back_frames: 4,
            sync_group: None,
            rate_conversion: true,
        }
    );
    right.speed_percent = 200;
    assert_eq!(
        picture_timing(&doc, &left, &right),
        PictureTiming::Unavailable
    );
}

#[test]
fn a_placed_set_has_one_picture_and_one_whole_sound() {
    let document = same_rate();
    let picture = &pictures(&document)[0];
    assert_eq!(picture.asset, WIDE);
    assert!(picture.picture_only, "the camera's own sound stays out");
    let sound = &sounds(&document)[0];
    assert_eq!(sound.asset, RECORDER);
    assert_eq!(sound.source_range, TimeCode::ZERO..TimeCode(1_800));
    assert_eq!((picture.link, sound.link), (None, None));
}

#[test]
fn a_set_that_starts_with_the_later_camera_waits_for_it() {
    let fps = rate(30, 1);
    let document = synced(fps, [(fps, 600, 90), (fps, 600, 0), (fps, 600, 0)]);
    let document = placed(document, RECORDER);
    assert_eq!(pictures(&document)[0].timeline_start, TimeCode(90));
    assert_eq!(sounds(&document)[0].timeline_start, TimeCode::ZERO);
}

#[test]
fn the_angles_say_where_each_camera_is_and_which_one_shows() {
    let document = same_rate();
    let here = angles_at(&document, TimeCode(100)).unwrap();
    let seen: Vec<_> = here
        .angles
        .iter()
        .map(|angle| {
            (
                angle.number,
                angle.name.as_str(),
                angle.source_at,
                angle.showing,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (1, "Wide", Some(TimeCode(100)), true),
            (2, "Close", None, false),
            (3, "Guest", Some(TimeCode(112)), false),
        ]
    );
    assert_eq!(here.angles[1].covers, TimeCode(300)..TimeCode(1_200));
    assert_eq!(here.find("close").unwrap().number, 2);
    assert_eq!(here.find("3").unwrap().name, "Guest");
    assert!(angles_at(&document, TimeCode(5_000)).is_none());
}

#[test]
fn a_cut_shows_the_camera_from_here_to_the_next_cut() {
    let mut document = same_rate();
    let before = sounds(&document);
    switch(&mut document, 400, 2, AngleChange::CutHere);
    // Close stops at 1200, so Wide comes back for the rest.
    let shots: Vec<_> = pictures(&document)
        .iter()
        .map(|clip| (clip.asset, clip.timeline_start.0, clip.source_range.start.0))
        .collect();
    assert_eq!(
        shots,
        [(WIDE, 0, 0), (CLOSE, 400, 100), (WIDE, 1_200, 1_200)]
    );
    switch(&mut document, 700, 3, AngleChange::CutHere);
    let shots: Vec<_> = pictures(&document)
        .iter()
        .map(|clip| (clip.asset, clip.timeline_start.0, clip.source_range.start.0))
        .collect();
    assert_eq!(
        shots,
        [
            (WIDE, 0, 0),
            (CLOSE, 400, 100),
            (GUEST, 700, 712),
            (WIDE, 1_200, 1_200)
        ]
    );
    assert_eq!(sounds(&document), before);
    assert_in_sync(&document, 0, 0);
}

#[test]
fn a_whole_shot_changes_camera_without_a_new_cut() {
    let mut document = same_rate();
    switch(&mut document, 400, 3, AngleChange::CutHere);
    switch(&mut document, 1_000, 1, AngleChange::CutHere);
    let count = pictures(&document).len();
    switch(&mut document, 600, 2, AngleChange::WholeShot);
    let shots = pictures(&document);
    assert_eq!(shots.len(), count);
    assert_eq!(shots[1].asset, CLOSE);
    assert_eq!(shots[1].timeline_start, TimeCode(400));
    assert_in_sync(&document, 0, 0);
}

#[test]
fn a_cut_on_a_cut_changes_that_shot_and_leaves_no_sliver() {
    let mut document = same_rate();
    switch(&mut document, 400, 3, AngleChange::CutHere);
    switch(&mut document, 400, 2, AngleChange::CutHere);
    let shots = pictures(&document);
    assert_eq!(shots[1].asset, CLOSE);
    assert_eq!(shots[1].timeline_start, TimeCode(400));
    assert_eq!(shots[2].asset, GUEST, "Guest returns where Close stops");
    assert_in_sync(&document, 0, 0);
}

#[test]
fn ten_switches_between_cameras_of_different_rates_stay_in_sync() {
    let project = rate(30, 1);
    let cameras = [
        (rate(30_000, 1_001), 1_790, 0),
        (rate(25, 1), 1_480, 4),
        (rate(60, 1), 3_600, -7),
    ];
    let mut document = placed(synced(project, cameras), RECORDER);
    let sound = sounds(&document);
    let mut moved = 0;
    for step in 0..10 {
        let asked = 101 + step * 151;
        let number = [2, 3, 1][usize::try_from(step).unwrap() % 3];
        let made = switch(&mut document, asked, number, AngleChange::CutHere);
        assert!(made.start.0.abs_diff(asked) <= 2, "{made:?}");
        moved += i32::from(made.start.0 != asked);
        assert_in_sync(&document, 0, 1);
    }
    assert!(moved < 6, "most cuts land on the frame asked for");
    // Close, cut in last, stops 11 frames before Wide, so Wide ends the edit.
    assert_eq!(pictures(&document).len(), 12);
    assert_eq!(sounds(&document), sound);
    assert!(
        qa_document(&document)
            .issues
            .iter()
            .all(|issue| issue.code != "track_gap")
    );
}

/// A 30 fps camera only has a new frame on every second frame of a 60 fps
/// project. Two of them an odd number of frames apart never share one.
#[test]
fn cameras_that_never_share_a_frame_do_not_drift() {
    let project = rate(60, 1);
    let half = rate(30, 1);
    let cameras = [(half, 900, 0), (half, 900, 1), (half, 900, 3)];
    let mut document = placed(synced(project, cameras), RECORDER);
    for step in 0..40 {
        let number = if step % 2 == 0 { 2 } else { 1 };
        switch(&mut document, 40 + step * 40, number, AngleChange::CutHere);
        assert_in_sync(&document, 0, 1);
    }
}

#[test]
fn a_camera_that_was_not_recording_is_refused() {
    let document = same_rate();
    let refuse = |at, number, change| {
        plan_angle_switch(&document, TimeCode(at), number, change).unwrap_err()
    };
    assert_eq!(
        refuse(100, 2, AngleChange::CutHere),
        AngleError::Gap {
            name: "Close".into(),
            at: TimeCode(100),
            start: TimeCode(300),
            end: TimeCode(1_200),
        }
    );
    assert!(matches!(
        refuse(1_200, 2, AngleChange::CutHere),
        AngleError::Gap { .. }
    ));
    assert!(matches!(
        refuse(400, 2, AngleChange::WholeShot),
        AngleError::ShotNotCovered { .. }
    ));
    assert_eq!(
        refuse(400, 1, AngleChange::CutHere),
        AngleError::AlreadyShowing("Wide".into())
    );
    assert_eq!(
        refuse(400, 9, AngleChange::CutHere),
        AngleError::UnknownAngle("9".into())
    );
}

#[test]
fn a_gap_in_the_pictures_is_filled_from_the_sound() {
    let fps = rate(30, 1);
    let cameras = [(fps, 600, 200), (fps, 900, 0), (fps, 900, 0)];
    let mut document = placed(synced(fps, cameras), RECORDER);
    let here = angles_at(&document, TimeCode(50)).unwrap();
    assert_eq!(here.shot, None);
    assert!(here.angles.iter().all(|angle| !angle.showing));
    assert_eq!(
        plan_angle_switch(&document, TimeCode(50), 2, AngleChange::WholeShot),
        Err(AngleError::NoShot(TimeCode(50)))
    );
    let made = switch(&mut document, 50, 2, AngleChange::CutHere);
    assert_eq!((made.start, made.end), (TimeCode(50), TimeCode(200)));
    let shot = document.clip(made.clip).unwrap();
    assert_eq!(shot.source_range, TimeCode(50)..TimeCode(200));
    assert!(shot.picture_only);
    assert_in_sync(&document, 0, 0);
}

#[test]
fn effects_and_the_transition_into_a_shot_survive_a_switch() {
    let mut document = same_rate();
    let shot = pictures(&document)[0].id;
    let mut grade = Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(9),
        name: "transform".into(),
        parameters: std::collections::BTreeMap::new(),
        keyframes: std::collections::BTreeMap::new(),
    };
    grade.keyframes.insert(
        "scale_percent".into(),
        crate::AutomationCurve {
            motion: None,
            keyframes: vec![
                crate::Keyframe {
                    at: TimeCode(390),
                    value: 100,
                    interpolation: crate::KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
                crate::Keyframe {
                    at: TimeCode(500),
                    value: 150,
                    interpolation: crate::KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            ],
        },
    );
    apply_batch(
        &mut document,
        &[
            Operation::AddEffect {
                clip: shot,
                effect: grade,
            },
            Operation::AddTransition {
                clip: shot,
                transition: Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(20),
                },
            },
        ],
    )
    .unwrap();
    assert_eq!(
        plan_angle_switch(&document, TimeCode(10), 3, AngleChange::CutHere),
        Err(AngleError::InsideTransition(TimeCode(10)))
    );
    let made = switch(&mut document, 400, 3, AngleChange::CutHere);
    assert!(made.notes.is_empty());
    let shots = pictures(&document);
    assert!(shots[0].transition_in.is_some());
    assert!(shots[1].transition_in.is_none());
    let keys = &shots[1].effects[0].keyframes["scale_percent"].keyframes;
    assert_eq!(keys.last().unwrap().at, TimeCode(100), "rebased to the cut");
    switch(&mut document, 200, 3, AngleChange::WholeShot);
    assert!(pictures(&document)[0].transition_in.is_some());
}

#[test]
fn a_linked_picture_lets_go_of_its_sound_before_it_is_cut() {
    let fps = rate(30, 1);
    let mut document = synced(fps, [(fps, 900, 0), (fps, 900, 0), (fps, 900, 0)]);
    let tracks = place_synced_set(&document, GROUP, WIDE, WIDE, TimeCode::ZERO).unwrap();
    apply_batch(&mut document, &tracks).unwrap();
    let clips = vec![pictures(&document)[0].id, sounds(&document)[0].id];
    Operation::LinkClips { clips }.apply(&mut document).unwrap();
    let made = switch(&mut document, 300, 2, AngleChange::CutHere);
    assert!(made.notes[0].contains("unlinked from its sound"));
    assert!(pictures(&document).iter().all(|clip| clip.link.is_none()));
    assert_eq!(sounds(&document).len(), 1);
}

#[test]
fn a_shot_that_plays_its_own_sound_is_left_alone() {
    let fps = rate(30, 1);
    let mut document = synced(fps, [(fps, 900, 0), (fps, 900, 0), (fps, 900, 0)]);
    let track = TrackId(1);
    apply_batch(
        &mut document,
        &[
            Operation::AddTrack {
                track: Track {
                    id: track,
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            },
            Operation::AddClip {
                track,
                asset: WIDE,
                at: TimeCode::ZERO,
                source: TimeCode::ZERO..TimeCode(900),
            },
        ],
    )
    .unwrap();
    let plan =
        |document: &Document| plan_angle_switch(document, TimeCode(300), 2, AngleChange::CutHere);
    assert_eq!(plan(&document), Err(AngleError::PlaysItsOwnSound));
    Operation::SetTrackMix {
        track,
        gain_tenth_db: 0,
        pan_percent: 0,
        mute: true,
        solo: false,
    }
    .apply(&mut document)
    .unwrap();
    assert!(
        plan(&document).is_ok(),
        "a muted track changes nothing heard"
    );
}

#[test]
fn the_cuts_roll_like_any_others() {
    let mut document = same_rate();
    switch(&mut document, 400, 3, AngleChange::CutHere);
    let shots = pictures(&document);
    Operation::RollEdit {
        left_clip: shots[0].id,
        right_clip: shots[1].id,
        to: TimeCode(350),
    }
    .apply(&mut document)
    .unwrap();
    assert_eq!(pictures(&document)[1].timeline_start, TimeCode(350));
    assert_in_sync(&document, 0, 0);
}

#[test]
fn a_list_of_cuts_is_one_plan_against_one_state() {
    let document = same_rate();
    let cut = |at, angle: &str| AngleCut {
        at: TimeCode(at),
        angle: angle.into(),
        change: AngleChange::CutHere,
    };
    let plan = plan_angle_cuts(
        &document,
        &[
            cut(400, "Close"),
            cut(500, "Close"),
            cut(600, "guest"),
            cut(700, "1"),
        ],
    )
    .unwrap();
    assert_eq!(plan.already_showing, [1]);
    assert_eq!(plan.switches.len(), 3);
    let mut applied = document.clone();
    apply_batch(&mut applied, &plan.operations).unwrap();
    let shots: Vec<_> = pictures(&applied)
        .iter()
        .map(|clip| (clip.asset, clip.timeline_start.0))
        .collect();
    assert_eq!(
        shots,
        [
            (WIDE, 0),
            (CLOSE, 400),
            (GUEST, 600),
            (WIDE, 700),
            (WIDE, 1_200)
        ]
    );
    let refused = plan_angle_cuts(&document, &[cut(400, "Close"), cut(1_500, "Close")]);
    assert!(matches!(refused, Err((1, AngleError::Gap { .. }))));
}

/// A shot slipped well away from the sound was moved on purpose. A switch keeps
/// the moment the person is looking at.
#[test]
fn a_shot_slipped_on_purpose_keeps_its_own_time() {
    let mut document = same_rate();
    switch(&mut document, 400, 3, AngleChange::CutHere);
    let shot = pictures(&document)[1].id;
    let start = document.clip(shot).unwrap().source_range.start.0;
    Operation::TrimClip {
        clip: shot,
        new_source: TimeCode(start)..TimeCode(start + 500),
    }
    .apply(&mut document)
    .unwrap();
    Operation::SlipClip {
        clip: shot,
        new_source_in: TimeCode(start + 90),
    }
    .apply(&mut document)
    .unwrap();
    let here = angles_at(&document, TimeCode(500)).unwrap();
    assert_eq!(here.angles[0].source_at, Some(TimeCode(590)));
}

/// Offsets are saved in the project's frames. A shot can run at another rate.
#[test]
fn a_set_keeps_its_offsets_inside_a_composite_shot_at_another_rate() {
    let fps = rate(30, 1);
    let mut document = synced(fps, [(fps, 1_800, 0), (fps, 900, 300), (fps, 2_000, -12)]);
    let shot = crate::CompositeId(1);
    Operation::AddComposite {
        composite: shot,
        name: "Interview".into(),
    }
    .apply(&mut document)
    .unwrap();
    let held = document.composites.iter_mut().find(|held| held.id == shot);
    held.unwrap().fps = rate(60, 1);
    let opened = placed(document.opened_at(shot).unwrap(), RECORDER);
    assert_eq!(opened.fps, rate(60, 1));
    let here = angles_at(&opened, TimeCode(700)).unwrap();
    let covers: Vec<_> = here
        .angles
        .iter()
        .map(|angle| (angle.covers.start.0, angle.covers.end.0))
        .collect();
    assert_eq!(covers, [(0, 3_600), (600, 2_400), (-24, 3_976)]);
    assert_eq!(here.angles[1].source_at, Some(TimeCode(50)));
}

#[test]
fn a_camera_with_sound_stays_silent_after_one_without() {
    let fps = rate(30, 1);
    let mut document = synced(fps, [(fps, 900, 0), (fps, 900, 0), (fps, 900, 0)]);
    document.media_pool[1].kind = MediaKind::Video;
    let mut document = placed(document, RECORDER);
    switch(&mut document, 300, 2, AngleChange::CutHere);
    let heard = |document: &Document| {
        pictures(document)
            .iter()
            .filter(|clip| document.clip_plays_media(clip))
            .count()
    };
    assert_eq!(heard(&document), 0, "only the recorder is heard");
    switch(&mut document, 500, 3, AngleChange::CutHere);
    switch(&mut document, 700, 1, AngleChange::CutHere);
    switch(&mut document, 350, 1, AngleChange::WholeShot);
    switch(&mut document, 350, 2, AngleChange::WholeShot);
    assert_eq!(heard(&document), 0);
    assert_eq!(pictures(&document).len(), 4);
}

/// Frame 101 of a 60 fps project falls inside a frame of a 30 fps camera.
#[test]
fn a_cut_at_the_start_of_a_shot_moves_when_the_rates_need_it() {
    let project = rate(60, 1);
    let cameras = [
        (rate(60, 1), 1_800, 0),
        (rate(30, 1), 900, 0),
        (rate(60, 1), 1_800, 0),
    ];
    let mut document = placed(synced(project, cameras), RECORDER);
    switch(&mut document, 101, 3, AngleChange::CutHere);
    let made = switch(&mut document, 101, 2, AngleChange::CutHere);
    assert_eq!(made.start, TimeCode(102));
    assert!(
        made.notes.iter().any(|note| note.contains("1 frame later")),
        "{:?}",
        made.notes
    );
    assert_in_sync(&document, 0, 1);
}

/// A 24 fps shot of a 60 fps project. It cannot be cut on every frame, and the
/// nearest frame that needs no cut can be the shot's own start.
fn film_shot() -> Document {
    let cameras = [
        (rate(24, 1), 720, 0),
        (rate(30, 1), 900, 0),
        (rate(60, 1), 1_800, 0),
    ];
    placed(synced(rate(60, 1), cameras), RECORDER)
}

/// The switch, or `None` where the two cameras share no frame close by. Only
/// the 30 fps camera can lack one.
fn cut_or_no_frame(document: &Document, at: i64, number: usize) -> Option<AngleSwitch> {
    match plan_angle_switch(document, TimeCode(at), number, AngleChange::CutHere) {
        Ok(made) => Some(made),
        Err(error) => {
            assert_eq!(error, AngleError::FrameRate("Close".into()), "at {at}");
            None
        }
    }
}

#[test]
fn a_cut_just_after_a_shots_start_never_takes_the_whole_shot() {
    for number in [2, 3] {
        let mut cuts = 0;
        for at in 1..=12 {
            let mut document = film_shot();
            let Some(made) = cut_or_no_frame(&document, at, number) else {
                continue;
            };
            apply_batch(&mut document, &made.operations).unwrap();
            assert!(made.start.0 > 0, "camera {number} at {at}: {made:?}");
            assert!(made.start.0.abs_diff(at) <= 3, "{made:?}");
            assert_eq!(pictures(&document)[0].asset, WIDE);
            assert_eq!(
                made.notes.iter().any(|note| note.starts_with("Cut ")),
                made.start.0 != at,
                "{made:?}"
            );
            assert_in_sync(&document, 0, 1);
            println!("camera {number} asked {at}, cut {}", made.start);
            cuts += 1;
        }
        assert!(cuts > 0, "camera {number} can be cut to");
    }
}

#[test]
fn a_cut_inside_the_opening_transition_is_refused_at_every_frame() {
    let mut document = film_shot();
    let transition = Operation::AddTransition {
        clip: pictures(&document)[0].id,
        transition: Transition {
            name: "crossfade".into(),
            duration: TimeCode(20),
        },
    };
    transition.apply(&mut document).unwrap();
    for number in [2, 3] {
        for at in 1..20 {
            assert_eq!(
                plan_angle_switch(&document, TimeCode(at), number, AngleChange::CutHere),
                Err(AngleError::InsideTransition(TimeCode(at)))
            );
        }
        // Past its end a cut may move, but not back into it.
        for at in 20..26 {
            if let Some(made) = cut_or_no_frame(&document, at, number) {
                assert!(made.start >= TimeCode(20), "{made:?}");
            }
        }
    }
}

/// The limit is a day of the main timeline, not of the shot that is open.
#[test]
fn the_offset_limit_is_the_same_inside_a_shot_at_another_rate() {
    let shot = crate::CompositeId(1);
    // Thirteen hours at 60 frames a second, and more than a day at 30.
    let far = TimeCode(3_000_000);
    for (main, inner, fits) in [(60, 30, true), (30, 60, false)] {
        let fps = rate(main, 1);
        let mut document = synced(fps, [(fps, 1_800, 0), (fps, 900, 300), (fps, 2_000, -12)]);
        Operation::AddComposite {
            composite: shot,
            name: "Interview".into(),
        }
        .apply(&mut document)
        .unwrap();
        let held = document.composites.iter_mut().find(|held| held.id == shot);
        held.unwrap().fps = rate(inner, 1);
        let mut sync_group = document.catalog.sync_groups[0].clone();
        sync_group.members[2].offset = far;
        let refused = OpError::SyncOffsetTooFar {
            group: GROUP,
            asset: CLOSE,
        };
        let expected = if fits { Ok(()) } else { Err(refused) };
        let mut opened = document.opened_at(shot).unwrap();
        assert_eq!(opened.fps, rate(inner, 1));
        let edit = Operation::UpsertSyncGroup {
            sync_group: sync_group.clone(),
        };
        assert_eq!(edit.apply(&mut opened), expected, "{main}");
        opened.catalog.sync_groups[0] = sync_group;
        assert_eq!(opened.validate(), expected, "{main}");
        let back = opened.opened_at(crate::MAIN_TIMELINE);
        assert_eq!(back.unwrap().validate(), expected, "{main}");
    }
}

/// Such an offset would drop the camera from the strip, or stretch the
/// timeline past what the editor can draw.
#[test]
fn an_offset_of_more_than_a_day_is_refused() {
    for (fps, day) in [
        (rate(30, 1), 2_592_000),
        (rate(30_000, 1_001), 2_589_410),
        (rate(24, 1), 2_073_600),
    ] {
        let document = synced(fps, [(fps, 1_800, 0), (fps, 900, 300), (fps, 2_000, -12)]);
        let moved = |offset| {
            let mut group = document.catalog.sync_groups[0].clone();
            group.members[2].offset = TimeCode(offset);
            group
        };
        for offset in [-day, day] {
            let mut document = document.clone();
            Operation::UpsertSyncGroup {
                sync_group: moved(offset),
            }
            .apply(&mut document)
            .unwrap();
            place_synced_set(&document, GROUP, CLOSE, RECORDER, TimeCode::ZERO).unwrap();
        }
        for offset in [-day - 1, day + 1, 18_000_000_000, i64::MIN, i64::MAX] {
            let refused = OpError::SyncOffsetTooFar {
                group: GROUP,
                asset: CLOSE,
            };
            let mut edited = document.clone();
            let sent = Operation::UpsertSyncGroup {
                sync_group: moved(offset),
            };
            assert_eq!(sent.apply(&mut edited), Err(refused.clone()), "{offset}");
            assert_eq!(edited, document);
            // A saved project is held to the same limit when it is opened.
            edited.catalog.sync_groups[0] = moved(offset);
            assert_eq!(edited.validate(), Err(refused), "{offset}");
        }
    }
}
