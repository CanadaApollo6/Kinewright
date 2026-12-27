use kinewright_core::{
    ClipContent, ClipId, Command, CompositeId, CopiedClips, Document, IncidentSubject,
    JournalCommand, ModelAsset, ModelAssetId, ModelClip, ModelScreen, OpError, Operation,
    PasteError, ThreePointMode, TimeCode, Track, TrackId, TrackKind, apply_batch,
    clip_support_fields, document_support_fields, operation_support_fields,
    undo::{self, History, Record, RetentionPolicy, RoleBounds},
    validate_model_asset,
};
use serde_json::json;

const PART: &str = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
const MODEL: ModelAssetId = ModelAssetId(7);
const SHOT: CompositeId = CompositeId(3);
const CLIP: ClipId = ClipId(1);

fn screen() -> ModelScreen {
    ModelScreen {
        part: PART.into(),
        shot: SHOT,
    }
}

#[test]
fn model_content_and_required_nullable_edit_are_strict() {
    let plain = ClipContent::Model(MODEL.into());
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"model":7}"#);
    assert_eq!(plain.model_asset(), Some(MODEL));
    assert_eq!(plain.model_screen(), None);
    assert_eq!(plain.pictured_shot(), None);
    let content = ClipContent::Model(ModelClip::Screen {
        asset: MODEL,
        screen: Box::new(screen()),
    });
    let wire = r#"{"model":{"asset":7,"screen":{"part":"Display#abcdabcdabcdabcdabcdabcdabcdabcd","shot":3}}}"#;
    assert_eq!(serde_json::to_string(&content).unwrap(), wire);
    assert_eq!(serde_json::from_str::<ClipContent>(wire).unwrap(), content);
    assert_eq!(content.model_asset(), Some(MODEL));
    assert_eq!(content.model_screen(), Some(&screen()));
    assert_eq!(content.pictured_shot(), Some(SHOT));
    assert_eq!(content.composite(), None);
    assert_eq!(ClipContent::Composite(SHOT).pictured_shot(), Some(SHOT));
    let mut stored = serde_json::to_value(project()).unwrap();
    for bad in [
        json!([7, screen()]),
        json!({"asset":7}),
        json!({"asset":7,"screen":null}),
        json!({"asset":7,"screen":screen(),"extra":0}),
        json!({"asset":7,"screen":{"part":PART,"shot":3,"extra":0}}),
    ] {
        let clip = &mut stored["tracks"][0]["clips"][0];
        clip["content"] = json!({"model":bad});
        assert!(serde_json::from_value::<ClipContent>(clip["content"].clone()).is_err());
        assert!(clip_support_fields(clip).is_err());
        assert!(document_support_fields(&stored).is_err());
    }
    stored["tracks"][0]["clips"][0]["content"] = json!({"model":7});
    document_support_fields(&stored).unwrap();
    stored["model_assets"][0]["extra"] = json!(0);
    assert!(document_support_fields(&stored).is_err());
    for value in [Some(screen()), None] {
        let wire = json!({"SetModelScreen":{"clip":1,"screen":value}});
        let op = Operation::SetModelScreen {
            clip: CLIP,
            screen: value,
        };
        assert_eq!(op.incident_subject(), IncidentSubject::Clip(CLIP));
        operation_support_fields(&wire).unwrap();
        assert_eq!(serde_json::to_value(&op).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Operation>(wire).unwrap(), op);
    }
    for bad in [
        json!({"clip":1}),
        json!({"screen":null}),
        json!({"clip":1,"screen":null,"extra":0}),
    ] {
        let wire = json!({"SetModelScreen":bad});
        assert!(operation_support_fields(&wire).is_err());
        assert!(serde_json::from_value::<Operation>(wire).is_err());
    }
}

const LEGACY: &str = r#"{"id":7,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","title":"Phone","byte_len":144,"source_path":"phone.glb","triangles":4,"animation":"Spin","ignored_extensions":[]}"#;

fn asset() -> ModelAsset {
    let mut asset: ModelAsset = serde_json::from_str(LEGACY).unwrap();
    asset.parts = Some(vec![PART.into()]);
    asset
}

fn add_shot(id: CompositeId) -> Operation {
    Operation::AddComposite {
        composite: id,
        name: format!("Shot {id}"),
    }
}

fn track(id: u64) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
}

fn place(track: u64, start: i64) -> Operation {
    Operation::AddModelClip {
        model_asset: MODEL,
        track: TrackId(track),
        timeline_start: TimeCode(start),
        duration: TimeCode(40),
        effects: vec![],
    }
}

