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
    stored["tracks"][0]["clips"][0]["content"] = good.clone();
    clip_support_fields(&stored["tracks"][0]["clips"][0]).unwrap();
    document_support_fields(&stored).unwrap();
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

fn catalog(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| format!("Camera{i:025}@{i:032x}"))
        .collect()
}

#[test]
fn camera_catalog_is_independent_sorted_and_bounded() {
    let mut record = asset();
    record.parts = Some((0..2048).map(|i| format!("{i:031}#{i:032x}")).collect());
    for keys in [vec![], catalog(64)] {
        record.cameras = Some(keys);
        validate_model_asset(&record).unwrap();
        let wire = serde_json::to_value(&record).unwrap();
        assert!(wire["cameras"].is_array());
        assert_eq!(serde_json::from_value::<ModelAsset>(wire).unwrap(), record);
    }
    for keys in [
        catalog(65),
        vec![KEY.into(), KEY.into()],
        vec![KEY.into(), PART.into()],
        vec![KEY.replace("Wide", " Wide")],
        vec![KEY.replace("Wide", &"é".repeat(16))],
        vec![KEY.to_uppercase()],
        vec![KEY.replace('#', ":")],
        vec![KEY[1..KEY.len() - 1].into()],
    ] {
        record.cameras = Some(keys);
        assert!(matches!(
            validate_model_asset(&record),
            Err(OpError::InvalidModelAsset { .. })
        ));
    }
    let mut doc = project();
    for keys in [None, Some(vec![]), Some(vec![KEY.into()])] {
        doc.model_assets[0].cameras = keys;
        assert_eq!(
            select(CLIP, Some(file(PART))).apply(&mut doc),
            Err(OpError::ModelCameraMissing {
                clip: CLIP,
                key: PART.into()
            })
        );
    }
    select(CLIP, Some(file(KEY))).apply(&mut doc).unwrap();
    let bad_screen = Operation::SetModelScreen {
        clip: CLIP,
        screen: Some(ModelScreen {
            part: KEY.into(),
            shot: SHOT,
        }),
    };
    assert_eq!(
        bad_screen.apply(&mut doc),
        Err(OpError::ModelPartMissing {
            clip: CLIP,
            part: KEY.into()
        })
    );
    assert_eq!(
        doc.clip(CLIP).unwrap().content.model_camera(),
        Some(&file(KEY))
    );
}

fn replacement(key: &str) -> ModelAsset {
    let mut changed = asset();
    changed.cameras = Some(vec![key.into()]);
    changed.sha256.replace_range(63.., "b");
    changed
}

#[test]
fn disabled_model_in_an_unused_shot_guards_update_and_load() {
    let outer = CompositeId(4);
    let nested = ClipId(2);
    let mut doc = project();
    apply_batch(
        &mut doc,
        &[
            add_shot(outer),
            track(2).inside(outer),
            place(2, 0).inside(outer),
            set(nested, SHOT).inside(outer),
            Operation::SetClipEnabled {
                clip: nested,
                enabled: false,
            }
            .inside(outer),
        ],
    )
    .unwrap();
    let mut history =
        History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    for key in [KEY.to_owned(), KEY.replace('#', "@")] {
        let mut record = asset();
        record.cameras = Some(vec![key.clone()]);
        let assign = select(nested, Some(file(&key)));
        assert_eq!(assign.apply(&mut doc), Err(OpError::MissingClip(nested)));
        history
            .execute(Command::DoBatch(vec![
                Operation::UpdateModelAsset { asset: record },
                assign.inside(outer),
            ]))
            .unwrap();
        let registered = history.document().clone();
        let mut opened = registered.opened_at(outer).unwrap();
        let content = &opened.clip(nested).unwrap().content;
        assert_eq!(content.model_camera(), Some(&file(&key)));
        assert_eq!(content.pictured_shot(), Some(SHOT));
        assert_eq!(registered.clip(CLIP).unwrap().content.model_camera(), None);
        let before = history.clone();
        assert!(matches!(
            set(nested, outer).apply(&mut opened),
            Err(OpError::CompositeContainsItself(_))
        ));
        let missing = OpError::ModelCameraMissing {
            clip: nested,
            key: key.clone(),
        };
        for keys in [None, Some(vec![]), Some(vec![key.replace("Wide", "Close")])] {
            let mut changed = registered.model_assets[0].clone();
            changed.cameras = keys;
            let mut damaged = opened.clone();
            damaged.model_assets[0] = changed.clone();
            assert_eq!(damaged.validate(), Err(missing.clone()));
            let edit = Operation::UpdateModelAsset { asset: changed };
            assert_eq!(edit.apply(&mut opened), Err(missing.clone()));
            assert!(history.execute(Command::Do(edit.inside(outer))).is_err());
            assert_eq!(history, before);
        }
        let edit = Operation::UpdateModelAsset {
            asset: replacement(&key),
        };
        if key.contains('@') {
            assert_eq!(edit.apply(&mut opened), Err(missing));
            assert!(history.execute(Command::Do(edit)).is_err());
            assert_eq!(history, before);
        } else {
            history.execute(Command::Do(edit)).unwrap();
            assert_eq!(history.document().model_assets[0], replacement(&key));
            history.drop_cache();
            history.execute(Command::Undo).unwrap();
            assert_eq!(history.document(), &registered);
        }
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &doc);
    }
}

