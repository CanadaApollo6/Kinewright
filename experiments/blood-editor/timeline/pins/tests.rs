use super::*;
use crate::cut::tests::linked;
use crate::timeline::tests::open;
use kinewright_core::{
    ClipId, Command, EffectId, FreezeFrame, MASK_PATH_SHAPE_TOKEN, ParentLink, ParentOffset,
    ShapeKind, SolidColor, Title, Track, TrackId, TrackMatte, Transition, corner_pin,
};
use kinewright_project::{bundle::BundleWriteAdmission, load_document};

const QUAD: Points = [
    10_000, 20_000, 180_000, 30_000, 170_000, 190_000, 5_000, 150_000,
];
const SOLID: ClipContent = ClipContent::Solid(SolidColor { r: 9, g: 8, b: 7 });
const RECTANGLE: [(&str, i64); 3] = [
    ("shape_token", 1),
    ("width_percent", 40),
    ("height_percent", 20),
];

fn f(frame: i64) -> TimeCode {
    TimeCode(frame)
}

fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: values
            .iter()
            .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn curve(pairs: &[(i64, i64)], interpolation: KeyframeInterpolation) -> AutomationCurve {
    AutomationCurve {
        keyframes: pairs
            .iter()
            .map(|(at, value)| key(f(*at), *value, interpolation))
            .collect(),
        motion: None,
    }
}

fn tracked(keys: &[(i64, i64)]) -> Effect {
    let mut mask = effect(7, "mask", &RECTANGLE);
    mask.keyframes
        .insert("mask_tx".into(), curve(keys, KeyframeInterpolation::Linear));
    mask
}

fn timeline(doc: Document, index: u64) -> Timeline {
    doc.validate().unwrap();
    let mut timeline = Timeline::new(BundleWriteAdmission::new_document(), Arc::new(doc));
    timeline.select(index);
    timeline
}

fn layered(mask: Effect) -> Document {
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![mask];
    doc.tracks.push(Track {
        id: TrackId(3),
        name: None,
        kind: TrackKind::Video,
        sync_lock: true,
        clips: vec![Clip::showing(ClipId(3), SOLID, f(0)..f(30), f(20))],
    });
    doc
}

fn insert(t: &Timeline) -> &Clip {
    &t.document().tracks[2].clips[0]
}

fn one_step(t: &mut Timeline, edit: impl FnOnce(&mut Timeline)) {
    let before = t.document().clone();
    edit(t);
    let after = t.document().clone();
    after.validate().unwrap();
    assert_ne!(before, after);
    t.execute(Command::Undo).unwrap();
    assert_eq!(t.document(), &before);
    t.execute(Command::Redo).unwrap();
    assert_eq!(t.document(), &after);
}

fn unchanged(t: &mut Timeline, edit: impl FnOnce(&mut Timeline)) {
    let before = t.document().clone();
    let flags = (t.can_undo(), t.can_redo());
    edit(t);
    assert_eq!(t.document(), &before);
    assert_eq!((t.can_undo(), t.can_redo()), flags);
}

fn refused(mut t: Timeline) -> String {
    let mut error = String::new();
    unchanged(&mut t, |t| error = t.pin_to_track(f(20)).unwrap_err());
    error
}

#[test]
fn static_corners_add_change_and_clear_in_single_steps() {
    let blur = effect(4, "opacity", &[("percent", 80)]);
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![blur.clone()];
    let mut t = timeline(doc, 1);
    let clean = t.document().clone();
    assert_eq!(t.pins_at(f(20)), Some((PIN_IDENTITY, false, false)));
    unchanged(&mut t, |t| {
        t.set_pins(f(20), PIN_IDENTITY).unwrap();
        t.clear_pins(f(20)).unwrap();
        let crossed = [0, 0, PIN_UNIT, PIN_UNIT, PIN_UNIT, 0, 0, PIN_UNIT];
        for bad in [[0; 8], crossed, [i64::MAX; 8], [i64::MIN; 8]] {
            assert_eq!(t.preview_pins(f(20), bad).unwrap_err(), BROKEN);
            assert_eq!(t.set_pins(f(20), bad).unwrap_err(), BROKEN);
        }
        for at in [i64::MIN, 9, 70, i64::MAX] {
            assert_eq!(t.pins_at(f(at)), None);
            assert!(t.set_pins(f(at), QUAD).is_err());
            assert!(t.clear_pins(f(at)).is_err());
        }
    });
    let preview = t.preview_pins(f(20), QUAD).unwrap();
    assert_eq!(t.document(), &clean);
    one_step(&mut t, |t| t.set_pins(f(20), QUAD).unwrap());
    assert_eq!(t.document(), &preview);
    assert_eq!(t.pins_at(f(69)), Some((QUAD, true, false)));
    unchanged(&mut t, |t| t.set_pins(f(50), QUAD).unwrap());
    let mirrored = [
        PIN_UNIT, 0, -PIN_UNIT, 0, -PIN_UNIT, PIN_UNIT, PIN_UNIT, PIN_UNIT,
    ];
    one_step(&mut t, |t| t.set_pins(f(50), mirrored).unwrap());
    assert_eq!(t.pins_at(f(10)), Some((mirrored, true, false)));
    one_step(&mut t, |t| t.clear_pins(f(20)).unwrap());
    assert_eq!(t.document(), &clean);
    assert_eq!(t.document().tracks[0].clips[0].effects, [blur]);
}

