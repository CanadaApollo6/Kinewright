use super::*;
use kinewright_core::{MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera, ModelShutterLook};

const SHUTTER: EffectId = EffectId(4);
const ANGLE: &str = "shutter_degrees";
const KEY: &str = "Wide#123456789abcdef0123456789abcdef0";

fn shutter(degrees: i64) -> Effect {
    control(SHUTTER.0, MODEL_SHUTTER_EFFECT, ANGLE, degrees)
}

fn at(doc: &Document, clip: ClipId, frame: i64) -> Option<i64> {
    let effects: Vec<_> = doc
        .clip(clip)
        .unwrap()
        .effects
        .iter()
        .map(|effect| effect.evaluated_at(TimeCode(frame)))
        .collect();
    ModelShutterLook::of(&effects).map(|look| look.shutter_degrees)
}

fn camera(clip: ClipId, camera: Option<ModelCamera>) -> Operation {
    Operation::SetModelCamera { clip, camera }
}

fn matched() -> ModelCamera {
    ModelCamera::Matched(MatchedCamera {
        lens_um: 27_500,
        tilt_mdeg: -10_250,
        yaw_mdeg: -3_000,
        roll_mdeg: 150,
        center_x_ppm: 500_000,
        center_y_ppm: 500_000,
    })
}

#[test]
fn shutter_is_a_model_uniform() {
    let descriptor = effect_descriptor("model_shutter").unwrap();
    assert_eq!(descriptor.parameters.len(), 1);
    let parameter = &descriptor.parameters[0];
    assert_eq!(parameter.uniform, EffectUniform::Model);
    assert_eq!(
        (
            parameter.name,
            parameter.min,
            parameter.max,
            parameter.neutral
        ),
        ("shutter_degrees", 0, 360, 0)
    );
}

#[test]
fn static_and_keyed_shutter_obey_the_same_limits_in_sdr_and_hdr() {
    assert_eq!(MODEL_SHUTTER_EFFECT, "model_shutter");
    assert_eq!(
        ModelShutterLook::default().parameters(),
        shutter(0).parameters
    );
    assert!(!kinewright_core::MOTION_EFFECT_NAMES.contains(&MODEL_SHUTTER_EFFECT));
    let set = |value| Operation::SetEffectParam {
        clip: CLIP,
        effect: SHUTTER,
        name: ANGLE.into(),
        value,
    };
    let upsert = |at, value| Operation::UpsertEffectKeyframe {
        clip: CLIP,
        effect: SHUTTER,
        name: ANGLE.into(),
        key: key(at, value),
    };
    for context in [ColorContext::default(), ColorContext::hdr_rec2020()] {
        let mut doc = project();
        doc.color_context = context;
        place(0, vec![shadow()]).apply(&mut doc).unwrap();
        assert_eq!(at(&doc, CLIP, 0), None);
        Operation::AddEffect {
            clip: CLIP,
            effect: shutter(0),
        }
        .apply(&mut doc)
        .unwrap();
        for value in [0, 180, 360] {
            set(ParamValue::Integer(value)).apply(&mut doc).unwrap();
            assert_eq!(at(&doc, CLIP, 0), Some(value));
        }
        for bad in [-1, 361] {
            for change in [set(ParamValue::Integer(bad)), upsert(0, bad)] {
                assert!(matches!(
                    change.apply(&mut doc),
                    Err(OpError::EffectParamOutOfRange { .. })
                ));
            }
        }
        assert!(matches!(
            set(ParamValue::Boolean(false)).apply(&mut doc),
            Err(OpError::InvalidEffectParamType { .. })
        ));
        apply_batch(&mut doc, &[upsert(0, 0), upsert(20, 360)]).unwrap();
        assert_eq!(at(&doc, CLIP, 10), Some(180));
        Operation::RemoveEffect {
            clip: CLIP,
            effect: SHUTTER,
        }
        .apply(&mut doc)
        .unwrap();
        assert_eq!(at(&doc, CLIP, 10), None);
        assert!(ModelFloorLook::of(&doc.clip(CLIP).unwrap().effects).is_some());
    }
}

