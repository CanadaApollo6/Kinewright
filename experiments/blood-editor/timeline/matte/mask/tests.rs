use super::super::tests::{
    KEY, MASK, chroma, curve, effect, effects, mask, showing, timeline_for, with_effects,
};
use super::*;
use crate::cut::tests::linked;
use kinewright_core::{
    ClipContent, ClipId, Command, EffectId, MotionFollower, MotionSample, MotionTarget,
    MotionTrack, SolidColor, Title, TrackMotion, effect_descriptor,
};
use kinewright_project::load_document;

const NONE: [i64; 7] = [0, 50, 50, 60, 60, 0, 0];
const FREEFORM: [i64; 7] = [3, 30, 70, 120, 45, 25, 1];
const ELLIPSE: [i64; 24] = [
    0, -10_000, -5_523, -10_000, 5_523, -10_000, 10_000, 0, 10_000, -5_523, 10_000, 5_523, 0,
    10_000, 5_523, 10_000, -5_523, 10_000, -10_000, 0, -10_000, 5_523, -10_000, -5_523,
];

fn f(frame: i64) -> TimeCode {
    TimeCode(frame)
}

fn state(timeline: &Timeline, at: i64) -> MaskState {
    timeline.mask_at(f(at)).unwrap()
}

fn keys(timeline: &Timeline, name: &str) -> Vec<(i64, i64)> {
    effects(timeline)
        .iter()
        .find(|effect| effect.name == "mask")
        .unwrap()
        .keyframes
        .get(name)
        .map_or(Vec::new(), |curve| {
            curve
                .keyframes
                .iter()
                .map(|key| (key.at.0, key.value))
                .collect()
        })
}