fn set(clip: ClipId, shot: CompositeId) -> Operation {
    Operation::SetModelScreen {
        clip,
        screen: Some(ModelScreen { shot, ..screen() }),
    }
}

fn clear() -> Operation {
    Operation::SetModelScreen {
        clip: CLIP,
        screen: None,
    }
}

fn project() -> Document {
    let mut doc = Document::default();
    apply_batch(
        &mut doc,
        &[
            Operation::AddModelAsset { asset: asset() },
            track(1),
            add_shot(SHOT),
            place(1, 0),
        ],
    )
    .unwrap();
    doc
}

#[test]
fn legacy_model_registration_and_screen_share_one_reversible_step() {
    let mut doc = project();
    let legacy: ModelAsset = serde_json::from_str(LEGACY).unwrap();
    assert_eq!(legacy.parts, None);
    assert_eq!(serde_json::to_string(&legacy).unwrap(), LEGACY);
    doc.model_assets[0] = legacy;
    let old = serde_json::to_vec(&doc).unwrap();
    let mut restored: Document = serde_json::from_slice(&old).unwrap();
    restored.validate().unwrap();
    assert_eq!(serde_json::to_vec(&restored).unwrap(), old);
    let edit = set(CLIP, SHOT);
    assert!(matches!(
        edit.apply(&mut restored),
        Err(OpError::ModelPartMissing { clip: CLIP, .. })
    ));
    assert_eq!(restored, doc);
    let mut history = History::new(doc, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
    let update = Operation::UpdateModelAsset { asset: asset() };
    let before = history.clone();
    assert!(
        history
            .execute(Command::DoBatch(vec![
                update.clone(),
                set(CLIP, CompositeId(99))
            ]))
            .is_err()
    );
    assert_eq!(history, before);
    history
        .execute(Command::DoBatch(vec![update, edit]))
        .unwrap();
    let registered = history.document().clone();
    let wire = serde_json::to_value(registered.as_ref()).unwrap();
    document_support_fields(&wire).unwrap();
    clip_support_fields(&wire["tracks"][0]["clips"][0]).unwrap();
    assert_eq!(
        registered.clip(CLIP).unwrap().content.model_screen(),
        Some(&screen())
    );
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    assert_eq!(
        serde_json::to_vec(history.document().as_ref()).unwrap(),
        old
    );
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document(), &registered);
    history.execute(Command::Do(clear())).unwrap();
    assert_eq!(
        history.document().clip(CLIP).unwrap().content,
        ClipContent::Model(MODEL.into())
    );
}

#[test]
fn catalog_rejects_invalid_prefixes_digests_order_and_duplicates() {
    let suffix = "f".repeat(32);
    let mut record = asset();
    for prefix in [
        "",
        " p",
        "p ",
        "a\n",
        "a\u{7f}b",
        "p#",
        "p@",
        "a\\b",
        "a\"b",
        &"é".repeat(16),
    ] {
        record.parts = Some(vec![format!("{prefix}#{suffix}")]);
        assert!(validate_model_asset(&record).is_err(), "{prefix:?}");
    }
    for parts in [
        vec![format!("P:{suffix}")],
        vec![format!("P#{suffix}f")],
        vec![format!("P#{}", &suffix[1..])],
        vec![format!("P@{}", suffix.to_uppercase())],
        vec![format!("P#{}g", &suffix[1..])],
        vec![PART.into(), PART.into()],
        vec![format!("Z@{suffix}"), PART.into()],
    ] {
        record.parts = Some(parts);
        assert!(matches!(
            validate_model_asset(&record),
            Err(OpError::InvalidModelAsset { .. })
        ));
        let mut doc = project();
        assert!(
            Operation::UpdateModelAsset {
                asset: record.clone()
            }
            .apply(&mut doc)
            .is_err()
        );
        assert_eq!(doc.model_assets, [asset()]);
        doc.model_assets[0] = record.clone();
        assert!(doc.validate().is_err());
    }
    for parts in [vec![], vec![format!("{}x@{suffix}", "é".repeat(15))]] {
        record.parts = Some(parts);
        validate_model_asset(&record).unwrap();
        assert_eq!(
            serde_json::from_value::<ModelAsset>(serde_json::to_value(&record).unwrap()).unwrap(),
            record
        );
    }
}