#[test]
fn every_supported_picture_takes_pins_and_the_rest_refuse_them() {
    let show = |content, effects| {
        let mut doc = linked();
        doc.tracks[1].clips[0].link = None;
        let asset = doc.tracks[0].clips[0].asset;
        let mut clip = Clip::showing(ClipId(1), content, f(0)..f(60), f(10));
        if matches!(clip.content, ClipContent::Freeze(_)) {
            clip.asset = asset;
        }
        clip.effects = effects;
        doc.tracks[0].clips[0] = clip;
        timeline(doc, 1)
    };
    let freeze = ClipContent::Freeze(FreezeFrame { source_frame: f(0) });
    for (content, effects) in [
        (SOLID, vec![]),
        (freeze, vec![]),
        (ClipContent::Title(Title::default()), vec![]),
        (
            ClipContent::Shape(ShapeKind::Ellipse),
            vec![effect(1, "shape", &[])],
        ),
    ] {
        let mut t = show(content, effects);
        one_step(&mut t, |t| t.set_pins(f(20), QUAD).unwrap());
        assert_eq!(t.pins_at(f(20)), Some((QUAD, true, false)));
    }
    let pin = effect(1, "corner_pin", &[("tl_x", 5)]);
    let mut off = pin.clone();
    off.enabled = false;
    assert!(!show(SOLID, vec![off.clone()]).pin_active_at(f(20)));
    let mut switched = pin.clone();
    switched.enabled_curve = Some(curve(&[(0, 0), (15, 1)], KeyframeInterpolation::Hold));
    let t = show(SOLID, vec![switched.clone()]);
    assert!(!t.pin_active_at(f(24)));
    assert!(t.pin_active_at(f(25)));
    let mut second = pin.clone();
    second.id = EffectId(2);
    let mut adjustment = show(ClipContent::Adjustment, vec![]);
    unchanged(&mut adjustment, |t| {
        assert!(t.set_pins(f(20), QUAD).is_err());
        assert!(t.clear_pins(f(20)).is_err());
        assert!(t.pin_to_track(f(20)).is_err());
    });
    for mut effects in [vec![off], vec![switched], vec![pin, second]] {
        let opacity = effect(3, "opacity", &[("percent", 75)]);
        effects.insert(1, opacity.clone());
        let mut t = show(SOLID, effects);
        assert_eq!(t.pins_at(f(20)), None);
        assert!(t.can_clear_pins(f(20)));
        assert!(!t.can_clear_pins(f(70)));
        unchanged(&mut t, |t| {
            assert!(t.set_pins(f(20), QUAD).is_err());
            assert!(t.clear_pins(f(70)).is_err());
            assert!(t.pin_to_track(f(20)).is_err());
        });
        one_step(&mut t, |t| t.clear_pins(f(25)).unwrap());
        assert_eq!(t.document().tracks[0].clips[0].effects, [opacity]);
        assert!(!t.can_clear_pins(f(25)));
        assert_eq!(t.pins_at(f(25)), Some((PIN_IDENTITY, false, false)));
    }
}