#[test]
fn clipboard_keeps_file_cameras_bound_to_the_copied_digest_even_after_id_reuse() {
    for key in [KEY.to_owned(), KEY.replace('#', "@")] {
        let mut doc = project();
        doc.model_assets[0].cameras = Some(vec![key.clone()]);
        apply_batch(&mut doc, &[select(CLIP, Some(file(&key))), set(CLIP, SHOT)]).unwrap();
        let copied = CopiedClips::copy(&doc, &[CLIP].into()).unwrap();
        let paste = |doc: &Document| copied.paste(doc, TimeCode(40), ThreePointMode::Insert);
        let stale = paste(&doc).unwrap().operations;
        select(CLIP, None).apply(&mut doc).unwrap();
        let before = doc.clone();
        let missing = PasteError::Operation(OpError::ModelCameraMissing {
            clip: CLIP,
            key: key.clone(),
        });
        let update = Operation::UpdateModelAsset {
            asset: replacement(&key),
        };
        update.apply(&mut doc).unwrap();
        assert_eq!(
            copied.same_after(&before, &doc, Some(&JournalCommand::Do(update))),
            key == KEY
        );
        if key == KEY {
            let mut pasted = doc.clone();
            apply_batch(&mut pasted, &paste(&doc).unwrap().operations).unwrap();
            let content = &pasted.clip(ClipId(2)).unwrap().content;
            assert_eq!(content.model_camera(), Some(&file(&key)));
            assert_eq!(content.model_screen(), Some(&screen()));
        } else {
            assert_eq!(paste(&doc), Err(missing.clone()));
        }
        let mut recycled = before.clone();
        let replace = vec![
            Operation::DeleteClip { clip: CLIP },
            Operation::RemoveModelAsset { model_asset: MODEL },
            Operation::AddModelAsset {
                asset: replacement(&key),
            },
        ];
        apply_batch(&mut recycled, &replace).unwrap();
        assert!(!copied.same_after(&before, &recycled, Some(&JournalCommand::DoBatch(replace))));
        if key != KEY {
            assert_eq!(paste(&recycled), Err(missing.clone()));
        }
        let mut no_keys = before;
        no_keys.model_assets[0].cameras = Some(vec![]);
        assert_eq!(paste(&no_keys), Err(missing));
        assert!(
            matches!(apply_batch(&mut no_keys, &stale), Err(kinewright_core::BatchError::OperationFailed {
            error: OpError::ModelCameraMissing { key: ref actual, .. }, ..
        }) if actual == &key)
        );
    }
}

#[test]
fn history_charges_the_camera_box_key_and_catalog_against_live_limits() {
    let mut doc = project();
    set(CLIP, SHOT).apply(&mut doc).unwrap();
    let charge = |doc: &Document| undo::initial_document_charge(doc).unwrap().decoded;
    let bare = charge(&doc);
    let keys = catalog(64);
    let camera = file(&keys[63]);
    Operation::UpdateModelAsset {
        asset: ModelAsset {
            cameras: Some(keys),
            ..asset()
        },
    }
    .apply(&mut doc)
    .unwrap();
    let inspected = charge(&doc);
    assert!(inspected - bare >= 64 * (size_of::<String>() as u64 + 64));
    let edit = select(CLIP, Some(camera));
    let mut bound = doc.clone();
    edit.apply(&mut bound).unwrap();
    let assigned = charge(&bound);
    assert!(assigned - inspected >= size_of::<ModelCamera>() as u64 + 64);
    let mut matched = doc.clone();
    select(CLIP, Some(ModelCamera::Matched(MATCH)))
        .apply(&mut matched)
        .unwrap();
    assert!(charge(&matched) - inspected >= size_of::<ModelCamera>() as u64);
    assert!(assigned - charge(&matched) >= 64);

    let limits = RoleBounds {
        document_live_bytes: assigned - 1,
        ..RoleBounds::TASK
    };
    let mut capped = History::new(doc.clone(), RetentionPolicy::NeverFold, limits).unwrap();
    let before = capped.clone();
    assert_eq!(
        capped.execute(Command::Do(edit.clone())),
        Err(undo::Error::DocumentCapacity)
    );
    assert_eq!(capped, before);
    let exact = RoleBounds {
        document_live_bytes: assigned,
        ..limits
    };
    let mut history = History::new(doc, RetentionPolicy::NeverFold, exact).unwrap();
    history.execute(Command::Do(edit)).unwrap();
    assert_eq!(history.document_bound().decoded, assigned);
    assert_eq!(history.document().as_ref(), &bound);
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document().as_ref(), &bound);
}