#[test]
fn maximum_catalog_and_split_observations_fit_bounded_branch_replay() {
    let mut doc = project();
    doc.model_assets[0].parts = None;
    let mut parts: Vec<_> = (0..=2048).map(|i| format!("{i:031}#{i:032x}")).collect();
    let mut record = asset();
    record.parts = Some(parts.clone());
    assert!(validate_model_asset(&record).is_err());
    parts.pop();
    assert_eq!(serde_json::to_vec(&parts).unwrap().len(), 137_217);
    let pick = ModelScreen {
        part: parts[2047].clone(),
        shot: SHOT,
    };
    record.parts = Some(parts);
    validate_model_asset(&record).unwrap();
    let register = Operation::UpdateModelAsset { asset: record };
    let edit = Operation::SetModelScreen {
        clip: CLIP,
        screen: Some(pick.clone()),
    };
    let ops = vec![register, edit];
    let charge = undo::batch_charge(&ops).unwrap();
    assert!(charge.encoded >= 137_217);
    assert!(charge.decoded >= 2048 * 64);
    let mut limits = RoleBounds::TASK;
    limits.operation_bytes = charge.encoded - 1;
    let mut capped = History::new(doc.clone(), RetentionPolicy::NeverFold, limits).unwrap();
    let before = capped.clone();
    assert!(capped.execute(Command::DoBatch(ops.clone())).is_err());
    assert_eq!(capped, before);
    let mut branch = History::new(doc, RetentionPolicy::NeverFold, RoleBounds::TASK)
        .unwrap()
        .with_merge_destination(0)
        .unwrap();
    branch.execute(Command::DoBatch(ops)).unwrap();
    let stored = branch.document().clone();
    let mut fork = branch.fork_with_bounds(RoleBounds::CANDIDATE).unwrap();
    let result = fork
        .execute(Command::Do(Operation::SplitClip {
            clip: CLIP,
            at: TimeCode(10),
        }))
        .unwrap();
    let identity = &result.applied[0].identities[0];
    assert_eq!(
        identity
            .split_parent
            .as_ref()
            .unwrap()
            .content
            .model_screen(),
        Some(&pick)
    );
    assert_eq!(identity.split_results.len(), 2);
    assert!(
        identity
            .split_results
            .iter()
            .all(|clip| clip.content.model_screen() == Some(&pick))
    );
    assert_eq!(identity.clip_contents[0].1.model_screen(), Some(&pick));
    assert_eq!(branch.document(), &stored);
    let plan = CopiedClips::copy(fork.document(), &[CLIP].into())
        .unwrap()
        .paste(fork.document(), TimeCode(17), ThreePointMode::Overwrite)
        .unwrap();
    fork.execute(Command::DoBatch(plan.operations)).unwrap();
    assert_eq!(fork.document().every_clip().count(), 4);
    assert!(
        fork.document()
            .every_clip()
            .all(|clip| clip.content.model_screen() == Some(&pick))
    );
    assert!(
        fork.document_bound().decoded >= undo::document_capacity_bytes(fork.document()).unwrap()
    );
    let bytes = fork.record().encode().unwrap();
    let mut reopened = Record::decode(&bytes, RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.document(), fork.document());
    assert_eq!(reopened.record().encode().unwrap(), bytes);
    for _ in 0..2 {
        reopened.execute(Command::Undo).unwrap();
    }
    assert_eq!(reopened.document(), &stored);
    for _ in 0..2 {
        reopened.execute(Command::Redo).unwrap();
    }
    let mut expected = fork.record();
    expected.position += 4;
    assert_eq!(
        reopened.record().encode().unwrap(),
        expected.encode().unwrap()
    );
}

#[test]
fn update_checks_disabled_models_inside_unused_shots_and_preserves_history_on_failure() {
    let mut doc = project();
    let outer = CompositeId(4);
    let nested = ClipId(2);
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
    let opened = doc.opened_at(outer).unwrap();
    assert_eq!(
        opened.clip(nested).unwrap().content.model_screen(),
        Some(&screen())
    );
    assert_eq!(doc.clip(CLIP).unwrap().content.model_screen(), None);
    assert_eq!(doc.model_asset_references(MODEL), [CLIP, nested]);
    let mut history =
        History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    for parts in [
        None,
        Some(vec![]),
        Some(vec![PART.replace("Display", "Glass")]),
    ] {
        let mut replacement = asset();
        replacement.parts = parts;
        let mut damaged = opened.clone();
        damaged.model_assets[0] = replacement.clone();
        let err = damaged.validate().unwrap_err();
        assert_eq!(
            err,
            OpError::ModelPartMissing {
                clip: nested,
                part: PART.into()
            }
        );
        assert!(err.to_string().contains(PART));
        let before = history.clone();
        let op = Operation::UpdateModelAsset { asset: replacement };
        assert_eq!(op.apply(&mut doc), Err(err));
        assert!(history.execute(Command::Do(op.inside(outer))).is_err());
        assert_eq!(history, before);
    }
    let mut replacement = asset();
    replacement.sha256 = "b".repeat(64);
    let update = Operation::UpdateModelAsset { asset: replacement };
    history.execute(Command::Do(update)).unwrap();
    assert_eq!(history.document().model_assets[0].sha256, "b".repeat(64));
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().as_ref(), &doc);
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document().model_assets[0].sha256, "b".repeat(64));
    assert_eq!(
        history
            .document()
            .every_clip()
            .find(|clip| clip.id == nested)
            .unwrap()
            .content
            .model_screen(),
        Some(&screen())
    );
}