#[test]
fn shots_take_pins_inside_and_out_and_keep_them_on_disk() {
    let (_dir, mut t) = open(&linked());
    t.select(1);
    t.make_shot().unwrap();
    t.select(1);
    t.set_pins(f(20), QUAD).unwrap();
    t.enter_shot().unwrap();
    t.select(1);
    let at = t.document().tracks[0].clips[0].timeline_start;
    assert_eq!(t.pins_at(at), Some((PIN_IDENTITY, false, false)));
    one_step(&mut t, |t| {
        t.set_pins(at, [1_000, 0, PIN_UNIT, 0, PIN_UNIT, PIN_UNIT, 0, PIN_UNIT])
            .unwrap()
    });
    t.save().unwrap();
    let saved = load_document(t.path().unwrap()).unwrap().0;
    assert_eq!(&saved, t.root_document().as_ref());
    t.leave_shot().unwrap();
    assert_eq!(t.pins_at(f(20)), Some((QUAD, true, false)));
}

#[test]
fn animated_corners_change_one_pose_and_keep_their_timing() {
    let mut pins = effect(1, "corner_pin", &[("br_y", PIN_UNIT)]);
    for name in ["tl_x", "bl_x"] {
        pins.keyframes.insert(
            name.into(),
            curve(
                &[(0, 0), (20, 20_000), (40, 40_000)],
                KeyframeInterpolation::EaseIn,
            ),
        );
    }
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![pins.clone()];
    let mut t = timeline(doc, 1);
    let read = |t: &Timeline, at| t.pins_at(f(at)).unwrap();
    for at in 10..70 {
        let (points, has_effect, moving) = read(&t, at);
        assert_eq!(points, corner_pin(&pins.evaluated_at(f(at - 10))));
        assert!(has_effect && moving);
    }
    let mut points = read(&t, 40).0;
    points[0] = 30_000;
    points[5] = 180_000;
    let preview = t.preview_pins(f(40), points).unwrap();
    one_step(&mut t, |t| t.set_pins(f(40), points).unwrap());
    assert_eq!(t.document(), &preview);
    let stored = t.document().tracks[0].clips[0].effects[0].keyframes.clone();
    let ease = KeyframeInterpolation::EaseIn;
    assert_eq!(
        stored["tl_x"],
        curve(&[(0, 0), (20, 20_000), (30, 30_000), (40, 40_000)], ease)
    );
    assert_eq!(
        stored["br_y"],
        curve(
            &[(0, PIN_UNIT), (20, PIN_UNIT), (30, 180_000), (40, PIN_UNIT)],
            ease
        )
    );
    assert_eq!(stored["bl_x"], pins.keyframes["bl_x"]);
    assert_eq!(read(&t, 40).0, points);
    assert_eq!(read(&t, 30).0, corner_pin(&pins.evaluated_at(f(20))));
}

#[test]
fn a_pose_that_folds_between_keys_is_refused() {
    let mut pins = effect(1, "corner_pin", &[]);
    for (i, name) in PIN_NAMES.into_iter().enumerate() {
        pins.keyframes.insert(
            name.into(),
            curve(
                &[(0, PIN_IDENTITY[i]), (40, PIN_IDENTITY[i])],
                KeyframeInterpolation::Linear,
            ),
        );
    }
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![pins];
    let mut t = timeline(doc, 1);
    let turned = [PIN_UNIT, PIN_UNIT, 0, PIN_UNIT, 0, 0, PIN_UNIT, 0];
    assert!(pin_matrix(turned).is_some());
    unchanged(&mut t, |t| {
        assert_eq!(t.set_pins(f(50), turned).unwrap_err(), BROKEN);
    });
}

#[test]
fn keys_trimmed_away_do_not_animate_new_edits() {
    let mut pins = effect(1, "corner_pin", &[]);
    pins.keyframes.insert(
        "tl_x".into(),
        curve(&[(-20, 0), (-5, 4_000)], KeyframeInterpolation::Linear),
    );
    let mut doc = linked();
    doc.tracks[0].clips[0].effects = vec![pins];
    let mut t = timeline(doc, 1);
    let mut points = PIN_IDENTITY;
    points[0] = 4_000;
    assert_eq!(t.pins_at(f(20)), Some((points, true, false)));
    points[0] = 9_000;
    one_step(&mut t, |t| t.set_pins(f(30), points).unwrap());
    for at in [10, 30, 69] {
        assert_eq!(t.pins_at(f(at)), Some((points, true, false)));
    }
}