#[test]
fn command_charge_includes_spare_key_capacity_and_refuses_over_budget_edits() {
    let mut doc = project();
    doc.model_assets[0].cameras = Some(vec![KEY.into()]);
    let mut key = String::with_capacity(32_768);
    key.push_str(KEY);
    let edit = select(CLIP, Some(ModelCamera::File { key }));
    let charge = undo::batch_charge(std::slice::from_ref(&edit)).unwrap();
    assert!(charge.decoded >= 32_768);
    let limits = RoleBounds {
        decoded_history_bytes: charge.decoded - 1,
        ..RoleBounds::TASK
    };
    let mut history = History::new(doc, RetentionPolicy::NeverFold, limits).unwrap();
    let before = history.clone();
    assert_eq!(
        history.execute(Command::Do(edit)),
        Err(undo::Error::Capacity)
    );
    assert_eq!(history, before);
    history
        .execute(Command::Do(select(CLIP, Some(file(KEY)))))
        .unwrap();
}

#[test]
fn maximum_camera_catalog_survives_split_multi_clip_paste_and_history_replay() {
    let mut record = asset();
    let keys = catalog(64);
    let camera = file(&keys[63]);
    record.cameras = Some(keys);
    let ops = vec![
        Operation::UpdateModelAsset { asset: record },
        select(CLIP, Some(camera.clone())),
        set(CLIP, SHOT),
    ];
    let charge = undo::batch_charge(&ops).unwrap();
    assert!(charge.encoded >= 64 * 64);
    assert!(charge.decoded >= 64 * (size_of::<String>() as u64 + 64));
    let mut history = History::new(project(), RetentionPolicy::NeverFold, RoleBounds::TASK)
        .unwrap()
        .with_merge_destination(0)
        .unwrap();
    history.execute(Command::DoBatch(ops)).unwrap();
    let placed = history.document().clone();
    let mut fork = history.fork_with_bounds(RoleBounds::CANDIDATE).unwrap();
    let split = fork
        .execute(Command::Do(Operation::SplitClip {
            clip: CLIP,
            at: TimeCode(20),
        }))
        .unwrap();
    let identity = &split.applied[0].identities[0];
    assert_eq!(
        identity
            .split_parent
            .as_ref()
            .unwrap()
            .content
            .model_camera(),
        Some(&camera)
    );
    assert_eq!(identity.clip_contents[0].1.model_camera(), Some(&camera));
    assert_eq!(identity.split_results.len(), 2);
    for clip in &identity.split_results {
        assert_eq!(clip.content.model_camera(), Some(&camera));
        assert_eq!(clip.content.model_screen(), Some(&screen()));
    }
    let paste_both = |doc: &Document| {
        CopiedClips::copy(doc, &[CLIP, ClipId(2)].into())
            .unwrap()
            .paste(doc, TimeCode(10), ThreePointMode::Insert)
            .unwrap()
    };
    let paste = paste_both(fork.document());
    let mut no_camera = fork.document().as_ref().clone();
    for clip in [CLIP, ClipId(2)] {
        select(clip, None).apply(&mut no_camera).unwrap();
    }
    let baseline = undo::batch_charge(&paste_both(&no_camera).operations).unwrap();
    let with_cameras = undo::batch_charge(&paste.operations).unwrap();
    // Each pasted clip owns a camera box and a 64-byte key. History
    // reserves a 16-byte allocation header for each of those allocations.
    assert_eq!(
        with_cameras.decoded - baseline.decoded,
        2 * (size_of::<ModelCamera>() as u64 + 64 + 2 * 16)
    );
    fork.execute(Command::DoBatch(paste.operations)).unwrap();
    assert_eq!(fork.document().every_clip().count(), 5);
    for clip in fork.document().every_clip() {
        assert_eq!(clip.content.model_camera(), Some(&camera));
        assert_eq!(clip.content.model_screen(), Some(&screen()));
    }
    assert!(
        fork.document_bound().decoded >= undo::document_capacity_bytes(fork.document()).unwrap()
    );
    let bytes = fork.record().encode().unwrap();
    let mut reopened = Record::decode(&bytes, RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.record().encode().unwrap(), bytes);
    for _ in 0..2 {
        reopened.execute(Command::Undo).unwrap();
    }
    assert_eq!(reopened.document(), &placed);
    for _ in 0..2 {
        reopened.execute(Command::Redo).unwrap();
    }
    assert_eq!(reopened.document(), fork.document());
}
