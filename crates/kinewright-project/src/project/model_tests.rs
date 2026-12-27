use super::*;
use crate::{
    operation_actor::{Core, PortableHistory},
    operation_history::Resource,
};
use kinewright_core::{
    ClipId, Command, CompositeId, Effect, EffectId, Event, Keyframe, KeyframeInterpolation,
    MODEL_FLOOR_EFFECT, ModelAsset, ModelAssetId, ModelClip, ModelFloorLook, ModelScreen, OpError,
    Operation, SolidColor, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{
    ModelStore, model_fixture, model_screen_fixture, test_support::TempDirectory,
};

fn import(store: &ModelStore, path: &Path, x: f32) -> ModelAsset {
    let mut bytes = model_fixture();
    let third_x = bytes.len() - 12;
    bytes[third_x..third_x + 4].copy_from_slice(&x.to_le_bytes());
    fs::write(path, bytes).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
}

fn import_screen(store: &ModelStore, path: &Path, right_x: f32) -> ModelAsset {
    let mut bytes = model_screen_fixture();
    let bin_start = bytes.len() - 120;
    assert_eq!(
        f32::from_le_bytes(bytes[bin_start + 12..bin_start + 16].try_into().unwrap()),
        1.0
    );
    bytes[bin_start + 12..bin_start + 16].copy_from_slice(&right_x.to_le_bytes());
    fs::write(path, bytes).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
}

fn floor_effect(id: u64, look: ModelFloorLook) -> Effect {
    Effect {
        id: EffectId(id),
        name: MODEL_FLOOR_EFFECT.into(),
        parameters: look.parameters(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn live(core: &Core) -> std::sync::Arc<Document> {
    core.export_history().unwrap().history().document.clone()
}

fn save(
    core: &Core,
    target: &Path,
    previous: &LutStore,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    let document = live(core);
    let writer = crate::lockfile::acquire_gui_project_lock(target)
        .unwrap()
        .handle;
    write_project_bytes_with_history(
        &serialize_project_document(&document).unwrap(),
        &document,
        &writer,
        Some(previous),
        std::slice::from_ref(core),
    )
}

#[test]
fn save_as_carries_exactly_the_models_available_to_portable_undo_and_redo() {
    let dir = TempDirectory::new("bl1-save-as");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let store = ModelStore::from_lut_store(&old);
    let source = dir.path("triangle.glb");
    let first = import(&store, &source, 0.0);
    let second = import(&store, &source, 0.25);
    let third = import(&store, &source, -0.25);
    let unused = import(&store, &source, 0.5);
    fs::remove_file(source).unwrap();
    let track = TrackId(1);
    let core = Core::for_test(Document {
        tracks: vec![Track {
            id: track,
            name: None,
            kind: TrackKind::Video,
            sync_lock: false,
            clips: vec![],
        }],
        model_assets: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    core.request(Command::Do(Operation::AddModelClip {
        model_asset: first.id,
        track,
        timeline_start: TimeCode(0),
        duration: TimeCode(30),
        effects: vec![],
    }))
    .unwrap();
    for asset in [second.clone(), third.clone()] {
        core.request(Command::Do(Operation::UpdateModelAsset { asset }))
            .unwrap();
    }
    core.request(Command::Undo).unwrap();
    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let portable: PortableHistory = serde_json::from_slice(&wire).unwrap();
    let peer = Core::peer_for_test(portable).unwrap();
    let target = dir.path("copy.kinewright");
    save(&peer, &target, &old).unwrap();
    let (reopened, _, _) = load_document(&target).unwrap();
    assert_eq!(
        reopened.model_assets.as_slice(),
        std::slice::from_ref(&second)
    );
    let clip = &reopened.tracks[0].clips[0];
    assert_eq!(clip.content, ClipContent::Model(first.id.into()));
    let copy = ModelStore::for_project(&target).unwrap();
    assert!(!copy.path_for(&unused.sha256).unwrap().exists());
    fs::rename(old.root(), dir.path("offline")).unwrap();
    copy.verify(&second).unwrap();
    for (command, asset) in [
        (Command::Undo, &first),
        (Command::Redo, &second),
        (Command::Redo, &third),
    ] {
        peer.request(command).unwrap();
        let doc = live(&peer);
        assert_eq!(&doc.tracks[0].clips[0], clip);
        assert_eq!(&doc.model_assets[0], asset);
        copy.verify(&doc.model_assets[0]).unwrap();
    }
}

#[test]
fn save_as_with_only_redo_refuses_conflicts_before_publication() {
    let dir = TempDirectory::new("bl1-redo");
    let project = dir.path("edit.kinewright");
    let old = LutStore::for_project(&project).unwrap();
    let model = import(
        &ModelStore::from_lut_store(&old),
        &dir.path("source.glb"),
        0.0,
    );
    let core = Core::for_test(Document::default()).unwrap();
    core.request(Command::Do(Operation::AddModelAsset {
        asset: model.clone(),
    }))
    .unwrap();
    core.request(Command::Undo).unwrap();
    assert!(live(&core).model_assets.is_empty());
    let target = dir.path("copy.kinewright");
    let copy = ModelStore::for_project(&target).unwrap();
    let path = copy.path_for(&model.sha256).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"other bytes").unwrap();
    assert!(save(&core, &target, &old).is_err());
    assert!(!target.exists());
    assert_eq!(fs::read(&path).unwrap(), b"other bytes");
    fs::remove_file(path).unwrap();
    save(&core, &target, &old).unwrap();
    core.request(Command::Redo).unwrap();
    copy.verify(&live(&core).model_assets[0]).unwrap();
    assert!(
        core.export_history()
            .unwrap()
            .resources()
            .contains(&Resource::Model {
                sha256: model.sha256,
                byte_len: model.byte_len,
            })
    );
}

fn assert_studio_refuses_model_edits(asset: &ModelAsset, screen: ModelScreen, track: Track) {
    use crate::operation_inputs::ManualInputs;
    let inputs = ManualInputs::fixture();
    for op in [
        Operation::AddModelAsset {
            asset: asset.clone(),
        },
        Operation::UpdateModelAsset {
            asset: asset.clone(),
        },
    ] {
        assert!(ManualInputs::imports(std::slice::from_ref(&op)));
        assert!(
            inputs
                .check(&[op])
                .unwrap_err()
                .to_string()
                .contains("Studio")
        );
    }
    let floor = floor_effect(1, ModelFloorLook::default());
    for op in [
        Operation::RemoveModelAsset {
            model_asset: asset.id,
        },
        Operation::AddModelClip {
            model_asset: asset.id,
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        },
        Operation::SetModelScreen {
            clip: ClipId(1),
            screen: Some(screen),
        },
        Operation::SetModelScreen {
            clip: ClipId(1),
            screen: None,
        }
        .inside(CompositeId(1)),
        Operation::InsertEffect {
            clip: ClipId(1),
            index: 1,
            effect: floor.clone(),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: floor,
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: track.clips[0]
                .effects
                .iter()
                .find(|effect| effect.name == kinewright_core::MODEL_EFFECT)
                .unwrap()
                .clone(),
        },
        Operation::AddTrack { track },
    ] {
        assert!(!ManualInputs::imports(std::slice::from_ref(&op)));
        assert_eq!(
            inputs.check(&[op]).unwrap_err(),
            crate::operation_history::Error::StudioModelsUnsupported
        );
    }
}

fn assert_studio_refuses_model_envelope(before: &str) {
    use crate::bundle::{
        BundleError, BundleWriteAdmission, STUDIO_MODELS_UNSUPPORTED, require_studio_document,
    };
    let mut envelope: serde_json::Value = serde_json::from_str(before).unwrap();
    envelope["format_version"] = 3.into();
    envelope["studio"] = serde_json::json!({});
    // Refuse a dangling screened clip even if its catalog was stripped.
    for keep_catalog in [true, false] {
        if !keep_catalog {
            envelope
                .as_object_mut()
                .unwrap()
                .remove("model_assets")
                .unwrap();
        }
        let admission =
            BundleWriteAdmission::from_bytes(None, serde_json::to_vec(&envelope).unwrap()).unwrap();
        assert_eq!(admission.refusal(), Some(STUDIO_MODELS_UNSUPPORTED));
    }
    envelope.as_object_mut().unwrap().remove("studio");
    envelope.as_object_mut().unwrap().remove("format_version");
    let dangling: Document = serde_json::from_value(envelope).unwrap();
    assert!(matches!(
        require_studio_document(&dangling),
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_MODELS_UNSUPPORTED
    ));
}

#[test]
fn studio_refuses_imports_and_model_projects_before_copy_or_activation() {
    use crate::{
        bundle::{BundleError, BundleWriteAdmission, ProjectBundle},
        editing_session::{Ja1EditingSession, OrdinaryCopy},
        storage_budget::StorageLimits,
    };
    let dir = TempDirectory::new("bl1-studio");
    let project = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let asset = import_screen(&store, &dir.path("display.glb"), 1.0);
    let part = asset.parts.as_ref().unwrap()[0].clone();
    let screen = ModelScreen {
        part,
        shot: CompositeId(1),
    };
    let mut document = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut document,
        &[
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![floor_effect(2, ModelFloorLook::default())],
            },
            Operation::SetModelScreen {
                clip: ClipId(1),
                screen: Some(screen.clone()),
            },
        ],
    )
    .unwrap();
    let before = serialize_project_document(&document).unwrap();
    write_project_document(&document, &project, None).unwrap();
    assert_studio_refuses_model_edits(&asset, screen, document.tracks[0].clone());
    let refusal = OrdinaryCopy::prepare(
        dir.root(),
        document.clone().into(),
        None,
        StorageLimits::default(),
    )
    .err()
    .unwrap();
    assert!(refusal.to_string().contains("Studio"));
    let core = Core::for_test(document).unwrap();
    let admission = BundleWriteAdmission::read(&project).unwrap();
    assert!(matches!(
        ProjectBundle::activate(&project, admission, core.history_pool()),
        Err(BundleError::Unsupported(reason)) if reason.contains("model")
    ));
    assert_studio_refuses_model_envelope(&before);
    let durable = TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "bl1-studio-persist",
    );
    let mut session_store =
        crate::bundle_copy::SessionStore::create(durable.root(), StorageLimits::default()).unwrap();
    assert_eq!(
        core.export_history()
            .unwrap()
            .persist(session_store.store_mut(), |_| Ok(None))
            .err()
            .unwrap(),
        crate::operation_history::Error::StudioModelsUnsupported
    );
    assert_eq!(fs::read(&project).unwrap(), before.as_bytes());
    store.verify(&asset).unwrap();
    let empty = Core::for_test(Document::default()).unwrap();
    empty
        .request(Command::Do(Operation::AddModelAsset { asset }))
        .unwrap();
    empty.request(Command::Undo).unwrap();
    assert!(matches!(
        Ja1EditingSession::new(dir.root(), &empty, StorageLimits::default()),
        Err(BundleError::Unsupported(reason)) if reason.contains("model")
    ));
    empty.request(Command::Redo).unwrap();
}

#[test]
fn document_save_as_requires_correct_bytes_without_opening_the_original() {
    let dir = TempDirectory::new("bl1-document");
    let project = dir.path("edit.kinewright");
    let old = LutStore::for_project(&project).unwrap();
    let copy = dir.path("copy.kinewright");
    let store = ModelStore::from_lut_store(&old);
    let asset = import(&store, &dir.path("triangle.glb"), 0.0);
    let doc = Document {
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    assert_eq!(required_format_version(&doc, None), 2);
    write_project_document(&doc, &copy, Some(&old)).unwrap();
    let moved = ModelStore::for_project(&copy).unwrap();
    moved.verify(&asset).unwrap();
    assert_eq!(load_document(&copy).unwrap().0, doc);
    let target = dir.path("refused.kinewright");
    write_project_document(&Document::default(), &target, None).unwrap();
    let original = fs::read(&target).unwrap();
    assert!(!String::from_utf8_lossy(&original).contains("model_assets"));
    fs::remove_file(store.path_for(&asset.sha256).unwrap()).unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    let json = serialize_project_document(&doc).unwrap();
    assert!(write_project_bytes(&json, &Document::default(), &target, Some(&old)).is_err());
    assert_eq!(fs::read(target).unwrap(), original);
}

#[test]
fn save_in_place_with_missing_model_directory_preserves_the_edits() {
    let dir = TempDirectory::new("bl1-missing-folder");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let store = ModelStore::from_lut_store(&old);
    let asset = import(&store, &dir.path("source.glb"), 0.);
    let core = Core::for_test(Document {
        model_assets: vec![asset],
        ..Document::default()
    })
    .unwrap();
    save(&core, &project, &old).unwrap();
    fs::rename(old.root(), dir.path("offline")).unwrap();
    core.request(Command::Do(Operation::AddTrack {
        track: Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        },
    }))
    .unwrap();
    save(&core, &project, &old).unwrap();
    assert_eq!(load_document(&project).unwrap().0, *live(&core));
    let target = dir.path("elsewhere.kinewright");
    assert!(save(&core, &target, &old).is_err());
    assert!(!target.exists());
}

#[test]
fn save_as_copies_branch_documents_and_undone_imports_without_changing_the_live_cut() {
    let dir = TempDirectory::new("bl1-save-branches");
    let before = dir.path("before.kinewright");
    let target = dir.path("after.kinewright");
    let old = LutStore::for_project(&before).unwrap();
    let store = ModelStore::from_lut_store(&old);
    let source = dir.path("branch.glb");
    let first = import(&store, &source, 0.0);
    let second = import(&store, &source, 0.25);
    let unused = import(&store, &source, -0.25);
    let document = Document::default();
    let live = Core::for_test(document.clone()).unwrap();
    let branch = Core::for_test(Document {
        model_assets: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    branch
        .request(Command::Do(Operation::UpdateModelAsset {
            asset: second.clone(),
        }))
        .unwrap();
    branch.request(Command::Undo).unwrap();
    let writer = crate::lockfile::acquire_gui_project_lock(&target)
        .unwrap()
        .handle;
    write_project_bytes_with_history(
        &serialize_project_document(&document).unwrap(),
        &document,
        &writer,
        Some(&old),
        &[live, branch],
    )
    .unwrap();
    fs::rename(old.root(), dir.path("offline")).unwrap();
    let copy = ModelStore::for_project(&target).unwrap();
    copy.verify(&first).unwrap();
    copy.verify(&second).unwrap();
    assert!(!copy.path_for(&unused.sha256).unwrap().exists());
    assert_eq!(load_document(&target).unwrap().0, document);
}

#[test]
#[allow(clippy::too_many_lines)]
fn legacy_plain_model_saves_exact_bytes_and_registers_screen_in_one_reversible_step() {
    let dir = TempDirectory::new("bl1-legacy-register");
    let legacy_path = dir.path("legacy.kinewright");
    let store = ModelStore::for_project(&legacy_path).unwrap();
    let registered = import_screen(&store, &dir.path("display.glb"), 1.0);
    let part = registered.parts.as_ref().unwrap()[0].clone();
    assert!(part.starts_with("Display#"));
    let legacy = ModelAsset {
        parts: None,
        cameras: None,
        ..registered.clone()
    };
    // Real Media store accepts a legacy parts=None, cameras=None record for the stored GLB.
    store.verify(&legacy).unwrap();

    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![legacy.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut doc,
        &[
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: legacy.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![],
            },
        ],
    )
    .unwrap();
    write_project_document(&doc, &legacy_path, None).unwrap();
    let legacy_bytes = fs::read_to_string(&legacy_path).unwrap();
    assert!(
        !legacy_bytes.contains("\"parts\""),
        "legacy model save omits parts"
    );
    assert!(
        !legacy_bytes.contains("\"cameras\""),
        "legacy model save omits cameras"
    );
    let legacy_json: serde_json::Value = serde_json::from_str(&legacy_bytes).unwrap();
    assert_eq!(
        legacy_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": 1})
    );

    let (reopened, _, _) = load_document(&legacy_path).unwrap();
    assert_eq!(reopened, doc);
    assert_eq!(reopened.model_assets[0].parts, None);
    assert_eq!(
        serialize_project_document(&reopened).unwrap(),
        legacy_bytes,
        "re-saving an untouched legacy model project keeps exact wire bytes"
    );

    let core = Core::for_test(reopened).unwrap();
    let screen = ModelScreen {
        part: part.clone(),
        shot: CompositeId(1),
    };
    let set_screen = Operation::SetModelScreen {
        clip: ClipId(1),
        screen: Some(screen.clone()),
    };
    let rev = core.change_id().unwrap().revision;
    assert!(matches!(
        core.request(Command::Do(set_screen.clone())).unwrap(),
        Event::OpRejected {
            error: OpError::ModelPartMissing { clip: ClipId(1), ref part },
            ..
        } if part == &screen.part
    ));
    assert_eq!(core.change_id().unwrap().revision, rev);

    let register_and_show = vec![
        Operation::UpdateModelAsset {
            asset: registered.clone(),
        },
        set_screen,
    ];
    assert!(matches!(
        core.request(Command::DoBatchIfRevision {
            expected: TimelineRevision(rev.0 + 1),
            operations: register_and_show.clone(),
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged { doc: shown, .. } = core
        .request(Command::DoBatchIfRevision {
            expected: rev,
            operations: register_and_show.clone(),
        })
        .unwrap()
    else {
        panic!("registration + SetModelScreen batch rejected");
    };
    assert_eq!(shown.model_assets[0], registered);
    assert_eq!(
        shown.tracks[0].clips[0].content,
        ClipContent::Model(ModelClip::Screen {
            asset: registered.id,
            screen: Box::new(screen.clone()),
        })
    );
    assert_eq!(required_format_version(&shown, None), 2);
    let shown_bytes = serialize_project_document(&shown).unwrap();
    let shown_json: serde_json::Value = serde_json::from_str(&shown_bytes).unwrap();
    assert_eq!(
        shown_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": {"asset": 1, "screen": {"part": part, "shot": 1}}})
    );
    assert_eq!(
        shown_json["model_assets"][0]["parts"],
        serde_json::json!([screen.part])
    );

    let saved_path = dir.path("screen.kinewright");
    let old = LutStore::for_project(&legacy_path).unwrap();
    save(&core, &saved_path, &old).unwrap();
    let (reloaded, _, _) = load_document(&saved_path).unwrap();
    assert_eq!(reloaded, *shown);
    // Ordinary projects do not persist Undo stacks across reopen.
    let fresh = Core::for_test(reloaded).unwrap();
    let Event::DocumentChanged {
        doc: after_undo,
        replayed,
        ..
    } = fresh.request(Command::Undo).unwrap()
    else {
        panic!("fresh undo query");
    };
    assert_eq!(replayed, None);
    assert_eq!(after_undo, shown);

    // In-session Undo reverses registration + screen in one step back to exact legacy bytes.
    let Event::DocumentChanged {
        doc: undone,
        replayed,
        ..
    } = core.request(Command::Undo).unwrap()
    else {
        panic!("undo registration batch");
    };
    assert_eq!(replayed.as_deref(), Some(register_and_show.as_slice()));
    assert_eq!(serialize_project_document(&undone).unwrap(), legacy_bytes);
    let Event::DocumentChanged {
        doc: redone,
        replayed,
        ..
    } = core.request(Command::Redo).unwrap()
    else {
        panic!("redo registration batch");
    };
    assert_eq!(replayed.as_deref(), Some(register_and_show.as_slice()));
    assert_eq!(redone, shown);

    core.request(Command::Do(Operation::SetModelScreen {
        clip: ClipId(1),
        screen: None,
    }))
    .unwrap();
    let cleared = live(&core);
    assert_eq!(
        cleared.tracks[0].clips[0].content,
        ClipContent::Model(registered.id.into())
    );
    assert_eq!(cleared.model_assets[0], registered);
    let cleared_json: serde_json::Value =
        serde_json::from_str(&serialize_project_document(&cleared).unwrap()).unwrap();
    assert_eq!(
        cleared_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": 1})
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn screen_save_as_retains_cross_timeline_models_floor_and_branches() {
    let dir = TempDirectory::new("bl1-screen-save-as");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let store = ModelStore::from_lut_store(&old);
    let source = dir.path("display.glb");
    let first = import_screen(&store, &source, 1.0);
    let second = import_screen(&store, &source, 0.8);
    let third = import_screen(&store, &source, 0.6);
    let unused = import_screen(&store, &source, 0.5);
    let no_uv = import(&store, &dir.path("triangle.glb"), 0.0);
    assert_eq!(first.parts, second.parts);
    assert_eq!(first.parts, third.parts);
    assert_ne!(first.sha256, second.sha256);
    assert_eq!(no_uv.parts, Some(vec![]));
    fs::remove_file(&source).unwrap();

    let part = first.parts.as_ref().unwrap()[0].clone();
    let feed_shot = CompositeId(1);
    let stage_shot = CompositeId(2);
    let unused_shot = CompositeId(3);
    let screen = ModelScreen {
        part: part.clone(),
        shot: feed_shot,
    };
    let floor_look = ModelFloorLook {
        height_basis_points: -150,
        tilt_tenths: 95,
        opacity_basis_points: 5_200,
        softness_basis_points: 850,
    };

    let core = Core::for_test(Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    core.request(Command::DoBatch(vec![
        Operation::AddComposite {
            composite: feed_shot,
            name: "Feed".into(),
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(10),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(feed_shot),
        Operation::AddSolidClip {
            track: TrackId(10),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            color: SolidColor {
                r: 20,
                g: 120,
                b: 220,
            },
        }
        .inside(feed_shot),
        Operation::AddComposite {
            composite: stage_shot,
            name: "Stage".into(),
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(20),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(stage_shot),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(20),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        }
        .inside(stage_shot),
        Operation::AddComposite {
            composite: unused_shot,
            name: "Unused".into(),
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(30),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(unused_shot),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(30),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        }
        .inside(unused_shot),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![floor_effect(2, floor_look)],
        },
    ]))
    .unwrap();
    let doc = live(&core);
    let main_model = doc.tracks[0].clips[0].id;
    let stage_model = doc.composite(stage_shot).unwrap().tracks[0].clips[0].id;
    let unused_model = doc.composite(unused_shot).unwrap().tracks[0].clips[0].id;

    core.request(Command::DoBatch(vec![
        Operation::SetModelScreen {
            clip: main_model,
            screen: Some(screen.clone()),
        },
        Operation::UpsertEffectKeyframe {
            clip: main_model,
            effect: EffectId(2),
            name: "opacity_basis_points".into(),
            key: Keyframe {
                at: TimeCode(15),
                value: 2_000,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        },
        Operation::SetModelScreen {
            clip: stage_model,
            screen: Some(screen.clone()),
        }
        .inside(stage_shot),
        Operation::SetModelScreen {
            clip: unused_model,
            screen: Some(screen.clone()),
        }
        .inside(unused_shot),
        Operation::SetClipEnabled {
            clip: unused_model,
            enabled: false,
        }
        .inside(unused_shot),
    ]))
    .unwrap();

    // Updating to a GLB without the Display surface refuses atomically.
    let before_refusal = live(&core);
    assert!(matches!(
        core.request(Command::Do(Operation::UpdateModelAsset { asset: no_uv }))
            .unwrap(),
        Event::OpRejected {
            error: OpError::ModelPartMissing { part: missing, .. },
            ..
        } if missing == part
    ));
    assert_eq!(live(&core), before_refusal);

    // Updating to a GLB with the same Display part succeeds, then Undo leaves second in Redo.
    core.request(Command::Do(Operation::UpdateModelAsset {
        asset: second.clone(),
    }))
    .unwrap();
    core.request(Command::Undo).unwrap();
    assert_eq!(
        live(&core).model_assets.as_slice(),
        std::slice::from_ref(&first)
    );

    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let portable: PortableHistory = serde_json::from_slice(&wire).unwrap();
    let peer = Core::peer_for_test(portable).unwrap();

    // Open branch holds a third version in its undone history.
    let branch = Core::for_test(live(&peer)).unwrap();
    branch
        .request(Command::Do(Operation::UpdateModelAsset {
            asset: third.clone(),
        }))
        .unwrap();
    branch.request(Command::Undo).unwrap();

    // Saving while opened inside a composite shot writes the main timeline with all screens intact.
    let opened_in_shot = live(&peer).opened_at(stage_shot).unwrap();
    let target = dir.path("copy.kinewright");
    let writer = crate::lockfile::acquire_gui_project_lock(&target)
        .unwrap()
        .handle;
    write_project_bytes_with_history(
        &serialize_project_document(&opened_in_shot).unwrap(),
        &opened_in_shot,
        &writer,
        Some(&old),
        &[peer.clone(), branch],
    )
    .unwrap();

    let copy = ModelStore::for_project(&target).unwrap();
    assert!(!copy.path_for(&unused.sha256).unwrap().exists());
    fs::rename(old.root(), dir.path("offline")).unwrap();
    copy.verify(&first).unwrap();
    copy.verify(&second).unwrap();
    copy.verify(&third).unwrap();

    let (reopened, _, _) = load_document(&target).unwrap();
    assert_eq!(reopened, *live(&peer));
    assert_eq!(reopened.opened, None);
    assert_eq!(
        reopened.tracks[0].clips[0].content.model_screen(),
        Some(&screen)
    );
    assert_eq!(
        ModelFloorLook::of(&reopened.tracks[0].clips[0].effects),
        Some(floor_look)
    );
    assert_eq!(
        reopened.composite(stage_shot).unwrap().tracks[0].clips[0]
            .content
            .model_screen(),
        Some(&screen)
    );
    assert_eq!(
        reopened.composite(unused_shot).unwrap().tracks[0].clips[0]
            .content
            .model_screen(),
        Some(&screen)
    );

    peer.request(Command::Redo).unwrap();
    assert_eq!(
        live(&peer).model_assets.as_slice(),
        std::slice::from_ref(&second)
    );
    copy.verify(&live(&peer).model_assets[0]).unwrap();
    peer.request(Command::Undo).unwrap();
    assert_eq!(
        live(&peer).model_assets.as_slice(),
        std::slice::from_ref(&first)
    );
    copy.verify(&live(&peer).model_assets[0]).unwrap();
}

#[test]
#[allow(clippy::too_many_lines)]
fn damaged_model_screen_and_floor_saves_are_refused_on_load() {
    type Mutation = Box<dyn FnOnce(&mut serde_json::Value)>;

    let dir = TempDirectory::new("bl1-damaged-screen");
    let path = dir.path("screen.kinewright");
    let store = ModelStore::for_project(&path).unwrap();
    let asset = import_screen(&store, &dir.path("display.glb"), 1.0);
    let part = asset.parts.as_ref().unwrap()[0].clone();
    let screen = ModelScreen {
        part: part.clone(),
        shot: CompositeId(1),
    };
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut doc,
        &[
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(10),
                    name: None,
                    kind: TrackKind::Video,
                    sync_lock: true,
                    clips: vec![],
                },
            }
            .inside(CompositeId(1)),
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![floor_effect(2, ModelFloorLook::default())],
            },
            Operation::SetModelScreen {
                clip: ClipId(1),
                screen: Some(screen),
            },
            Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode(40),
                duration: TimeCode(20),
                color: SolidColor { r: 1, g: 2, b: 3 },
            },
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(10),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![],
            }
            .inside(CompositeId(1)),
        ],
    )
    .unwrap();
    write_project_document(&doc, &path, None).unwrap();
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        good["tracks"][0]["clips"][0]["effects"][1]["name"],
        MODEL_FLOOR_EFFECT
    );
    assert_eq!(load_document(&path).unwrap().0, doc);

    let other_part = part.replace("Display", "Glass");
    let mutations: Vec<(&str, Mutation)> = vec![
        (
            "missing parts field for screened clip",
            Box::new(|v| {
                v["model_assets"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("parts");
            }),
        ),
        (
            "empty parts for screened clip",
            Box::new(|v| {
                v["model_assets"][0]["parts"] = serde_json::json!([]);
            }),
        ),
        (
            "wrong part in parts catalog",
            Box::new({
                let other = other_part.clone();
                move |v| {
                    v["model_assets"][0]["parts"] = serde_json::json!([other]);
                }
            }),
        ),
        (
            "null parts field",
            Box::new(|v| {
                v["model_assets"][0]["parts"] = serde_json::Value::Null;
            }),
        ),
        (
            "unsorted parts catalog",
            Box::new({
                let p = part.clone();
                let other = other_part.clone();
                move |v| {
                    v["model_assets"][0]["parts"] = serde_json::json!([other, p]);
                }
            }),
        ),
        (
            "duplicate parts catalog",
            Box::new({
                let p = part.clone();
                move |v| {
                    v["model_assets"][0]["parts"] = serde_json::json!([p, p]);
                }
            }),
        ),
        (
            "unknown field on model asset",
            Box::new(|v| {
                v["model_assets"][0]["extra"] = serde_json::json!(1);
            }),
        ),
        (
            "object model clip without screen",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"] = serde_json::json!({"model": {"asset": 1}});
            }),
        ),
        (
            "object model clip with null screen",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"] =
                    serde_json::json!({"model": {"asset": 1, "screen": null}});
            }),
        ),
        (
            "unknown field on model screen",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"]["model"]["screen"]["extra"] =
                    serde_json::json!(1);
            }),
        ),
        (
            "screen pointing to missing composite",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"]["model"]["screen"]["shot"] =
                    serde_json::json!(99);
            }),
        ),
        (
            "cross-timeline self-cycle inside composite",
            Box::new({
                let p = part;
                move |v| {
                    v["composites"][0]["tracks"][0]["clips"][0]["content"] = serde_json::json!({
                        "model": {"asset": 1, "screen": {"part": p, "shot": 1}}
                    });
                }
            }),
        ),
        (
            "floor opacity out of range",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["parameters"]["opacity_basis_points"] =
                    serde_json::json!(10_001);
            }),
        ),
        (
            "duplicate floor effect on model clip",
            Box::new(|v| {
                let mut second = v["tracks"][0]["clips"][0]["effects"][1].clone();
                second["id"] = serde_json::json!(9);
                v["tracks"][0]["clips"][0]["effects"]
                    .as_array_mut()
                    .unwrap()
                    .push(second);
            }),
        ),
        (
            "floor effect on solid clip",
            Box::new(|v| {
                let floor = v["tracks"][0]["clips"][0]["effects"][1].clone();
                v["tracks"][0]["clips"][1]["effects"] = serde_json::json!([floor]);
            }),
        ),
    ];

    for (label, mutate) in mutations {
        let mut damaged = good.clone();
        mutate(&mut damaged);
        let saved = damaged.to_string();
        fs::write(&path, &saved).unwrap();
        assert!(
            load_document(&path).is_err(),
            "damaged save must be refused: {label}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), saved, "{label}");
    }
}

mod camera;
