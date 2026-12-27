#[path = "support/history_oracle.rs"]
mod history_oracle;

use history_oracle::ApplyHistoryOracle;
use kinewright_core::{
    BatchError, BlenderScene, BlenderSceneId, Command, CompositeId, Document, IncidentSubject,
    OpError, Operation, OperationIdentityEffect, apply_batch, document_support_fields,
    operation_support_fields,
    undo::{self, Error, History, Record, RetentionPolicy, RoleBounds},
};
use serde_json::{Value, json};

fn scene_wire() -> Value {
    json!({
        "id": 7, "sha256": "a".repeat(64), "byte_len": 1024,
        "title": "Kitchen", "source_path": "/offline/kitchen.blend"
    })
}

#[test]
fn set_blender_scene_round_trips_and_adds_the_record() {
    let wire = json!({"SetBlenderScene": {"scene": scene_wire(), "previous_sha256": null}});
    let edit: Operation = serde_json::from_value(wire.clone()).unwrap();
    operation_support_fields(&wire).unwrap();
    assert_eq!(serde_json::to_value(&edit).unwrap(), wire);
    let mut doc = Document::default();
    assert_eq!(edit.incident_subject(), IncidentSubject::Project);
    edit.apply_with_history_oracle(&mut doc).unwrap();
    assert_eq!(
        serde_json::to_value(doc).unwrap()["blender_scenes"],
        json!([scene_wire()])
    );
}

#[test]
fn project_load_preserves_blender_scenes_and_legacy_bytes() {
    let legacy = include_str!("bl1_screen/legacy-model.json").trim_end();
    let original: Document = serde_json::from_str(legacy).unwrap();
    assert_eq!(serde_json::to_string(&original).unwrap(), legacy);
    let mut stored = serde_json::to_value(original).unwrap();
    stored["blender_scenes"] = json!([scene_wire()]);
    let loaded: Document = serde_json::from_value(stored.clone()).unwrap();
    loaded.validate().unwrap();
    document_support_fields(&stored).unwrap();
    assert_eq!(serde_json::to_value(loaded).unwrap(), stored);
}

fn scene(id: u64) -> BlenderScene {
    BlenderScene {
        id: BlenderSceneId(id),
        sha256: "a".repeat(64),
        byte_len: 1024,
        title: "Kitchen".into(),
        source_path: "/offline/kitchen.blend".into(),
    }
}

fn set(scene: BlenderScene, previous_sha256: Option<String>) -> Operation {
    Operation::SetBlenderScene {
        scene,
        previous_sha256,
    }
}

#[test]
fn wire_rejects_missing_fields_and_render_or_permission_state() {
    for field in ["camera", "scripts_allowed", "scripts_ran"] {
        let mut bad = scene_wire();
        bad[field] = json!(true);
        let mut stored = serde_json::to_value(Document::default()).unwrap();
        stored["blender_scenes"] = json!([bad]);
        assert!(document_support_fields(&stored).is_err());
        assert!(serde_json::from_value::<Document>(stored).is_err());
        let edit = json!({"SetBlenderScene":{"scene":bad,"previous_sha256":null}});
        assert!(operation_support_fields(&edit).is_err());
        assert!(serde_json::from_value::<Operation>(edit).is_err());
    }
    let mut incomplete = scene_wire();
    incomplete.as_object_mut().unwrap().remove("source_path");
    for bad in [
        json!({"scene":incomplete,"previous_sha256":null}),
        json!({"scene":scene_wire()}),
        json!({"scene":scene_wire(),"previous_sha256":false}),
        json!({"scene":scene_wire(),"previous_sha256":null,"extra":1}),
    ] {
        let edit = json!({"SetBlenderScene":bad});
        assert!(operation_support_fields(&edit).is_err());
        assert!(serde_json::from_value::<Operation>(edit).is_err());
    }
}

#[test]
fn damaged_scene_fields_fail_on_load_and_edit() {
    for (field, bad) in [
        ("id", json!(0)),
        ("id", json!(1_u64 << 53)),
        ("byte_len", json!(0)),
        ("byte_len", json!((1_u64 << 30) + 1)),
        ("sha256", json!("f".repeat(63))),
        ("sha256", json!("A".repeat(64))),
        ("sha256", json!("g".repeat(64))),
        ("title", json!("")),
        ("title", json!("   ")),
        ("title", json!("é".repeat(129))),
        ("title", json!("bad\u{0085}title")),
        ("source_path", json!("é".repeat(2049))),
        ("source_path", json!("bad\0path")),
    ] {
        let mut value = scene_wire();
        value[field] = bad;
        let mut stored = serde_json::to_value(Document::default()).unwrap();
        stored["blender_scenes"] = json!([value]);
        let loaded: Document = serde_json::from_value(stored).unwrap();
        let error = loaded.validate().unwrap_err();
        assert!(
            matches!(error, OpError::InvalidBlenderScene { .. }),
            "{field}"
        );
        let mut doc = Document::default();
        let edit = set(loaded.blender_scenes[0].clone(), None);
        assert_eq!(edit.apply(&mut doc), Err(error), "{field}");
        assert_eq!(doc, Document::default());
    }
}