#[test]
fn only_models_can_copy_a_shutter_and_attributes_leave_cameras_alone() {
    let mut doc = project();
    doc.model_assets[0].cameras = Some(vec![KEY.into()]);
    let file = ModelCamera::File { key: KEY.into() };
    let copy = |to, names| Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: ClipId(to),
        names,
        include_keyframes: true,
    };
    apply_batch(
        &mut doc,
        &[
            place(0, vec![shutter(270)]),
            camera(CLIP, Some(matched())),
            Operation::SetEffectKeyframes {
                clip: CLIP,
                effect: SHUTTER,
                name: ANGLE.into(),
                curve: line(20, 0, 360),
            },
            place(40, vec![]),
            camera(ClipId(2), Some(file.clone())),
            Operation::AddSolidClip {
                track: VIDEO,
                timeline_start: TimeCode(80),
                duration: TimeCode(40),
                color: kinewright_core::SolidColor::default(),
            },
            copy(2, Some(vec![MODEL_SHUTTER_EFFECT.into()])),
            copy(3, None),
        ],
    )
    .unwrap();
    assert_eq!(at(&doc, ClipId(2), 10), Some(180));
    copy(2, None).apply(&mut doc).unwrap();
    assert_eq!(
        doc.clip(ClipId(2)).unwrap().content.model_camera(),
        Some(&file)
    );
    assert!(doc.clip(ClipId(3)).unwrap().effects.is_empty());
    Operation::SetEffectEnabled {
        clip: CLIP,
        effect: SHUTTER,
        enabled: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(at(&doc, CLIP, 10), None);
    let before = doc.clone();
    for op in [
        Operation::AddEffect {
            clip: CLIP,
            effect: Effect {
                id: EffectId(7),
                enabled: false,
                ..shutter(0)
            },
        },
        Operation::AddEffect {
            clip: ClipId(3),
            effect: Effect {
                enabled: false,
                ..shutter(0)
            },
        },
        copy(3, Some(vec![MODEL_SHUTTER_EFFECT.into()])),
    ] {
        assert!(matches!(
            op.apply(&mut doc),
            Err(OpError::InvalidModel { .. })
        ));
        assert_eq!(doc, before);
    }
}

#[test]
fn camera_changes_preserve_keyed_shutter_and_visibility_through_split_trim_and_undo() {
    let mut doc = project();
    doc.model_assets[0].cameras = Some(vec![KEY.into()]);
    let visibility = AutomationCurve {
        motion: None,
        keyframes: [(0, 0), (10, 1), (26, 0), (35, 1)]
            .into_iter()
            .map(|(at, value)| Keyframe {
                interpolation: KeyframeInterpolation::Hold,
                ..key(at, value)
            })
            .collect(),
    };
    apply_batch(
        &mut doc,
        &[
            place(0, vec![shutter(90)]),
            Operation::SetEffectKeyframes {
                clip: CLIP,
                effect: SHUTTER,
                name: ANGLE.into(),
                curve: line(36, 0, 360),
            },
            Operation::SetEffectKeyframes {
                clip: CLIP,
                effect: SHUTTER,
                name: "enabled".into(),
                curve: visibility,
            },
        ],
    )
    .unwrap();
    let mut history =
        History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    for selection in [
        Some(matched()),
        Some(ModelCamera::File { key: KEY.into() }),
        None,
        Some(matched()),
    ] {
        history
            .execute(Command::Do(camera(CLIP, selection)))
            .unwrap();
        assert_eq!(
            history.document().clip(CLIP).unwrap().effects,
            doc.clip(CLIP).unwrap().effects
        );
    }
    let intact = history.document().clone();
    history
        .execute(Command::DoBatch(vec![
            Operation::SplitClip {
                clip: CLIP,
                at: TimeCode(17),
            },
            Operation::TrimClip {
                clip: ClipId(2),
                new_source: TimeCode(20)..TimeCode(38),
            },
        ]))
        .unwrap();
    let cut = history.document().clone();
    for (id, start, end) in [(CLIP, 0, 17), (ClipId(2), 20, 38)] {
        assert_eq!(
            cut.clip(id).unwrap().content.model_camera(),
            Some(&matched())
        );
        for frame in start..end {
            let expected = matches!(frame, 10..=25 | 35..).then_some((frame * 10).min(360));
            assert_eq!(
                at(&cut, id, frame - start),
                expected,
                "source frame {frame}"
            );
        }
    }
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document(), &intact);
    for _ in 0..4 {
        history.execute(Command::Undo).unwrap();
    }
    assert_eq!(history.document().as_ref(), &doc);
    for _ in 0..5 {
        history.execute(Command::Redo).unwrap();
    }
    assert_eq!(history.document(), &cut);
}