#[test]
fn pasted_screens_require_current_parts_and_file_specific_keys_require_the_original_hash() {
    for stable in [true, false] {
        let mut doc = project();
        let part = if stable {
            PART.into()
        } else {
            PART.replace('#', "@")
        };
        doc.model_assets[0].parts = Some(vec![part.clone()]);
        let attached = ModelScreen { part, shot: SHOT };
        Operation::SetModelScreen {
            clip: CLIP,
            screen: Some(attached.clone()),
        }
        .apply(&mut doc)
        .unwrap();
        let copied = CopiedClips::copy(&doc, &[CLIP].into()).unwrap();
        let paste = |doc: &Document| copied.paste(doc, TimeCode(40), ThreePointMode::Insert);
        let stale = paste(&doc).unwrap().operations;
        let mut changed = doc.model_assets[0].clone();
        changed.sha256 = "b".repeat(64);
        let update = Operation::UpdateModelAsset { asset: changed };
        if !stable {
            let before = doc.clone();
            assert!(matches!(
                update.apply(&mut doc),
                Err(OpError::ModelPartMissing { clip: CLIP, .. })
            ));
            assert_eq!(doc, before);
        }
        clear().apply(&mut doc).unwrap();
        let before = doc.clone();
        update.apply(&mut doc).unwrap();
        assert_eq!(
            copied.same_after(&before, &doc, Some(&JournalCommand::Do(update))),
            stable
        );
        assert!(!copied.same_after(&before, &doc, None));
        assert!(!copied.same_after(&doc, &before, Some(&JournalCommand::Undo)));
        let missing = PasteError::Operation(OpError::ModelPartMissing {
            clip: CLIP,
            part: attached.part.clone(),
        });
        if stable {
            let mut destination = doc.clone();
            apply_batch(&mut destination, &paste(&doc).unwrap().operations).unwrap();
            assert_eq!(
                destination.clip(ClipId(2)).unwrap().content.model_screen(),
                Some(&attached)
            );
        } else {
            assert_eq!(paste(&doc), Err(missing.clone()));
        }
        let mut recycled = before.clone();
        let replace = vec![
            Operation::DeleteClip { clip: CLIP },
            Operation::RemoveModelAsset { model_asset: MODEL },
            Operation::AddModelAsset {
                asset: doc.model_assets[0].clone(),
            },
        ];
        apply_batch(&mut recycled, &replace).unwrap();
        assert!(!copied.same_after(&before, &recycled, Some(&JournalCommand::DoBatch(replace))));
        if !stable {
            assert_eq!(paste(&recycled), Err(missing.clone()));
        }
        doc.model_assets[0] = before.model_assets[0].clone();
        doc.model_assets[0].parts = Some(vec![]);
        assert_eq!(paste(&doc), Err(missing));
        assert!(
            matches!(apply_batch(&mut doc, &stale), Err(kinewright_core::BatchError::OperationFailed {
            error: OpError::ModelPartMissing { ref part, .. }, ..
        }) if part == &attached.part)
        );
        doc.model_assets[0] = before.model_assets[0].clone();
        Operation::RemoveComposite { composite: SHOT }
            .apply(&mut doc)
            .unwrap();
        assert_eq!(paste(&doc), Err(PasteError::MissingShot));
        assert!(matches!(
            apply_batch(&mut doc, &stale),
            Err(kinewright_core::BatchError::OperationFailed {
                error: OpError::MissingComposite(SHOT),
                ..
            })
        ));
    }
}

#[path = "bl1_screen/graph.rs"]
mod graph;

#[path = "bl1_screen/camera.rs"]
mod camera;