#[test]
fn catalog_limits_allow_replacement_at_capacity_and_shared_bytes() {
    let mut doc = Document {
        blender_scenes: (1..=255).map(scene).collect(),
        ..Document::default()
    };
    let mut last = scene((1 << 53) - 1);
    last.byte_len = 1;
    set(last.clone(), None).apply(&mut doc).unwrap();
    let mut updated = last.clone();
    updated.sha256 = "f".repeat(64);
    updated.byte_len = 1 << 30;
    updated.title = "é".repeat(128);
    updated.source_path = "é".repeat(2048);
    set(updated.clone(), Some(last.sha256))
        .apply(&mut doc)
        .unwrap();
    assert_eq!(doc.blender_scenes.len(), 256);
    assert_eq!(doc.blender_scenes[255], updated);
    let before = doc.clone();
    assert_eq!(
        set(scene(256), None).apply(&mut doc),
        Err(OpError::TooManyBlenderScenes)
    );
    assert_eq!(doc, before);
    doc.blender_scenes.push(scene(256));
    assert_eq!(doc.validate(), Err(OpError::TooManyBlenderScenes));
}

#[test]
fn duplicate_missing_and_stale_writes_are_atomic() {
    let first = scene(7);
    let mut second = scene(8);
    second.sha256 = "b".repeat(64);
    let mut doc = Document {
        blender_scenes: vec![first.clone(), second.clone()],
        ..Document::default()
    };
    let before = doc.clone();
    let duplicate = OpError::DuplicateBlenderScene(first.id);
    assert_eq!(
        set(first.clone(), None).apply(&mut doc),
        Err(duplicate.clone())
    );
    let mut damaged = before.clone();
    damaged.blender_scenes.push(first.clone());
    assert_eq!(damaged.validate(), Err(duplicate));
    assert_eq!(
        set(scene(9), Some(first.sha256.clone())).apply(&mut doc),
        Err(OpError::UnknownBlenderScene(BlenderSceneId(9)))
    );
    assert!(matches!(
        set(first.clone(), Some("A".repeat(64))).apply(&mut doc),
        Err(OpError::InvalidBlenderScene { .. })
    ));
    assert_eq!(
        set(first.clone(), Some(second.sha256.clone())).apply(&mut doc),
        Err(OpError::StaleBlenderScene(first.id))
    );
    let update = set(
        BlenderScene {
            id: first.id,
            ..second
        },
        Some(first.sha256),
    );
    assert_eq!(
        apply_batch(&mut doc, &[update.clone(), update]),
        Err(BatchError::OperationFailed {
            op_number: 2,
            error: OpError::StaleBlenderScene(first.id)
        })
    );
    assert_eq!(doc, before);
}

#[test]
fn neither_a_scoped_edit_nor_an_open_shot_can_change_the_catalog() {
    let shot = CompositeId(3);
    let mut doc: Document =
        serde_json::from_str(include_str!("bl1_screen/legacy-model.json")).unwrap();
    let mut opened = doc.opened_at(shot).unwrap();
    let before = doc.clone();
    let before_open = opened.clone();
    let add = set(scene(7), None);
    assert_eq!(
        add.clone().inside(shot).apply(&mut doc),
        Err(OpError::BlenderSceneInComposite)
    );
    assert_eq!(
        add.apply(&mut opened),
        Err(OpError::BlenderSceneInComposite)
    );
    assert_eq!(doc, before);
    assert_eq!(opened, before_open);
}