fn keyed(pairs: &[(i64, i64)], interpolation: KeyframeInterpolation) -> AutomationCurve {
    AutomationCurve {
        keyframes: pairs
            .iter()
            .map(|(at, value)| Keyframe {
                at: f(*at),
                value: *value,
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    }
}

fn one_step(timeline: &mut Timeline, edit: impl FnOnce(&mut Timeline)) {
    let before = timeline.document().clone();
    edit(timeline);
    let after = timeline.document().clone();
    after.validate().unwrap();
    assert_ne!(before, after);
    timeline.execute(Command::Undo).unwrap();
    assert_eq!(timeline.document(), &before);
    timeline.execute(Command::Redo).unwrap();
    assert_eq!(timeline.document(), &after);
}

fn unchanged(timeline: &mut Timeline, edit: impl FnOnce(&mut Timeline)) {
    let before = timeline.document().clone();
    let flags = (timeline.dirty(), timeline.can_undo(), timeline.can_redo());
    edit(timeline);
    assert_eq!(timeline.document(), &before);
    assert_eq!(
        (timeline.dirty(), timeline.can_undo(), timeline.can_redo()),
        flags
    );
}

fn refused(timeline: &mut Timeline, at: i64) {
    unchanged(timeline, |t| {
        assert_eq!(t.mask_at(f(at)), None);
        for values in [MASK, [0; 7]] {
            assert!(t.preview_mask(f(at), values, &[]).is_err());
            assert!(t.set_mask(f(at), values, &[]).is_err());
        }
        assert!(t.toggle_mask_key(f(at)).is_err());
        assert!(t.key_mask_shape(f(at)).is_err());
        assert!(t.track_mask(&[(f(at), [20, 30])]).is_err());
    });
}

#[test]
fn static_masks_add_change_and_remove_in_single_steps() {
    let mut t = timeline_for(linked());
    let clean = t.document().clone();
    let neutral = MaskState {
        values: NONE,
        points: vec![],
        position_only: false,
        nearby: vec![],
    };
    assert_eq!(state(&t, 10), neutral);
    assert_eq!(state(&t, 69), neutral);
    unchanged(&mut t, |t| {
        t.set_mask(f(20), [0, -9, 999, -9, 999, -9, 999], &[])
            .unwrap();
        assert!(t.toggle_mask_key(f(20)).is_err());
        assert!(t.track_mask(&[(f(20), [20, 30])]).is_err());
        assert!(t.track_mask(&[]).is_err());
    });
    let preview = t.preview_mask(f(20), MASK, &[]).unwrap();
    assert_eq!(t.document(), &clean);
    one_step(&mut t, |t| t.set_mask(f(20), MASK, &[]).unwrap());
    assert_eq!(t.document(), &preview);
    assert_eq!(effects(&t), [mask(1, MASK)]);
    assert_eq!(t.document().tracks[1], clean.tracks[1]);
    assert_eq!(state(&t, 69).values, MASK);
    unchanged(&mut t, |t| t.set_mask(f(50), MASK, &[]).unwrap());
    one_step(&mut t, |t| {
        t.set_mask(f(50), [1, 30, 70, 1, 45, 25, 0], &[]).unwrap()
    });
    assert_eq!(effects(&t), [mask(1, [1, 30, 70, 1, 45, 25, 0])]);
    unchanged(&mut t, |t| {
        assert!(t.set_mask(f(20), MASK, &ELLIPSE).is_err());
    });
    one_step(&mut t, |t| t.set_mask(f(20), NONE, &[]).unwrap());
    assert_eq!(t.document(), &clean);
}

#[test]
fn keys_snapshot_the_shape_and_the_last_one_leaves_it_in_place() {
    let mut t = with_effects(vec![chroma(4, KEY), mask(7, MASK)]);
    let still = t.document().clone();
    one_step(&mut t, |t| t.toggle_mask_key(f(20)).unwrap());
    assert_eq!(state(&t, 20).nearby, [f(20)]);
    for (name, value) in [
        ("center_x_percent", 30),
        ("center_y_percent", 70),
        ("width_percent", 120),
        ("height_percent", 45),
        ("feather_percent", 25),
    ] {
        assert_eq!(keys(&t, name), [(10, value)]);
    }
    assert_eq!(effects(&t)[1].keyframes.len(), 5);
    one_step(&mut t, |t| t.toggle_mask_key(f(40)).unwrap());
    one_step(&mut t, |t| {
        t.set_mask(f(40), [1, 50, 70, 120, 45, 5, 0], &[]).unwrap()
    });
    assert_eq!(state(&t, 20).values, [1, 30, 70, 120, 45, 25, 0]);
    assert_eq!(state(&t, 30).values, [1, 40, 70, 120, 45, 15, 0]);
    assert_eq!(state(&t, 40).values, [1, 50, 70, 120, 45, 5, 0]);
    one_step(&mut t, |t| {
        t.set_mask(f(30), [1, 40, 70, 90, 45, 15, 0], &[]).unwrap()
    });
    assert_eq!(keys(&t, "center_x_percent"), [(10, 30), (30, 50)]);
    assert_eq!(keys(&t, "width_percent"), [(10, 120), (20, 90), (30, 120)]);
    assert_eq!(state(&t, 60).nearby, [f(40)]);
    assert_eq!(state(&t, 30).nearby, [f(20), f(30), f(40)]);

    one_step(&mut t, |t| t.toggle_mask_key(f(30)).unwrap());
    assert_eq!(state(&t, 30).values, [1, 40, 70, 120, 45, 15, 0]);
    one_step(&mut t, |t| t.toggle_mask_key(f(20)).unwrap());
    one_step(&mut t, |t| t.toggle_mask_key(f(40)).unwrap());
    assert_eq!(
        state(&t, 10),
        MaskState {
            values: [1, 50, 70, 120, 45, 5, 0],
            points: vec![],
            position_only: false,
            nearby: vec![],
        }
    );
    assert!(effects(&t)[1].keyframes.is_empty());
    assert_eq!(effects(&t)[0], still.tracks[0].clips[0].effects[0]);
    t.set_mask(f(10), NONE, &[]).unwrap();
    assert_eq!(effects(&t), [chroma(4, KEY)]);
}

#[test]
fn inserted_keys_keep_the_segment_timing() {
    let mut shape = mask(1, MASK);
    for name in ["center_x_percent", "width_percent"] {
        shape.keyframes.insert(
            name.into(),
            keyed(&[(0, 20), (40, 80)], KeyframeInterpolation::Hold),
        );
    }
    let mut t = with_effects(vec![shape]);
    t.set_mask(f(30), [2, 60, 70, 20, 45, 25, 1], &[]).unwrap();
    assert_eq!(keys(&t, "center_x_percent"), [(0, 20), (20, 60), (40, 80)]);
    assert_eq!(keys(&t, "width_percent"), [(0, 20), (40, 80)]);
    assert_eq!(state(&t, 49).values[1], 60);
    assert_eq!(state(&t, 29).values[1], 20);
}

#[test]
fn a_track_replaces_only_the_frames_it_covers() {
    let mut t = with_effects(vec![mask(1, MASK)]);
    one_step(&mut t, |t| {
        t.track_mask(&[(f(20), [10, 90]), (f(25), [14, 80]), (f(30), [20, 75])])
            .unwrap()
    });
    assert_eq!(keys(&t, "center_x_percent"), [(10, 10), (15, 14), (20, 20)]);
    assert_eq!(keys(&t, "center_y_percent"), [(10, 90), (15, 80), (20, 75)]);
    assert_eq!(state(&t, 25).nearby, [f(20), f(25), f(30)]);
    let mut wide = state(&t, 25).values;
    wide[3] = 77;
    t.set_mask(f(25), wide, &[]).unwrap();
    assert!(keys(&t, "width_percent").is_empty());
    for at in [10, 20, 69] {
        assert_eq!(state(&t, at).values[3], 77);
    }
    one_step(&mut t, |t| {
        t.track_mask(&[(f(23), [50, 50]), (f(26), [60, 40])])
            .unwrap()
    });
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(10, 10), (13, 50), (16, 60), (20, 20)]
    );
    unchanged(&mut t, |t| {
        t.track_mask(&[(f(23), [50, 50]), (f(26), [60, 40])])
            .unwrap();
        for bad in [
            &[(f(23), [50, 50]), (f(23), [60, 40])][..],
            &[(f(26), [50, 50]), (f(23), [60, 40])],
            &[(f(9), [50, 50]), (f(23), [60, 40])],
            &[(f(23), [50, 50]), (f(70), [60, 40])],
            &[(f(23), [50, 50]), (f(26), [60, 101])],
            &[(f(23), [-1, 50])],
        ] {
            assert!(t.track_mask(bad).is_err());
        }
    });

    let mut held = mask(1, MASK);
    held.keyframes.insert(
        "center_x_percent".into(),
        keyed(&[(0, 20), (40, 80)], KeyframeInterpolation::Hold),
    );
    let mut t = with_effects(vec![held]);
    t.track_mask(&[(f(20), [40, 70]), (f(30), [60, 70])])
        .unwrap();
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(0, 20), (10, 40), (20, 60), (40, 80)]
    );
    assert_eq!(state(&t, 19).values[1], 20);
    assert_eq!(state(&t, 25).values[1], 50);
    assert_eq!(state(&t, 49).values[1], 60);
    assert_eq!(state(&t, 50).values[1], 80);
}

