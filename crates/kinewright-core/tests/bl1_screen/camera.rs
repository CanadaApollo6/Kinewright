use super::*;
use kinewright_core::{MatchedCamera, ModelCamera};

const KEY: &str = "Wide#123456789abcdef0123456789abcdef0";

#[test]
fn camera_and_screen_wire_round_trips_as_one_placement() {
    let camera = json!({"file":{"key":KEY}});
    let mut stored = serde_json::to_value(project()).unwrap();
    stored["model_assets"][0]["cameras"] = json!([KEY]);
    let clip = &mut stored["tracks"][0]["clips"][0];
    clip["content"] = json!({"model":{"asset":7,"camera":camera,"screen":screen()}});
    clip_support_fields(clip).unwrap();
    document_support_fields(&stored).unwrap();
    let doc: Document = serde_json::from_value(stored.clone()).unwrap();
    doc.validate().unwrap();
    assert_eq!(serde_json::to_value(&doc).unwrap(), stored);
}

#[test]
fn camera_operation_requires_a_value_or_explicit_null() {
    for camera in [json!({"file":{"key":KEY}}), json!(null)] {
        let wire = json!({"SetModelCamera":{"clip":1,"camera":camera}});
        operation_support_fields(&wire).unwrap();
        let edit: Operation = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(edit.incident_subject(), IncidentSubject::Clip(CLIP));
        assert_eq!(serde_json::to_value(edit).unwrap(), wire);
    }
}

const MATCH: MatchedCamera = MatchedCamera {
    lens_um: 45_500,
    tilt_mdeg: -12_000,
    yaw_mdeg: -3_500,
    roll_mdeg: 250,
    center_x_ppm: -100_000,
    center_y_ppm: 500_000,
};

fn file(key: &str) -> ModelCamera {
    ModelCamera::File { key: key.into() }
}

fn select(clip: ClipId, camera: Option<ModelCamera>) -> Operation {
    Operation::SetModelCamera { clip, camera }
}

#[test]
fn legacy_screen_and_plain_placements_keep_exact_bytes_after_edit_and_clear() {
    let bytes = include_str!("legacy-model.json").trim_end().as_bytes();
    let mut doc: Document = serde_json::from_slice(bytes).unwrap();
    doc.validate().unwrap();
    assert_eq!(doc.model_asset(MODEL).unwrap().cameras, None);
    assert_eq!(serde_json::to_vec(&doc).unwrap(), bytes);
    for clip in [CLIP, ClipId(2)] {
        select(clip, Some(ModelCamera::Matched(MATCH)))
            .apply(&mut doc)
            .unwrap();
        select(clip, None).apply(&mut doc).unwrap();
    }
    assert_eq!(serde_json::to_vec(&doc).unwrap(), bytes);
}

#[test]
fn invalid_camera_payloads_cannot_fall_back_to_a_screen_or_clear() {
    let mut stored = serde_json::to_value(project()).unwrap();
    let calibration = json!({
        "lens_um":45500, "tilt_mdeg":-12000, "yaw_mdeg":-3500,
        "roll_mdeg":250, "center_x_ppm":-100_000, "center_y_ppm":500_000
    });
    let matched = json!({"matched":calibration});
    let mut extra = calibration.clone();
    extra["pitch"] = json!(3);
    let mut partial = calibration;
    partial.as_object_mut().unwrap().remove("roll_mdeg");
    let good = json!({"model":{"asset":7,"camera":matched}});
    let parsed: ClipContent = serde_json::from_value(good.clone()).unwrap();
    assert_eq!(parsed.model_camera(), Some(&ModelCamera::Matched(MATCH)));
    assert_eq!(serde_json::to_value(parsed).unwrap(), good);
    let edit = json!({"SetModelCamera":{"clip":1,"camera":matched}});
    assert!(
        operation_support_fields(&edit)
            .unwrap()
            .contains("operation.SetModelCamera.camera.matched.center_x_ppm")
    );
    for bad in [
        json!({"matched":extra}),
        json!({"matched":partial}),
        json!({"matched":MATCH,"file":{"key":KEY}}),
        json!({"file":{"key":KEY,"extra":true}}),
        json!({"file":{}}),
        json!({"File":{"key":KEY}}),
        json!({"file":null}),
        json!({}),
    ] {
        let wire = json!({"SetModelCamera":{"clip":1,"camera":bad}});
        assert!(operation_support_fields(&wire).is_err(), "{wire}");
        assert!(serde_json::from_value::<Operation>(wire).is_err());
        let model = json!({"asset":7,"camera":bad,"screen":screen()});
        reject_placement(&mut stored, &model);
    }
    for bad in [
        json!({"clip":1}),
        json!({"camera":null}),
        json!({"clip":1,"camera":null,"extra":0}),
    ] {
        let wire = json!({"SetModelCamera":bad});
        assert!(operation_support_fields(&wire).is_err());
        assert!(serde_json::from_value::<Operation>(wire).is_err());
    }
    for model in [
        json!({"asset":7,"camera":null}),
        json!({"asset":7,"camera":null,"screen":screen()}),
        json!({"asset":7,"camera":matched,"extra":0}),
        json!({"asset":7,"camera":matched,"screen":{"shot":3}}),
        json!({"asset":7,"camera":matched,"screen":{"shot":3,"part":PART,"extra":0}}),
        json!([7, matched, screen()]),
    ] {
        reject_placement(&mut stored, &model);
    }
}