#[test]
fn a_track_is_baked_over_the_insert_and_its_mask_opened_in_one_undo() {
    let mask = tracked(&[(0, 0), (59, 295_000)]);
    let mut t = timeline(layered(mask.clone()), 3);
    one_step(&mut t, |t| t.pin_to_track(f(33)).unwrap());
    for frame in 0..30 {
        let x = 70_000 + 1_000 * frame;
        let wide = x + 80_000;
        let expected = [x, 80_000, wide, 80_000, wide, 120_000, x, 120_000];
        assert_eq!(t.pins_at(f(20 + frame)), Some((expected, true, true)));
    }
    let pins = &insert(&t).effects[0];
    assert_eq!(
        pins.keyframes.keys().collect::<Vec<_>>(),
        ["bl_x", "br_x", "tl_x", "tr_x"]
    );
    let mut restored = timeline(t.document().as_ref().clone(), 1);
    assert!(restored.mask_at(f(33)).is_none());
    one_step(&mut restored, |t| t.restore_tracked_mask(f(33)).unwrap());
    assert!(restored.mask_at(f(33)).unwrap().tracked);
    assert_eq!(
        restored.document().tracks[0].clips[0].effects.as_slice(),
        std::slice::from_ref(&mask)
    );
    assert_eq!(insert(&restored), insert(&t));
    let mut opened = mask;
    opened.enabled = false;
    assert_eq!(t.document().tracks[0].clips[0].effects, [opened]);
    assert_eq!(
        t.pin_to_track(f(33)).unwrap_err(),
        "Clear the current pins first"
    );

    t.toggle_lock(0).unwrap();
    let baked = t.document().clone();
    t.clear_pins(f(20)).unwrap();
    assert!(!t.document().tracks[0].clips[0].effects[0].enabled);
    t.pin_to_track(f(20)).unwrap();
    assert_eq!(t.document(), &baked);
}

#[test]
fn both_placements_are_divided_out() {
    let mut doc = layered(tracked(&[(0, 0), (59, 295_000)]));
    doc.tracks[0].clips[0].effects.push(effect(
        8,
        "transform",
        &[("scale_percent", 50), ("x_basis_points", 1_000)],
    ));
    doc.tracks[2].clips[0].effects = vec![effect(
        9,
        "transform",
        &[("scale_percent", 50), ("y_basis_points", -1_000)],
    )];
    let mut t = timeline(doc, 3);
    t.pin_to_track(f(20)).unwrap();
    assert_eq!(
        t.pins_at(f(20)).unwrap().0,
        [
            110_000, 120_000, 190_000, 120_000, 190_000, 160_000, 110_000, 160_000
        ]
    );
}