#[test]
fn keys_outside_a_trimmed_clip_are_kept_but_not_listed() {
    let mut shape = mask(1, MASK);
    for name in ["center_x_percent", "width_percent"] {
        shape.keyframes.insert(
            name.into(),
            keyed(&[(-20, 10), (80, 90)], KeyframeInterpolation::Linear),
        );
    }
    let trimmed = vec![shape.clone()];
    let mut t = with_effects(trimmed.clone());
    assert_eq!(state(&t, 20).nearby, []);
    assert_eq!(state(&t, 20).values[1], 34);
    let mut values = state(&t, 20).values;
    values[1] = 50;
    t.set_mask(f(20), values, &[]).unwrap();
    assert_eq!(state(&t, 20).nearby, [f(20)]);
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(-20, 10), (10, 50), (80, 90)]
    );
    let mut t = with_effects(trimmed);
    t.track_mask(&[(f(10), [0, 0]), (f(69), [100, 100])])
        .unwrap();
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(-20, 10), (0, 0), (59, 100), (80, 90)]
    );

    shape.keyframes = [(
        "width_percent".into(),
        keyed(&[(-20, 10), (-5, 44)], KeyframeInterpolation::Linear),
    )]
    .into();
    let mut t = with_effects(vec![shape]);
    assert_eq!(state(&t, 30).values[3], 44);
    assert_eq!(state(&t, 30).nearby, []);
    values[3] = 60;
    t.set_mask(f(30), values, &[]).unwrap();
    for at in [10, 30, 69] {
        assert_eq!(state(&t, at).values[3], 60);
    }
}