fn reject_placement(stored: &mut serde_json::Value, model: &serde_json::Value) {
    let clip = &mut stored["tracks"][0]["clips"][0];
    clip["content"] = json!({"model":model});
    assert!(
        serde_json::from_value::<ClipContent>(clip["content"].clone()).is_err(),
        "{model}"
    );
    assert!(clip_support_fields(clip).is_err(), "{model}");
    assert!(document_support_fields(stored).is_err(), "{model}");
}

#[test]
fn screen_and_camera_setters_commute_and_undo_independently() {
    let matched = ModelCamera::Matched(MATCH);
    let camera = select(CLIP, Some(matched.clone()));
    let show = set(CLIP, SHOT);
    for camera_first in [true, false] {
        let mut doc = project();
        doc.model_assets[0].cameras = Some(vec![KEY.into()]);
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        let mut edits = [camera.clone(), show.clone()];
        let mut resets = [select(CLIP, None), clear()];
        if !camera_first {
            edits.reverse();
            resets.reverse();
        }
        let mut states = vec![doc];
        for op in edits {
            history.execute(Command::Do(op)).unwrap();
            states.push(history.document().as_ref().clone());
        }
        let content = &history.document().clip(CLIP).unwrap().content;
        assert_eq!(content.model_asset(), Some(MODEL));
        assert_eq!(content.model_screen(), Some(&screen()));
        assert_eq!(content.pictured_shot(), Some(SHOT));
        assert_eq!(content.model_camera(), Some(&matched));
        history
            .execute(Command::Do(select(CLIP, Some(file(KEY)))))
            .unwrap();
        assert_eq!(
            history
                .document()
                .clip(CLIP)
                .unwrap()
                .content
                .model_screen(),
            Some(&screen())
        );
        states.push(history.document().as_ref().clone());
        for op in resets {
            history.execute(Command::Do(op)).unwrap();
            states.push(history.document().as_ref().clone());
        }
        let remaining = &states[4].clip(CLIP).unwrap().content;
        assert_eq!(
            remaining.model_camera(),
            (!camera_first).then(|| file(KEY)).as_ref()
        );
        assert_eq!(remaining.model_screen(), camera_first.then(screen).as_ref());
        assert_eq!(states.last(), states.first());
        for expected in states.iter().rev().skip(1) {
            history.drop_cache();
            history.execute(Command::Undo).unwrap();
            assert_eq!(history.document().as_ref(), expected);
        }
        for expected in states.iter().skip(1) {
            history.execute(Command::Redo).unwrap();
            assert_eq!(history.document().as_ref(), expected);
        }
    }
}

#[test]
fn calibration_bounds_and_non_model_targets_are_checked_atomically() {
    let mut doc = project();
    set(CLIP, SHOT).apply(&mut doc).unwrap();
    for camera in [
        MatchedCamera {
            lens_um: 10_000,
            tilt_mdeg: -85_000,
            yaw_mdeg: -45_000,
            roll_mdeg: -180_000,
            center_x_ppm: -8_000_000,
            center_y_ppm: -8_000_000,
        },
        MatchedCamera {
            lens_um: 300_000,
            tilt_mdeg: 85_000,
            yaw_mdeg: 45_000,
            roll_mdeg: 180_000,
            center_x_ppm: 9_000_000,
            center_y_ppm: 9_000_000,
        },
    ] {
        select(CLIP, Some(ModelCamera::Matched(camera)))
            .apply(&mut doc)
            .unwrap();
    }
    let before = doc.clone();
    for camera in [
        MatchedCamera {
            lens_um: 9_999,
            ..MATCH
        },
        MatchedCamera {
            lens_um: 300_001,
            ..MATCH
        },
        MatchedCamera {
            tilt_mdeg: -85_001,
            ..MATCH
        },
        MatchedCamera {
            yaw_mdeg: 45_001,
            ..MATCH
        },
        MatchedCamera {
            roll_mdeg: -180_001,
            ..MATCH
        },
        MatchedCamera {
            center_x_ppm: -8_000_001,
            ..MATCH
        },
        MatchedCamera {
            center_y_ppm: 9_000_001,
            ..MATCH
        },
    ] {
        let edit = select(CLIP, Some(ModelCamera::Matched(camera)));
        let err = edit.apply(&mut doc).unwrap_err();
        assert!(matches!(err, OpError::InvalidModel { clip: CLIP, .. }));
        let mut raw = serde_json::to_value(&doc).unwrap();
        raw["tracks"][0]["clips"][0]["content"]["model"]["camera"]["matched"] = json!(camera);
        assert_eq!(
            serde_json::from_value::<Document>(raw).unwrap().validate(),
            Err(err)
        );
        assert_eq!(doc, before);
    }
    Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode(40),
        duration: TimeCode(20),
        color: kinewright_core::SolidColor::default(),
    }
    .apply(&mut doc)
    .unwrap();
    for camera in [None, Some(ModelCamera::Matched(MATCH))] {
        assert!(matches!(
            select(ClipId(2), camera).apply(&mut doc),
            Err(OpError::InvalidModel {
                clip: ClipId(2),
                ..
            })
        ));
    }
}
