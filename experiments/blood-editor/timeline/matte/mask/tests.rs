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

fn moved(tx: i64, ty: i64) -> [i64; 8] {
    let mut motion = MASK_MOTION_IDENTITY;
    motion[0] = tx;
    motion[1] = ty;
    motion
}

fn motion_curves(timeline: &Timeline) -> Vec<&'static str> {
    let effect = effects(timeline)
        .iter()
        .find(|effect| effect.name == "mask")
        .unwrap();
    MASK_MOTION_NAMES
        .into_iter()
        .filter(|name| effect.keyframes.contains_key(*name))
        .collect()
}

fn refused(timeline: &mut Timeline, at: i64) {
    unchanged(timeline, |t| {
        assert_eq!(t.mask_at(f(at)), None);
        for values in [MASK, [0; 7]] {
            assert!(t.preview_mask(f(at), values, &[]).is_err());
            assert!(t.set_mask(f(at), values, &[]).is_err());
        }
        assert!(t.toggle_mask_key(f(at)).is_err());
        assert!(t.track_mask(&[(f(at), moved(20_000, 30_000))]).is_err());
        assert!(t.clear_mask_track(f(at)).is_err());
    });
}

#[test]
fn static_masks_add_change_and_remove_in_single_steps() {
    let mut t = timeline_for(linked());
    let clean = t.document().clone();
    let neutral = MaskState {
        values: NONE,
        points: vec![],
        motion: MASK_MOTION_IDENTITY,
        tracked: false,
        nearby: vec![],
    };
    assert_eq!(state(&t, 10), neutral);
    assert_eq!(state(&t, 69), neutral);
    unchanged(&mut t, |t| {
        t.set_mask(f(20), [0, -9, 999, -9, 999, -9, 999], &[])
            .unwrap();
        assert!(t.toggle_mask_key(f(20)).is_err());
        assert!(t.track_mask(&[(f(20), moved(20_000, 30_000))]).is_err());
        assert!(t.track_mask(&[]).is_err());
        assert!(t.clear_mask_track(f(20)).is_err());
    });
    let preview = t.preview_mask(f(20), MASK, &[]).unwrap();
    assert_eq!(t.document(), &clean);
    one_step(&mut t, |t| t.set_mask(f(20), MASK, &[]).unwrap());
    assert_eq!(t.document(), &preview);
    assert_eq!(effects(&t), [mask(1, MASK)]);
    assert_eq!(t.document().tracks[1], clean.tracks[1]);
    assert_eq!(state(&t, 69).values, MASK);
    unchanged(&mut t, |t| {
        t.set_mask(f(50), MASK, &[]).unwrap();
        t.clear_mask_track(f(50)).unwrap();
        t.track_mask(&[(f(50), MASK_MOTION_IDENTITY)]).unwrap();
    });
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
            motion: MASK_MOTION_IDENTITY,
            tracked: false,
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
    let mut middle = moved(14_000, -80_000);
    middle[2] = 65_625;
    one_step(&mut t, |t| {
        t.track_mask(&[
            (f(20), moved(10_000, -90_000)),
            (f(25), middle),
            (f(30), moved(20_000, -75_000)),
        ])
        .unwrap()
    });
    assert_eq!(motion_curves(&t), ["mask_tx", "mask_ty", "mask_xx"]);
    assert_eq!(
        keys(&t, "mask_tx"),
        [(10, 10_000), (15, 14_000), (20, 20_000)]
    );
    assert_eq!(
        keys(&t, "mask_ty"),
        [(10, -90_000), (15, -80_000), (20, -75_000)]
    );
    assert_eq!(
        keys(&t, "mask_xx"),
        [(10, 62_500), (15, 65_625), (20, 62_500)]
    );
    assert!(keys(&t, "center_x_percent").is_empty());
    assert!(keys(&t, "center_y_percent").is_empty());
    assert_eq!(state(&t, 25).motion, middle);
    assert!(state(&t, 25).tracked);
    assert_eq!(state(&t, 25).nearby, []);
    assert_eq!(state(&t, 25).values, MASK);
    let mut wide = state(&t, 25).values;
    wide[3] = 77;
    t.set_mask(f(25), wide, &[]).unwrap();
    assert!(keys(&t, "width_percent").is_empty());
    for at in [10, 20, 69] {
        assert_eq!(state(&t, at).values[3], 77);
    }
    one_step(&mut t, |t| {
        t.track_mask(&[
            (f(23), moved(50_000, 50_000)),
            (f(26), moved(60_000, 40_000)),
        ])
        .unwrap()
    });
    assert_eq!(
        keys(&t, "mask_tx"),
        [(10, 10_000), (13, 50_000), (16, 60_000), (20, 20_000)]
    );
    assert_eq!(
        keys(&t, "mask_xx"),
        [(10, 62_500), (13, 62_500), (16, 62_500), (20, 62_500)]
    );
    let low = [-1_000_000; 8];
    let high = [1_000_000; 8];
    unchanged(&mut t, |t| {
        t.track_mask(&[
            (f(23), moved(50_000, 50_000)),
            (f(26), moved(60_000, 40_000)),
        ])
        .unwrap();
        for bad in [
            vec![
                (f(23), moved(50_000, 50_000)),
                (f(23), moved(60_000, 40_000)),
            ],
            vec![
                (f(26), moved(50_000, 50_000)),
                (f(23), moved(60_000, 40_000)),
            ],
            vec![
                (f(9), moved(50_000, 50_000)),
                (f(23), moved(60_000, 40_000)),
            ],
            vec![
                (f(23), moved(50_000, 50_000)),
                (f(70), moved(60_000, 40_000)),
            ],
        ] {
            assert!(t.track_mask(&bad).is_err());
        }
        for axis in 0..8 {
            for edge in [low[axis] - 1, high[axis] + 1, i64::MIN, i64::MAX] {
                let mut sample = MASK_MOTION_IDENTITY;
                sample[axis] = edge;
                assert_eq!(t.track_mask(&[(f(23), sample)]).unwrap_err(), OUT_OF_RANGE);
            }
        }
    });
    one_step(&mut t, |t| {
        t.track_mask(&[(f(23), low), (f(26), high)]).unwrap()
    });
    assert_eq!(state(&t, 23).motion, low);
    assert_eq!(state(&t, 26).motion, high);
    assert_eq!(motion_curves(&t), MASK_MOTION_NAMES);

    let mut held = mask(1, MASK);
    held.keyframes.insert(
        "mask_tx".into(),
        keyed(&[(0, 20_000), (40, 80_000)], KeyframeInterpolation::Hold),
    );
    let mut t = with_effects(vec![held]);
    t.track_mask(&[(f(20), moved(40_000, 0)), (f(30), moved(60_000, 0))])
        .unwrap();
    assert_eq!(motion_curves(&t), ["mask_tx"]);
    assert_eq!(
        keys(&t, "mask_tx"),
        [(0, 20_000), (10, 40_000), (20, 60_000), (40, 80_000)]
    );
    assert_eq!(state(&t, 19).motion[0], 20_000);
    assert_eq!(state(&t, 25).motion[0], 50_000);
    assert_eq!(state(&t, 49).motion[0], 60_000);
    assert_eq!(state(&t, 50).motion[0], 80_000);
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
    shape.keyframes.insert(
        "mask_tx".into(),
        keyed(
            &[(-20, 10_000), (80, 90_000)],
            KeyframeInterpolation::Linear,
        ),
    );
    let trimmed = vec![shape.clone()];
    let mut t = with_effects(trimmed.clone());
    assert_eq!(state(&t, 20).nearby, []);
    assert_eq!(state(&t, 20).values[1], 34);
    assert_eq!(state(&t, 20).motion[0], 34_000);
    assert!(state(&t, 20).tracked);
    let mut values = state(&t, 20).values;
    values[1] = 50;
    t.set_mask(f(20), values, &[]).unwrap();
    assert_eq!(state(&t, 20).nearby, [f(20)]);
    assert_eq!(
        keys(&t, "center_x_percent"),
        [(-20, 10), (10, 50), (80, 90)]
    );
    assert_eq!(keys(&t, "mask_tx"), [(-20, 10_000), (80, 90_000)]);
    let mut t = with_effects(trimmed);
    t.track_mask(&[(f(10), moved(-5_000, 0)), (f(69), moved(5_000, 0))])
        .unwrap();
    assert_eq!(
        keys(&t, "mask_tx"),
        [(-20, 10_000), (0, -5_000), (59, 5_000), (80, 90_000)]
    );
    assert_eq!(keys(&t, "center_x_percent"), [(-20, 10), (80, 90)]);

    shape.keyframes = [
        (
            "width_percent".into(),
            keyed(&[(-20, 10), (-5, 44)], KeyframeInterpolation::Linear),
        ),
        (
            "mask_tx".into(),
            keyed(&[(-20, 10_000), (-5, 0)], KeyframeInterpolation::Linear),
        ),
    ]
    .into();
    let mut t = with_effects(vec![shape]);
    assert_eq!(state(&t, 30).values[3], 44);
    assert_eq!(state(&t, 30).motion, MASK_MOTION_IDENTITY);
    assert!(state(&t, 30).tracked);
    assert_eq!(state(&t, 30).nearby, []);
    values[3] = 60;
    t.set_mask(f(30), values, &[]).unwrap();
    for at in [10, 30, 69] {
        assert_eq!(state(&t, at).values[3], 60);
    }
    one_step(&mut t, |t| t.clear_mask_track(f(30)).unwrap());
    assert!(!state(&t, 30).tracked);
    assert!(motion_curves(&t).is_empty());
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
    t.track_mask(&[(f(50), moved(47_000, 62_000))]).unwrap();
    t.toggle_mask_key(f(40)).unwrap();
    t.execute(Command::Undo).unwrap();
    t.toggle_lock(0).unwrap();
    let mut moved_mask = MASK;
    moved_mask[1] = 44;
    unchanged(&mut t, |t| {
        assert_eq!(state(t, 20).nearby, [f(20)]);
        assert!(state(t, 50).tracked);
        assert_eq!(state(t, 50).motion, moved(47_000, 62_000));
        for values in [moved_mask, NONE] {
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
                t.track_mask(&[(f(at), moved(1_000, 2_000))]).unwrap_err(),
                "Track is locked"
            );
            assert_eq!(t.clear_mask_track(f(at)).unwrap_err(), "Track is locked");
        }
    });
    t.toggle_lock(0).unwrap();
    t.toggle_lock(1).unwrap();
    t.set_mask(f(20), moved_mask, &[]).unwrap();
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
            motion: MASK_MOTION_IDENTITY,
            tracked: false,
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
        t.track_mask(&[
            (f(25), moved(10_000, 20_000)),
            (f(35), moved(30_000, 40_000)),
        ])
        .unwrap()
    });
    assert_eq!(keys(&t, "path1_x"), [(10, 10_000), (30, 20_000)]);
    assert_eq!(state(&t, 25).nearby, [f(20), f(40)]);
    assert_eq!(state(&t, 35).nearby, [f(20), f(40)]);
    assert!(state(&t, 25).tracked);
    for at in [20, 40] {
        t.toggle_mask_key(f(at)).unwrap();
    }
    assert_eq!(state(&t, 20).nearby, []);
    assert_eq!(state(&t, 20).points, pulled);
    assert!(state(&t, 25).tracked);
    assert_eq!(state(&t, 25).motion, moved(10_000, 20_000));
    one_step(&mut t, |t| t.clear_mask_track(f(20)).unwrap());
    assert!(!state(&t, 25).tracked);
    assert_eq!(state(&t, 25).motion, MASK_MOTION_IDENTITY);
    assert_eq!(state(&t, 20).points, pulled);
    t.set_mask(f(40), FREEFORM, &ELLIPSE[..18]).unwrap();
    assert_eq!(state(&t, 20).points, ELLIPSE[..18]);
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
    t.track_mask(&[(f(start + 9), moved(7_000, 8_000))])
        .unwrap();
    assert_eq!(keys(&t, "center_x_percent"), [(5, 30)]);
    assert_eq!(keys(&t, "mask_tx"), [(9, 7_000)]);
    assert_eq!(keys(&t, "mask_ty"), [(9, 8_000)]);
    assert_eq!(state(&t, start).nearby, [f(start + 5)]);
    assert_eq!(state(&t, start + 6).nearby, [f(start + 5)]);
    assert!(state(&t, start + 9).tracked);
    assert_eq!(state(&t, start + 9).motion, moved(7_000, 8_000));
    t.save().unwrap();
    let saved = load_document(t.path().unwrap()).unwrap().0;
    assert_eq!(&saved, t.root_document().as_ref());
    one_step(&mut t, |t| t.clear_mask_track(f(start + 5)).unwrap());
    assert!(!state(&t, start + 9).tracked);
    assert_eq!(keys(&t, "center_x_percent"), [(5, 30)]);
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
fn motion_track_and_manual_edits_stay_independent_and_clear_separately() {
    let mut t = with_effects(vec![]);
    t.set_mask(f(20), FREEFORM, &ELLIPSE).unwrap();
    t.track_mask(&[
        (f(20), moved(30_000, 50_000)),
        (f(21), [42_000, 55_000, 63_750, 625, -312, 61_875, 125, -63]),
        (
            f(22),
            [60_000, 60_000, 65_000, 1250, -625, 61_250, 250, -125],
        ),
    ])
    .unwrap();
    let motion: Vec<_> = MASK_MOTION_NAMES
        .into_iter()
        .map(|name| (name, keys(&t, name)))
        .collect();
    assert!(state(&t, 20).tracked);
    assert_eq!(state(&t, 20).nearby, []);
    assert_eq!(state(&t, 20).values, FREEFORM);
    assert_eq!(state(&t, 20).points, ELLIPSE);
    one_step(&mut t, |t| t.toggle_mask_key(f(20)).unwrap());
    assert_eq!(state(&t, 20).nearby, [f(20)]);
    let mut pulled = ELLIPSE;
    pulled[0] = 8_000;
    let mut values = state(&t, 22).values;
    values[5] = 30;
    t.set_mask(f(22), values, &pulled).unwrap();
    assert_eq!(state(&t, 20).points, ELLIPSE);
    assert_eq!(state(&t, 21).points[0], 4_000);
    assert_eq!(state(&t, 22).values[5], 30);
    assert_eq!(
        MASK_MOTION_NAMES
            .into_iter()
            .map(|name| (name, keys(&t, name)))
            .collect::<Vec<_>>(),
        motion
    );
    one_step(&mut t, |t| t.clear_mask_track(f(22)).unwrap());
    assert!(!state(&t, 20).tracked);
    assert_eq!(state(&t, 20).motion, MASK_MOTION_IDENTITY);
    assert!(motion_curves(&t).is_empty());
    assert_eq!(state(&t, 20).points, ELLIPSE);
    assert_eq!(state(&t, 22).values[5], 30);
    unchanged(&mut t, |t| t.clear_mask_track(f(22)).unwrap());

    let mut offset = mask(1, MASK);
    offset
        .parameters
        .insert("mask_tx".into(), ParamValue::Integer(5_000));
    let mut t = with_effects(vec![offset]);
    assert!(state(&t, 20).tracked);
    assert_eq!(state(&t, 20).motion, moved(5_000, 0));
    unchanged(&mut t, |t| {
        t.track_mask(&[(f(20), moved(5_000, 0)), (f(25), moved(5_000, 0))])
            .unwrap();
    });
    one_step(&mut t, |t| {
        t.track_mask(&[(f(20), MASK_MOTION_IDENTITY)]).unwrap()
    });
    assert_eq!(keys(&t, "mask_tx"), [(10, 0)]);
    assert_eq!(state(&t, 20).motion, MASK_MOTION_IDENTITY);
    assert!(state(&t, 20).tracked);
    one_step(&mut t, |t| t.clear_mask_track(f(20)).unwrap());
    assert!(!state(&t, 20).tracked);
    assert_eq!(state(&t, 20).motion, MASK_MOTION_IDENTITY);
    assert!(motion_curves(&t).is_empty());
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
    let tx = [
        30_000, 30_000, 30_000, 30_000, 31_000, 32_000, 32_000, 32_000,
    ];
    let ty = [
        10_000, 10_000, 11_000, 11_000, 11_000, 11_000, 12_000, 12_000,
    ];
    let samples: Vec<_> = tx
        .into_iter()
        .zip(ty)
        .enumerate()
        .map(|(i, (x, y))| (f(20 + i as i64), moved(x, y)))
        .collect();
    t.track_mask(&samples).unwrap();
    assert_eq!(motion_curves(&t), ["mask_tx", "mask_ty"]);
    assert_eq!(
        keys(&t, "mask_tx"),
        [
            (10, 30_000),
            (13, 30_000),
            (14, 31_000),
            (15, 32_000),
            (17, 32_000)
        ]
    );
    assert_eq!(
        keys(&t, "mask_ty"),
        [
            (10, 10_000),
            (11, 10_000),
            (12, 11_000),
            (15, 11_000),
            (16, 12_000),
            (17, 12_000)
        ]
    );
    for (at, motion) in samples {
        assert_eq!(state(&t, at.0).motion, motion);
    }
}