#[test]
fn saved_history_restores_each_hash_without_changing_rendered_media() {
    let mut cases: Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let original: Document = serde_json::from_value(cases["SplitClip"]["document"].take()).unwrap();
    let mut history = History::new(
        original.clone(),
        RetentionPolicy::Fold,
        RoleBounds::ORDINARY,
    )
    .unwrap();
    let first = scene(7);
    let mut updated = first.clone();
    updated.sha256 = "b".repeat(64);
    updated.title = "Evening".into();
    updated.source_path = "/offline/evening.blend".into();
    updated.byte_len = 2048;
    let update = set(updated.clone(), Some(first.sha256.clone()));
    let mut states = vec![original];
    for (edit, expected) in [(set(first.clone(), None), first), (update.clone(), updated)] {
        let effects = history.execute(Command::Do(edit)).unwrap();
        assert_eq!(
            effects.applied[0].identities,
            [OperationIdentityEffect::default()]
        );
        let mut doc = states[0].clone();
        doc.blender_scenes.push(expected);
        assert_eq!(history.document().as_ref(), &doc);
        states.push(doc);
    }
    assert_eq!(history.undo().len(), 2);
    let before = history.clone();
    assert!(matches!(
        history.execute(Command::Do(update)),
        Err(Error::Batch(BatchError::OperationFailed {
            error: OpError::StaleBlenderScene(_),
            ..
        }))
    ));
    assert_eq!(history, before);
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().as_ref(), &states[1]);
    let bytes = history.record().encode().unwrap();
    let mut reopened = Record::decode(&bytes, RoleBounds::ORDINARY)
        .unwrap()
        .into_history()
        .unwrap();
    for (command, expected) in [(Command::Undo, 0), (Command::Redo, 1), (Command::Redo, 2)] {
        reopened.drop_cache();
        reopened.execute(command).unwrap();
        assert_eq!(reopened.document().as_ref(), &states[expected]);
    }
}

#[test]
fn replay_rejects_damaged_documents_and_stale_redo() {
    let mut doc = Document::default();
    set(scene(7), None).apply(&mut doc).unwrap();
    let mut history = History::new(doc, RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    let mut updated = scene(7);
    updated.sha256 = "b".repeat(64);
    history
        .execute(Command::Do(set(updated, Some("a".repeat(64)))))
        .unwrap();
    history.execute(Command::Undo).unwrap();
    let mut stored = serde_json::to_value(history.record()).unwrap();
    stored["document"]["blender_scenes"][0]["byte_len"] = json!(0);
    assert!(matches!(
        Record::decode(&serde_json::to_vec(&stored).unwrap(), RoleBounds::TASK),
        Err(Error::InvalidDocument(OpError::InvalidBlenderScene { .. }))
    ));
    stored["document"]["blender_scenes"][0]["byte_len"] = json!(1024);
    for key in ["document", "baseline"] {
        stored[key]["blender_scenes"][0]["sha256"] = json!("c".repeat(64));
    }
    assert!(matches!(
        Record::decode(&serde_json::to_vec(&stored).unwrap(), RoleBounds::TASK),
        Err(Error::InvalidRedo(BatchError::OperationFailed {
            error: OpError::StaleBlenderScene(_),
            ..
        }))
    ));
}

#[test]
fn undo_reserves_catalog_growth_and_refuses_one_byte_over_either_document_limit() {
    let base = Document {
        blender_scenes: (1..=128).map(scene).collect(),
        ..Document::default()
    };
    let add = set(scene(129), None);
    let mut history =
        History::new(base.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    history.execute(Command::Do(add.clone())).unwrap();
    let charge = undo::initial_document_charge(history.document()).unwrap();
    assert!(history.document_bound().decoded >= charge.decoded);
    assert!(history.document_bound().encoded >= charge.encoded);
    for (encoded, live, fits) in [
        (charge.encoded, charge.decoded, true),
        (charge.encoded - 1, charge.decoded, false),
        (charge.encoded, charge.decoded - 1, false),
    ] {
        let bounds = RoleBounds {
            document_bytes: encoded,
            document_live_bytes: live,
            ..RoleBounds::TASK
        };
        let mut limited = History::new(base.clone(), RetentionPolicy::NeverFold, bounds).unwrap();
        let before = limited.clone();
        let result = limited.execute(Command::Do(add.clone()));
        if fits {
            result.unwrap();
            assert_eq!(limited.document(), history.document());
        } else {
            assert_eq!(result, Err(Error::DocumentCapacity));
            assert_eq!(limited, before);
        }
    }
}

#[test]
fn spare_scene_and_previous_hash_capacity_counts_against_history_limits() {
    let mut doc = Document::default();
    let mut first = scene(7);
    first.source_path.reserve(1 << 20);
    doc.blender_scenes.push(first);
    let bounds = RoleBounds {
        document_live_bytes: 512 << 10,
        decoded_history_bytes: 512 << 10,
        ..RoleBounds::TASK
    };
    assert!(matches!(
        History::new(doc, RetentionPolicy::NeverFold, bounds),
        Err(Error::DocumentCapacity)
    ));
    let mut history =
        History::new(Document::default(), RetentionPolicy::NeverFold, bounds).unwrap();
    history.execute(Command::Do(set(scene(7), None))).unwrap();
    let before = history.clone();
    let mut previous = "a".repeat(64);
    previous.reserve(1 << 20);
    let mut changed = scene(7);
    changed.title.reserve(1 << 20);
    for op in [
        set(scene(7), Some(previous)),
        set(changed, Some("a".repeat(64))),
    ] {
        assert_eq!(history.execute(Command::Do(op)), Err(Error::Capacity));
        assert_eq!(history, before);
    }
}