#[test]
fn unsupported_targets_change_nothing() {
    let mut t = with_effects(vec![mask(1, MASK)]);
    for at in [i64::MIN, 0, 9, 70, i64::MAX] {
        refused(&mut t, at);
    }
    t.select(0);
    refused(&mut t, 20);
    t.select(2);
    refused(&mut t, 20);

    let base = mask(1, MASK);
    let with = |name: &str, curve: AutomationCurve| {
        let mut animated = base.clone();
        animated.keyframes.insert(name.into(), curve);
        animated
    };
    let mut off = base.clone();
    off.enabled = false;
    let mut timed = base.clone();
    timed.enabled_curve = Some(curve(1));
    for setup in [
        vec![base.clone(), mask(2, MASK)],
        vec![off],
        vec![timed],
        vec![effect(1, "mask", &[("window_count", 1)])],
        vec![effect(1, "mask", &[("combine_token", 1)])],
        vec![with("shape_token", curve(1))],
        vec![with("invert", curve(1))],
        vec![with("window_count", curve(1))],
    ] {
        let mut t = with_effects(setup);
        refused(&mut t, 20);
        t.set_chroma(KEY).unwrap();
    }
    refused(
        &mut showing(ClipContent::Title(Title::default()), vec![]),
        20,
    );
    refused(&mut showing(ClipContent::Adjustment, vec![]), 20);
    let mut solid = showing(ClipContent::Solid(SolidColor { r: 1, g: 2, b: 3 }), vec![]);
    solid.set_mask(f(20), MASK, &[]).unwrap();
    solid.toggle_mask_key(f(20)).unwrap();
    assert_eq!(state(&solid, 20).nearby, [f(20)]);
}

#[test]
fn a_mask_linked_to_motion_is_refused() {
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![mask(7, MASK)];
    let sample = |frame| MotionSample {
        frame: f(frame),
        center: [5_000, 5_000],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 10_000,
        held: false,
        pose_carried: false,
        recovered: false,
    };
    doc.motion_tracks.insert(
        "Window".into(),
        MotionTrack {
            timeline: doc.timeline_id(),
            source_clip: None,
            source_signature: "0".repeat(64),
            center: [5_000, 5_000],
            box_size: [1_000, 1_000],
            step_frames: 1,
            corrections: vec![],
            motion: TrackMotion::Position,
            samples: vec![sample(10), sample(11)],
            followers: vec![MotionFollower {
                clip: ClipId(1),
                effect: EffectId(7),
                target: MotionTarget::Mask,
                signature: "0".repeat(64),
            }],
        },
    );
    refused(&mut timeline_for(doc), 20);
}