#[test]
fn perspective_rotation_and_parents_land_on_the_plane_at_every_frame() {
    let mut mask = tracked(&[(0, -40_000), (59, 90_000)]);
    for (name, from, to) in [
        ("mask_xy", -9_000, 8_000),
        ("mask_px", 12_000, -9_000),
        ("mask_py", 0, 15_000),
    ] {
        mask.keyframes.insert(
            name.into(),
            curve(&[(0, from), (59, to)], KeyframeInterpolation::Linear),
        );
    }
    let mut doc = layered(mask.clone());
    let mut spin = effect(8, "transform", &[("scale_percent", 80)]);
    spin.keyframes.insert(
        "rotation_centidegrees".into(),
        curve(&[(0, -1_500), (59, 2_500)], KeyframeInterpolation::EaseOut),
    );
    doc.tracks[0].clips[0].effects.push(spin);
    let insert = &mut doc.tracks[2].clips[0];
    insert.parent = Some(Box::new(ParentLink {
        clip: Some(ClipId(1)),
        offset: ParentOffset {
            shift: [50_000_000, -20_000_000],
            ..ParentOffset::NONE
        },
    }));
    insert.effects = vec![effect(
        9,
        "transform",
        &[("scale_percent", 70), ("rotation_centidegrees", 900)],
    )];
    let mut t = timeline(doc, 3);
    t.pin_to_track(f(20)).unwrap();
    let doc = t.document();
    let full = |clip: &Clip, at: i64| {
        let own = Placement::of(&clip.effects, f(at - clip.timeline_start.0), doc.resolution);
        doc.timeline()
            .carrier(clip, f(at))
            .map_or(own, |parent| parent.after(&own))
            .shares(doc.resolution)
    };
    let land =
        |[a, b, x, c, d, y]: [f64; 6], [u, v]: [f64; 2]| [a * u + b * v + x, c * u + d * v + y];
    for at in 20..50 {
        let points = t.pins_at(f(at)).unwrap().0;
        let plane = rectangle(&mask, f(at - 10)).unwrap();
        for (point, corner) in points.as_chunks::<2>().0.iter().zip(plane) {
            let share = [0, 1].map(|i| point[i] as f64 / PIN_UNIT as f64 - 0.5);
            let pinned = land(full(&doc.tracks[2].clips[0], at), share);
            let wanted = land(full(&doc.tracks[0].clips[0], at), corner);
            for axis in 0..2 {
                assert!((pinned[axis] - wanted[axis]).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn missing_partial_and_unclear_sources_change_nothing() {
    let moving = || tracked(&[(0, 0), (59, 100_000)]);
    let still = effect(7, "mask", &RECTANGLE);
    let missing = refused(timeline(layered(still.clone()), 3));
    let with = |change: &dyn Fn(&mut Document)| {
        let mut doc = layered(moving());
        change(&mut doc);
        refused(timeline(doc, 3))
    };
    let clip = |doc: &mut Document, edit: &dyn Fn(&mut Clip)| edit(&mut doc.tracks[0].clips[0]);
    assert_eq!(with(&|doc| clip(doc, &|c| c.enabled = false)), missing);
    let mut above = layered(moving());
    above.tracks.swap(0, 2);
    assert_eq!(refused(timeline(above, 1)), missing);
    let matte = |doc: &mut Document| {
        doc.tracks[2].clips[0].track_matte = Some(TrackMatte {
            track: TrackId(1),
            channel: Default::default(),
            invert: false,
        });
    };
    assert_eq!(with(&matte), missing);

    let partial = "The tracked mask must cover the whole selected clip";
    for keys in [[(0, 0), (38, 9_000)], [(11, 0), (59, 9_000)]] {
        assert_eq!(refused(timeline(layered(tracked(&keys)), 3)), partial);
    }
    assert!(
        timeline(layered(tracked(&[(10, 0), (39, 9_000)])), 3)
            .pin_to_track(f(20))
            .is_ok()
    );
    assert_eq!(
        with(&|doc| {
            doc.tracks[2].clips[0].source_range = f(0)..f(60);
            doc.duration = f(80);
        }),
        partial
    );

    for token in [2, MASK_PATH_SHAPE_TOKEN] {
        let mut round = moving();
        round
            .parameters
            .insert("shape_token".into(), ParamValue::Integer(token));
        assert_eq!(
            refused(timeline(layered(round), 3)),
            "The tracked mask below must be a rectangle"
        );
    }
    let extra = |effect: Effect| with(&|doc| clip(doc, &|c| c.effects.push(effect.clone())));
    let mut second = still;
    second.id = EffectId(8);
    assert_eq!(extra(second), "The clip below has more than one mask");
    let unsupported = "The tracked clip below has an unsupported setup";
    assert_eq!(extra(effect(8, "corner_pin", &[])), unsupported);
    let mut timed = moving();
    timed.enabled_curve = Some(curve(&[(0, 1)], KeyframeInterpolation::Hold));
    assert_eq!(refused(timeline(layered(timed), 3)), unsupported);
    let slide = |frames| {
        move |doc: &mut Document| {
            doc.tracks[0].clips[0].transition_in = Some(Transition {
                name: "slide_left".into(),
                duration: f(frames),
            });
        }
    };
    assert_eq!(with(&slide(12)), "The tracked clip is still sliding in");
    let mut doc = layered(moving());
    slide(11)(&mut doc);
    timeline(doc, 3).pin_to_track(f(20)).unwrap();

    let mut steep = moving();
    steep.parameters.extend([
        ("width_percent".into(), ParamValue::Integer(200)),
        ("mask_px".into(), ParamValue::Integer(-100_000)),
    ]);
    assert_eq!(
        refused(timeline(layered(steep), 3)),
        "The tracked plane crosses the horizon"
    );

    for lane in [0, 2] {
        let mut t = timeline(layered(moving()), 3);
        t.toggle_lock(lane).unwrap();
        unchanged(&mut t, |t| {
            assert_eq!(t.pin_to_track(f(20)).unwrap_err(), "Track is locked");
        });
    }
}

#[test]
fn transfer_checks_the_entire_insert_before_disabling_the_lower_mask() {
    let project = || layered(tracked(&[(0, 0), (59, 100_000)]));
    let transition = |name: &str| {
        Some(Transition {
            name: name.into(),
            duration: f(8),
        })
    };
    let mut doc = project();
    doc.tracks[0].clips[0].enabled_curve = Some(Box::new(curve(
        &[(0, 1), (20, 0), (24, 1)],
        KeyframeInterpolation::Hold,
    )));
    assert_eq!(
        refused(timeline(doc, 3)),
        "The tracked clip must play throughout the insert"
    );
    let mut doc = project();
    doc.tracks[2].clips[0].transition_in = transition("slide_left");
    assert_eq!(refused(timeline(doc, 3)), "The insert is still sliding in");
    let moved = "A layer between the clips changes the framing";
    let mut doc = project();
    let mut middle = doc.tracks[2].clone();
    middle.id = TrackId(4);
    middle.clips = vec![Clip::showing(ClipId(4), SOLID, f(0)..f(12), f(32))];
    doc.tracks.insert(2, middle);
    let insert_index = 4;
    doc.tracks[2].clips[0].transition_in = transition("push_left");
    assert_eq!(refused(timeline(doc.clone(), insert_index)), moved);
    doc.tracks[2].clips[0].transition_in = transition("slide_left");
    timeline(doc.clone(), insert_index)
        .pin_to_track(f(20))
        .unwrap();
    let mut adjusted = doc.clone();
    adjusted.tracks[2].clips[0].content = ClipContent::Adjustment;
    assert_eq!(refused(timeline(adjusted.clone(), insert_index)), moved);
    let layer = &mut adjusted.tracks[2].clips[0];
    layer.transition_in = None;
    layer.effects = vec![effect(8, "transform", &[("scale_percent", 150)])];
    assert_eq!(refused(timeline(adjusted.clone(), insert_index)), moved);
    adjusted.tracks[2].clips[0].effects[0].enabled = false;
    timeline(adjusted, insert_index)
        .pin_to_track(f(20))
        .unwrap();
    doc.tracks[2].clips[0].transition_in = None;
    doc.tracks[2].clips[0].track_matte = Some(TrackMatte {
        track: TrackId(1),
        channel: Default::default(),
        invert: false,
    });
    assert_eq!(
        refused(timeline(doc, insert_index)),
        "The tracked clip is used as a matte"
    );
}

#[test]
fn long_tracks_fit_one_step_or_are_refused_before_history() {
    let long = |frames: i64, motion: &[&str]| {
        let mut mask = effect(7, "mask", &RECTANGLE);
        let zigzag: Vec<_> = (0..frames)
            .map(|at| (at, if at % 2 == 0 { 300_000 } else { -300_000 }))
            .collect();
        for name in motion {
            mask.keyframes.insert(
                (*name).into(),
                curve(&zigzag, KeyframeInterpolation::Linear),
            );
        }
        if motion.is_empty() {
            mask.parameters
                .insert("mask_tx".into(), ParamValue::Integer(9_000));
        }
        let mut doc = layered(mask);
        doc.tracks[1].clips.clear();
        for lane in [0, 2] {
            let clip = &mut doc.tracks[lane].clips[0];
            let effects = std::mem::take(&mut clip.effects);
            *clip = Clip::showing(clip.id, SOLID, f(0)..f(frames), f(0));
            clip.effects = effects;
        }
        doc.duration = f(frames);
        timeline(doc, 2)
    };
    let mut t = long(4_498, &["mask_tx"]);
    one_step(&mut t, |t| t.pin_to_track(f(20)).unwrap());
    assert_eq!(t.pins_at(f(4_497)).unwrap().0[0], 0);
    let mut points = t.pins_at(f(2_000)).unwrap().0;
    points[0] += 1_000;
    one_step(&mut t, |t| t.set_pins(f(2_000), points).unwrap());
    assert_eq!(refused(long(4_499, &["mask_tx"])), TOO_LONG);
    assert_eq!(refused(long(3_000, &["mask_tx", "mask_ty"])), TOO_LONG);
    assert_eq!(refused(long(MAX_FRAMES + 1, &[])), TOO_LONG);
    let mut t = long(20_000, &[]);
    t.pin_to_track(f(20)).unwrap();
    assert!(matches!(t.pins_at(f(19_999)), Some((_, true, false))));
}