#[test]
fn locks_stop_every_edit_but_not_reading() {
    let mut t = with_effects(vec![mask(1, MASK)]);
    t.toggle_mask_key(f(20)).unwrap();
    t.track_mask(&[(f(50), [47, 62])]).unwrap();
    t.toggle_mask_key(f(40)).unwrap();
    t.execute(Command::Undo).unwrap();
    t.toggle_lock(0).unwrap();
    let mut moved = MASK;
    moved[1] = 44;
    unchanged(&mut t, |t| {
        assert_eq!(state(t, 20).nearby, [f(20), f(50)]);
        assert!(state(t, 50).position_only);
        assert_eq!(t.key_mask_shape(f(50)).unwrap_err(), "Track is locked");
        for values in [moved, NONE] {
            assert_eq!(
                t.preview_mask(f(20), values, &[]).unwrap_err(),
                "Track is locked"
            );
            assert_eq!(
                t.set_mask(f(20), values, &[]).unwrap_err(),
                "Track is locked"
            );
        }
        for at in [20, 50] {
            assert_eq!(t.toggle_mask_key(f(at)).unwrap_err(), "Track is locked");
            assert_eq!(
                t.track_mask(&[(f(at), [1, 2])]).unwrap_err(),
                "Track is locked"
            );
        }
    });
    t.toggle_lock(0).unwrap();
    t.toggle_lock(1).unwrap();
    t.set_mask(f(20), moved, &[]).unwrap();
}

#[test]
fn paths_start_as_an_ellipse_and_take_any_legal_point_list() {
    let mut t = timeline_for(linked());
    one_step(&mut t, |t| t.set_mask(f(20), FREEFORM, &[]).unwrap());
    assert_eq!(
        state(&t, 20),
        MaskState {
            values: FREEFORM,
            points: ELLIPSE.to_vec(),
            position_only: false,
            nearby: vec![],
        }
    );
    unchanged(&mut t, |t| {
        t.set_mask(f(20), FREEFORM, &ELLIPSE).unwrap();
        for length in [1, 5, 12, 17, 19, 78] {
            assert!(t.set_mask(f(20), FREEFORM, &vec![0; length]).is_err());
        }
        for bad in [i64::MIN, -40_001, 40_001, i64::MAX] {
            let mut points = ELLIPSE;
            points[23] = bad;
            assert_eq!(
                t.preview_mask(f(20), FREEFORM, &points).unwrap_err(),
                OUT_OF_RANGE
            );
            assert_eq!(
                t.set_mask(f(20), FREEFORM, &points).unwrap_err(),
                OUT_OF_RANGE
            );
        }
    });
    for count in [12, 3, 5] {
        let points: Vec<_> = (0..count * 6).map(|i| i * 500 - 40_000 + count).collect();
        let preview = t.preview_mask(f(20), FREEFORM, &points).unwrap();
        one_step(&mut t, |t| t.set_mask(f(20), FREEFORM, &points).unwrap());
        assert_eq!(t.document(), &preview);
        assert_eq!(state(&t, 69).points, points);
        let mut softer = FREEFORM;
        softer[5] = 99;
        t.set_mask(f(20), softer, &[]).unwrap();
        assert_eq!(state(&t, 20).points, points);
        t.set_mask(f(20), FREEFORM, &points).unwrap();
        one_step(&mut t, |t| t.set_mask(f(20), MASK, &[]).unwrap());
        assert!(state(&t, 20).points.is_empty());
        t.set_mask(f(20), FREEFORM, &[]).unwrap();
        assert_eq!(state(&t, 20).points, points);
    }
    let mut t = timeline_for(linked());
    let points = vec![1_234; 72];
    t.set_mask(f(20), FREEFORM, &points).unwrap();
    assert_eq!(state(&t, 20).points, points);
}

#[test]
fn animated_paths_move_points_but_keep_their_topology() {
    let mut t = timeline_for(linked());
    t.set_mask(f(20), FREEFORM, &ELLIPSE).unwrap();
    one_step(&mut t, |t| t.toggle_mask_key(f(20)).unwrap());
    assert_eq!(effects(&t)[0].keyframes.len(), 5 + 24);
    t.toggle_mask_key(f(40)).unwrap();
    let mut pulled = ELLIPSE;
    pulled[6] = 20_000;
    one_step(&mut t, |t| t.set_mask(f(40), FREEFORM, &pulled).unwrap());
    assert_eq!(state(&t, 20).points, ELLIPSE);
    assert_eq!(state(&t, 30).points[6], 15_000);
    assert_eq!(state(&t, 40).points, pulled);
    assert_eq!(keys(&t, "path1_x"), [(10, 10_000), (30, 20_000)]);
    assert_eq!(keys(&t, "path1_y"), [(10, 0), (30, 0)]);
    unchanged(&mut t, |t| {
        for (values, points) in [
            (FREEFORM, &ELLIPSE[..18]),
            (FREEFORM, &[0; 30][..]),
            (MASK, &[][..]),
        ] {
            assert!(t.preview_mask(f(40), values, points).is_err());
            assert!(t.set_mask(f(40), values, points).is_err());
        }
    });
    one_step(&mut t, |t| {
        t.track_mask(&[(f(25), [1, 2]), (f(35), [3, 4])]).unwrap()
    });
    assert_eq!(keys(&t, "path1_x"), [(10, 10_000), (30, 20_000)]);
    assert_eq!(state(&t, 25).nearby, [f(20), f(25), f(35)]);
    assert_eq!(state(&t, 35).nearby, [f(25), f(35), f(40)]);
    for at in [25, 35, 20, 40] {
        t.toggle_mask_key(f(at)).unwrap();
    }
    assert_eq!(state(&t, 20).nearby, []);
    assert_eq!(state(&t, 20).points, pulled);
    t.set_mask(f(40), FREEFORM, &ELLIPSE[..18]).unwrap();
    assert_eq!(state(&t, 20).points, ELLIPSE[..18]);
    t.toggle_mask_key(f(40)).unwrap();
    t.set_mask(f(40), NONE, &[]).unwrap();
    assert!(effects(&t).is_empty());
}

#[test]
fn a_path_drawn_on_an_animated_mask_joins_its_other_keys() {
    let mut t = with_effects(vec![mask(1, MASK)]);
    t.toggle_mask_key(f(20)).unwrap();
    t.toggle_mask_key(f(40)).unwrap();
    t.set_mask(f(40), FREEFORM, &ELLIPSE[..18]).unwrap();
    t.set_mask(f(40), FREEFORM, &ELLIPSE).unwrap();
    assert!(keys(&t, "path0_x").is_empty());
    let mut pulled = ELLIPSE;
    pulled[0] = 8_000;
    one_step(&mut t, |t| t.set_mask(f(40), FREEFORM, &pulled).unwrap());
    assert_eq!(state(&t, 20).points, ELLIPSE);
    assert_eq!(state(&t, 30).points[0], 4_000);
    assert_eq!(state(&t, 40).points, pulled);
    assert_eq!(state(&t, 40).nearby, [f(20), f(40)]);
}

#[test]
fn nested_path_keys_use_the_shot_clock_and_survive_a_save() {
    let (_dir, mut t) = crate::timeline::tests::open(&linked());
    t.select(1);
    t.make_shot().unwrap();
    t.enter_shot().unwrap();
    t.select(1);
    let start = t.document().tracks[0].clips[0].timeline_start.0;
    t.set_mask(f(start + 5), FREEFORM, &ELLIPSE).unwrap();
    t.toggle_mask_key(f(start + 5)).unwrap();
    t.track_mask(&[(f(start + 9), [7, 8])]).unwrap();
    assert_eq!(keys(&t, "center_x_percent"), [(5, 30), (9, 7)]);
    assert_eq!(state(&t, start).nearby, [f(start + 5)]);
    assert_eq!(state(&t, start + 6).nearby, [f(start + 5), f(start + 9)]);
    t.save().unwrap();
    let saved = load_document(t.path().unwrap()).unwrap().0;
    assert_eq!(&saved, t.root_document().as_ref());
}

#[test]
fn stray_path_values_are_refused() {
    let descriptor = effect_descriptor("mask").unwrap();
    assert_eq!(descriptor.parameter("path_count").unwrap().neutral, 4);
    let values = [("shape_token", 3), ("path_count", 3)];
    let mut extra = effect(1, "mask", &values);
    extra.keyframes.insert("path3_x".into(), curve(5));
    refused(&mut with_effects(vec![extra.clone()]), 20);
    extra.keyframes = [("path_count".into(), curve(3))].into();
    refused(&mut with_effects(vec![extra.clone()]), 20);
    extra.keyframes = [("path2_x".into(), curve(5))].into();
    assert_eq!(state(&with_effects(vec![extra]), 20).points[12], 5);
}

#[test]
fn path_keys_trimmed_away_do_not_lock_the_point_count() {
    let mut shape = effect(1, "mask", &[("shape_token", 3)]);
    for name in ["path0_x", "path3_y"] {
        shape.keyframes.insert(
            name.into(),
            keyed(&[(-20, 10), (-5, 44)], KeyframeInterpolation::Linear),
        );
    }
    for points in [&ELLIPSE[..18], &[700; 30]] {
        let mut t = with_effects(vec![shape.clone()]);
        let values = state(&t, 20).values;
        assert_eq!(state(&t, 20).points[0], 44);
        one_step(&mut t, |t| t.set_mask(f(20), values, points).unwrap());
        assert_eq!(state(&t, 60).points, points);
        assert!(effects(&t)[0].keyframes.is_empty());
    }
}

#[test]
fn tracked_centers_survive_adding_and_editing_a_shape_pose() {
    let mut t = with_effects(vec![]);
    t.set_mask(f(20), FREEFORM, &ELLIPSE).unwrap();
    t.track_mask(&[(f(20), [30, 50]), (f(21), [42, 55]), (f(22), [60, 60])])
        .unwrap();
    let centers = [keys(&t, "center_x_percent"), keys(&t, "center_y_percent")];
    assert!(state(&t, 20).position_only);
    one_step(&mut t, |t| t.key_mask_shape(f(20)).unwrap());
    assert!(!state(&t, 20).position_only);
    assert!(state(&t, 22).position_only);
    let mut pulled = ELLIPSE;
    pulled[0] = 8000;
    let mut values = state(&t, 22).values;
    values[5] = 30;
    t.set_mask(f(22), values, &pulled).unwrap();
    assert_eq!(state(&t, 20).points, ELLIPSE);
    assert_eq!(state(&t, 21).points[0], 4000);
    assert_eq!(state(&t, 22).values[5], 30);
    assert_eq!(
        [keys(&t, "center_x_percent"), keys(&t, "center_y_percent")],
        centers
    );
}

#[test]
fn path_keys_straddling_a_trim_can_be_replaced_by_changing_topology() {
    let mut shape = effect(1, "mask", &[("shape_token", 3)]);
    shape.keyframes.insert(
        "path0_x".into(),
        keyed(&[(-20, 0), (80, 10_000)], KeyframeInterpolation::Linear),
    );
    let mut t = with_effects(vec![shape]);
    let at = state(&t, 20);
    assert!(at.nearby.is_empty());
    assert_eq!(at.points[0], 3000);
    one_step(&mut t, |t| {
        t.set_mask(f(20), at.values, &at.points[..18]).unwrap()
    });
    assert_eq!(state(&t, 40).points, &at.points[..18]);
    assert!(keys(&t, "path0_x").is_empty());
}

#[test]
fn a_stationary_run_keeps_both_edges_and_the_exact_motion_between_them() {
    let mut t = with_effects(vec![mask(1, MASK)]);
    let samples: Vec<_> = [30, 30, 30, 30, 31, 32, 32, 32]
        .into_iter()
        .enumerate()
        .map(|(i, x)| (f(20 + i as i64), [x, 50]))
        .collect();
    t.track_mask(&samples).unwrap();
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(10, 30), (13, 30), (14, 31), (15, 32), (17, 32)]
    );
    for (at, center) in samples {
        assert_eq!(state(&t, at.0).values[CENTER], center);
    }
}
