use super::*;
use crate::{
    bundle::{
        BundleError, BundleWriteAdmission, ProjectBundle, STUDIO_BLENDER_SCENES_UNSUPPORTED,
        require_studio_document,
    },
    editing_session::{Ja1EditingSession, OrdinaryCopy},
    operation_actor::{Core, PortableHistory},
    operation_history::{
        Error as HistoryError, HistoryPool, OwnerHistory, PoolLimits, Resource, Role,
    },
    operation_inputs::{ManualInputs, requires_blender_scene_store},
    session::{LoadedSidecarSession, SidecarSession},
    sidecar::{SidecarMode, sidecar_path_for_project},
    storage_budget::StorageLimits,
};
use kinewright_core::{
    AssetId, BlenderScene, BlenderSceneId, ClipId, ColorDescription, Command, CompositeId,
    MediaAsset, MediaKind, MediaSourceFingerprint, Operation, Rational, TimeCode, Track, TrackId,
    TrackKind,
    undo::{Error as UndoError, RetentionPolicy, RoleBounds},
};
use kinewright_media::test_support::TempDirectory;

fn scene_path(store: &LutStore, sha256: &str) -> PathBuf {
    store.root().join("scenes").join(format!("{sha256}.blend"))
}

fn store_scene(store: &LutStore, id: u64, title: &str, bytes: &[u8]) -> BlenderScene {
    let sha256 = kinewright_media::sha256_bytes(bytes);
    let path = scene_path(store, &sha256);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    BlenderScene {
        id: BlenderSceneId(id),
        sha256,
        byte_len: bytes.len() as u64,
        title: title.into(),
        source_path: format!("/offline/{title}.blend"),
    }
}

fn verify_scene(store: &LutStore, scene: &BlenderScene, expected: &[u8]) {
    let path = scene_path(store, &scene.sha256);
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.file_type().is_file());
    let actual = fs::read(&path).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual.len() as u64, scene.byte_len);
    assert_eq!(kinewright_media::sha256_bytes(&actual), scene.sha256);
}

fn rendered_media(id: u64, path: &str) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: PathBuf::from(path),
        name: "Rendered take".into(),
        duration: TimeCode(90),
        fps: Rational::new(30, 1).unwrap(),
        kind: MediaKind::Video,
        resolution: Some((1_920, 1_080)),
        source_fingerprint: MediaSourceFingerprint::default(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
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
fn legacy_bytes_format_version_and_ordinary_rendered_media_stay_unchanged() {
    let dir = TempDirectory::new("bl1-scene-legacy");
    let plain_path = dir.path("plain.kinewright");
    let rendered = rendered_media(1, "renders/hero_take.mov");
    let mut plain = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut plain,
        &[
            Operation::AddAsset {
                asset: rendered.clone(),
            },
            Operation::AddClip {
                asset: rendered.id,
                track: TrackId(1),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(60),
            },
        ],
    )
    .unwrap();
    assert_eq!(required_format_version(&plain, None), 1);
    require_studio_document(&plain).unwrap();
    write_project_document(&plain, &plain_path, None).unwrap();
    let plain_bytes = fs::read_to_string(&plain_path).unwrap();
    assert!(!plain_bytes.contains("blender_scenes"));
    assert_eq!(load_document(&plain_path).unwrap().0, plain);

    let scene_project = dir.path("scene.kinewright");
    let store = LutStore::for_project(&scene_project).unwrap();
    let scene = store_scene(&store, 7, "Hero", b"BLENDER-hero-v1");
    let with_scene = Document {
        blender_scenes: vec![scene],
        ..plain
    };
    assert_eq!(required_format_version(&with_scene, None), 2);
    write_project_document(&with_scene, &scene_project, None).unwrap();
    let admission = BundleWriteAdmission::read(&scene_project).unwrap();
    assert_eq!(admission.refusal(), None);
    let (loaded, _, _) = load_document(&scene_project).unwrap();
    assert_eq!(loaded, with_scene);
    assert_eq!(
        loaded.media_pool.as_slice(),
        std::slice::from_ref(&rendered)
    );
    assert_eq!(loaded.tracks[0].clips[0].asset, rendered.id);
}

#[test]
fn damaged_scene_documents_are_refused_on_load_without_modifying_the_file() {
    type Mutation = Box<dyn Fn(&mut serde_json::Value)>;

    let dir = TempDirectory::new("bl1-scene-damaged");
    let path = dir.path("scene.kinewright");
    let store = LutStore::for_project(&path).unwrap();
    let scene = store_scene(&store, 7, "Kitchen", b"BLENDER-kitchen");
    let doc = Document {
        blender_scenes: vec![scene],
        ..Document::default()
    };
    write_project_document(&doc, &path, None).unwrap();
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(load_document(&path).unwrap().0, doc);

    let mutations: Vec<(&str, Mutation)> = vec![
        (
            "unknown permission field",
            Box::new(|v| v["blender_scenes"][0]["scripts_allowed"] = serde_json::json!(true)),
        ),
        (
            "unknown camera field",
            Box::new(|v| v["blender_scenes"][0]["camera"] = serde_json::json!("Camera")),
        ),
        (
            "missing source_path field",
            Box::new(|v| {
                v["blender_scenes"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("source_path");
            }),
        ),
        (
            "zero id",
            Box::new(|v| v["blender_scenes"][0]["id"] = serde_json::json!(0)),
        ),
        (
            "uppercase sha256",
            Box::new(|v| v["blender_scenes"][0]["sha256"] = serde_json::json!("A".repeat(64))),
        ),
        (
            "zero byte_len",
            Box::new(|v| v["blender_scenes"][0]["byte_len"] = serde_json::json!(0)),
        ),
        (
            "oversized byte_len",
            Box::new(|v| {
                v["blender_scenes"][0]["byte_len"] =
                    serde_json::json!(BlenderScene::BYTE_LIMIT + 1);
            }),
        ),
        (
            "blank title",
            Box::new(|v| v["blender_scenes"][0]["title"] = serde_json::json!("   ")),
        ),
        (
            "control character in source_path",
            Box::new(|v| v["blender_scenes"][0]["source_path"] = serde_json::json!("bad\0path")),
        ),
        (
            "duplicate scene id",
            Box::new(|v| {
                let dup = v["blender_scenes"][0].clone();
                v["blender_scenes"].as_array_mut().unwrap().push(dup);
            }),
        ),
        (
            "over project limit",
            Box::new(|v| {
                let template = v["blender_scenes"][0].clone();
                let list = v["blender_scenes"].as_array_mut().unwrap();
                list.clear();
                for id in 1..=(BlenderScene::PROJECT_LIMIT as u64 + 1) {
                    let mut entry = template.clone();
                    entry["id"] = serde_json::json!(id);
                    list.push(entry);
                }
            }),
        ),
    ];

    for (label, mutate) in mutations {
        let mut damaged = good.clone();
        mutate(&mut damaged);
        let saved = damaged.to_string();
        fs::write(&path, &saved).unwrap();
        let admission = BundleWriteAdmission::read(&path).unwrap();
        assert!(
            admission.refusal().is_some(),
            "admission must refuse damaged scene: {label}"
        );
        assert!(
            load_document(&path).is_err(),
            "load_document must refuse damaged scene: {label}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), saved, "{label}");
    }
}

#[test]
fn save_as_carries_exactly_the_scenes_available_to_portable_undo_and_redo() {
    let dir = TempDirectory::new("bl1-scene-save-as");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let first_bytes = b"BLENDER-v1";
    let second_bytes = b"BLENDER-v2-updated";
    let third_bytes = b"BLENDER-v3-redo";
    let unused_bytes = b"BLENDER-unused";
    let first = store_scene(&old, 1, "Room", first_bytes);
    let shared = BlenderScene {
        id: BlenderSceneId(2),
        title: "Room copy".into(),
        ..first.clone()
    };
    let second = BlenderScene {
        id: first.id,
        ..store_scene(&old, 1, "Room v2", second_bytes)
    };
    let third = BlenderScene {
        id: first.id,
        ..store_scene(&old, 1, "Room v3", third_bytes)
    };
    let unused = store_scene(&old, 99, "Unused", unused_bytes);

    let rendered = rendered_media(1, "renders/room_take.mov");
    let mut initial = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        blender_scenes: vec![first.clone(), shared.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut initial,
        &[
            Operation::AddAsset {
                asset: rendered.clone(),
            },
            Operation::AddClip {
                asset: rendered.id,
                track: TrackId(1),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(30),
            },
        ],
    )
    .unwrap();
    let core = Core::for_test(initial).unwrap();
    core.request(Command::Do(Operation::SetBlenderScene {
        scene: second.clone(),
        previous_sha256: Some(first.sha256.clone()),
    }))
    .unwrap();
    core.request(Command::Do(Operation::SetBlenderScene {
        scene: third.clone(),
        previous_sha256: Some(second.sha256.clone()),
    }))
    .unwrap();
    core.request(Command::Undo).unwrap();

    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let portable: PortableHistory = serde_json::from_slice(&wire).unwrap();
    let peer = Core::peer_for_test(portable).unwrap();
    let target = dir.path("copy.kinewright");
    save(&peer, &target, &old).unwrap();

    let (reopened, _, _) = load_document(&target).unwrap();
    assert_eq!(
        reopened.blender_scenes,
        vec![second.clone(), shared.clone()]
    );
    assert_eq!(
        reopened.media_pool.as_slice(),
        std::slice::from_ref(&rendered)
    );
    let clip = reopened.tracks[0].clips[0].clone();
    assert_eq!(clip.id, ClipId(1));

    let copy = LutStore::for_project(&target).unwrap();
    assert!(!scene_path(&copy, &unused.sha256).exists());
    fs::rename(old.root(), dir.path("offline")).unwrap();

    verify_scene(&copy, &second, second_bytes);
    verify_scene(&copy, &shared, first_bytes);
    for (command, expected_scene, expected_bytes) in [
        (Command::Undo, &first, first_bytes.as_slice()),
        (Command::Redo, &second, second_bytes.as_slice()),
        (Command::Redo, &third, third_bytes.as_slice()),
    ] {
        peer.request(command).unwrap();
        let doc = live(&peer);
        assert_eq!(doc.tracks[0].clips[0], clip);
        assert_eq!(doc.media_pool.as_slice(), std::slice::from_ref(&rendered));
        assert_eq!(doc.blender_scenes[0], *expected_scene);
        assert_eq!(doc.blender_scenes[1], shared);
        verify_scene(&copy, &doc.blender_scenes[0], expected_bytes);
        verify_scene(&copy, &doc.blender_scenes[1], first_bytes);
    }
}

#[test]
fn save_as_with_only_redo_refuses_conflicts_before_publication_and_accepts_identical_copy() {
    let dir = TempDirectory::new("bl1-scene-redo");
    let project = dir.path("edit.kinewright");
    let old = LutStore::for_project(&project).unwrap();
    let payload = b"BLENDER-redo-only";
    let scene = store_scene(&old, 1, "Redo", payload);
    let core = Core::for_test(Document::default()).unwrap();
    core.request(Command::Do(Operation::SetBlenderScene {
        scene: scene.clone(),
        previous_sha256: None,
    }))
    .unwrap();
    core.request(Command::Undo).unwrap();
    assert!(live(&core).blender_scenes.is_empty());

    let target = dir.path("copy.kinewright");
    let copy = LutStore::for_project(&target).unwrap();
    let conflict = scene_path(&copy, &scene.sha256);
    fs::create_dir_all(conflict.parent().unwrap()).unwrap();
    fs::write(&conflict, b"other bytes").unwrap();
    assert!(save(&core, &target, &old).is_err());
    assert!(!target.exists());
    assert_eq!(fs::read(&conflict).unwrap(), b"other bytes");

    // Pre-existing identical bytes are verified and accepted idempotently.
    fs::write(&conflict, payload).unwrap();
    save(&core, &target, &old).unwrap();
    assert!(target.is_file());
    verify_scene(&copy, &scene, payload);

    let fresh_target = dir.path("fresh.kinewright");
    save(&core, &fresh_target, &old).unwrap();
    let fresh_copy = LutStore::for_project(&fresh_target).unwrap();
    core.request(Command::Redo).unwrap();
    verify_scene(&fresh_copy, &live(&core).blender_scenes[0], payload);
    assert!(
        core.export_history()
            .unwrap()
            .resources()
            .contains(&Resource::BlenderScene {
                sha256: scene.sha256,
                byte_len: scene.byte_len,
            })
    );
}

#[test]
fn document_and_headless_save_as_verify_scene_bytes_links_and_destination_before_publication() {
    let dir = TempDirectory::new("bl1-scene-verify");
    let project = dir.path("edit.kinewright");
    let old = LutStore::for_project(&project).unwrap();
    let payload = b"BLENDER-verified-bytes";
    let scene = store_scene(&old, 1, "Verified", payload);
    let doc = Document {
        blender_scenes: vec![scene.clone()],
        ..Document::default()
    };

    let copy = dir.path("copy.kinewright");
    write_project_document(&doc, &copy, Some(&old)).unwrap();
    verify_scene(&LutStore::for_project(&copy).unwrap(), &scene, payload);
    assert_eq!(load_document(&copy).unwrap().0, doc);

    // Destination .kinewright-assets occupied by a regular file refuses before writing.
    let blocked = dir.path("blocked.kinewright");
    fs::write(blocked.with_extension("kinewright-assets"), b"not a dir").unwrap();
    assert!(write_project_document(&doc, &blocked, Some(&old)).is_err());
    assert!(!blocked.exists());

    let target = dir.path("refused.kinewright");
    write_project_document(&Document::default(), &target, None).unwrap();
    let original = fs::read(&target).unwrap();
    let stored = scene_path(&old, &scene.sha256);

    // Tampered bytes.
    fs::write(&stored, b"BLENDER-tampered-bytes").unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);

    // Wrong length.
    fs::write(&stored, b"short").unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);

    // Symlink in source store.
    let real = dir.path("real.blend");
    fs::write(&real, payload).unwrap();
    fs::remove_file(&stored).unwrap();
    std::os::unix::fs::symlink(&real, &stored).unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);

    // Hardlink (nlink > 1) in source store.
    fs::remove_file(&stored).unwrap();
    fs::hard_link(&real, &stored).unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);

    // Missing source file, including when write_project_bytes receives a stale empty document.
    fs::remove_file(&stored).unwrap();
    assert!(write_project_document(&doc, &target, Some(&old)).is_err());
    let json = serialize_project_document(&doc).unwrap();
    assert!(write_project_bytes(&json, &Document::default(), &target, Some(&old)).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);
}

#[test]
fn headless_save_as_verifies_and_copies_scenes_and_rolls_back_sidecar_on_missing_scene() {
    let dir = TempDirectory::new("bl1-scene-headless");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let payload = b"BLENDER-headless-bytes";
    let scene = store_scene(&old, 1, "Headless", payload);
    let doc = Document {
        blender_scenes: vec![scene.clone()],
        ..Document::default()
    };
    let stored = scene_path(&old, &scene.sha256);

    let recovery = dir.path("recovery");
    fs::create_dir(&recovery).unwrap();
    let admission = BundleWriteAdmission::read(&project).unwrap();
    let log = std::sync::Arc::new(std::sync::RwLock::new(
        kinewright_core::IncidentLog::with_start(
            std::time::Instant::now(),
            Some(std::time::SystemTime::now()),
        ),
    ));
    let LoadedSidecarSession { mut session, .. } = SidecarSession::load(
        &SidecarMode::Load {
            project_digest: digest_bytes(&fs::read(&project).unwrap()),
        },
        Some(&project),
        log,
        TimelineRevision::default(),
        None,
        None,
    );

    fs::remove_file(&stored).unwrap();
    let headless_missing = dir.path("headless-missing.kinewright");
    assert!(
        crate::headless::save_headless(
            &doc,
            &admission,
            &headless_missing,
            Some(&old),
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .is_err()
    );
    assert!(!headless_missing.exists());
    assert!(
        !sidecar_path_for_project(Some(&headless_missing))
            .unwrap()
            .exists()
    );

    fs::write(&stored, payload).unwrap();
    let headless_ok = dir.path("headless-ok.kinewright");
    crate::headless::save_headless(
        &doc,
        &admission,
        &headless_ok,
        Some(&old),
        &mut session,
        "",
        TimelineRevision::default(),
        &recovery,
        None,
    )
    .unwrap();
    verify_scene(
        &LutStore::for_project(&headless_ok).unwrap(),
        &scene,
        payload,
    );
    assert_eq!(load_document(&headless_ok).unwrap().0, doc);
}

#[test]
fn save_in_place_with_missing_scene_directory_preserves_the_edits() {
    let dir = TempDirectory::new("bl1-scene-missing-folder");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let scene = store_scene(&old, 1, "Offline", b"BLENDER-offline");
    let core = Core::for_test(Document {
        blender_scenes: vec![scene],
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

    let elsewhere = dir.path("elsewhere.kinewright");
    assert!(save(&core, &elsewhere, &old).is_err());
    assert!(!elsewhere.exists());
}

#[test]
fn save_as_copies_branch_scenes_and_undone_imports_without_changing_live_cut() {
    let dir = TempDirectory::new("bl1-scene-branches");
    let before = dir.path("before.kinewright");
    let target = dir.path("after.kinewright");
    let old = LutStore::for_project(&before).unwrap();
    let first_bytes = b"BLENDER-branch-1";
    let second_bytes = b"BLENDER-branch-2";
    let first = store_scene(&old, 1, "Branch 1", first_bytes);
    let second = BlenderScene {
        id: first.id,
        ..store_scene(&old, 1, "Branch 2", second_bytes)
    };
    let unused = store_scene(&old, 2, "Unused", b"BLENDER-branch-unused");

    let document = Document::default();
    let live_core = Core::for_test(document.clone()).unwrap();
    let branch = Core::for_test(Document {
        blender_scenes: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    branch
        .request(Command::Do(Operation::SetBlenderScene {
            scene: second.clone(),
            previous_sha256: Some(first.sha256.clone()),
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
        &[live_core, branch],
    )
    .unwrap();
    fs::rename(old.root(), dir.path("offline")).unwrap();

    let copy = LutStore::for_project(&target).unwrap();
    verify_scene(&copy, &first, first_bytes);
    verify_scene(&copy, &second, second_bytes);
    assert!(!scene_path(&copy, &unused.sha256).exists());
    assert_eq!(load_document(&target).unwrap().0, document);
}

#[test]
fn studio_refuses_blender_scene_edits_envelopes_persistence_and_sessions() {
    let dir = TempDirectory::new("bl1-scene-studio");
    let project = dir.path("edit.kinewright");
    let store = LutStore::for_project(&project).unwrap();
    let payload = b"BLENDER-studio-refuse";
    let scene = store_scene(&store, 1, "Studio", payload);
    let document = Document {
        blender_scenes: vec![scene.clone()],
        ..Document::default()
    };
    let before = serialize_project_document(&document).unwrap();
    write_project_document(&document, &project, None).unwrap();

    let inputs = ManualInputs::fixture();
    let add = Operation::SetBlenderScene {
        scene: scene.clone(),
        previous_sha256: None,
    };
    let update = Operation::SetBlenderScene {
        scene: scene.clone(),
        previous_sha256: Some(scene.sha256.clone()),
    };
    for op in [add.clone(), update, add.clone().inside(CompositeId(1))] {
        assert!(requires_blender_scene_store(&op));
        assert!(ManualInputs::imports(std::slice::from_ref(&op)));
        assert_eq!(
            inputs.check(&[op]).unwrap_err(),
            HistoryError::StudioBlenderScenesUnsupported
        );
    }
    let ordinary = Operation::AddTrack {
        track: Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        },
    };
    assert!(!requires_blender_scene_store(&ordinary));

    let mut envelope: serde_json::Value = serde_json::from_str(&before).unwrap();
    envelope["format_version"] = 3.into();
    envelope["studio"] = serde_json::json!({});
    let studio_admission =
        BundleWriteAdmission::from_bytes(None, serde_json::to_vec(&envelope).unwrap()).unwrap();
    assert_eq!(
        studio_admission.refusal(),
        Some(STUDIO_BLENDER_SCENES_UNSUPPORTED)
    );
    assert!(matches!(
        require_studio_document(&document),
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_BLENDER_SCENES_UNSUPPORTED
    ));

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
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_BLENDER_SCENES_UNSUPPORTED
    ));
    assert_eq!(fs::read(&project).unwrap(), before.as_bytes());
    verify_scene(&store, &scene, payload);

    let durable = TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "bl1-scene-studio-persist",
    );
    let mut session_store =
        crate::bundle_copy::SessionStore::create(durable.root(), StorageLimits::default()).unwrap();
    assert_eq!(
        core.export_history()
            .unwrap()
            .persist(session_store.store_mut(), |_| Ok(None))
            .err()
            .unwrap(),
        HistoryError::StudioBlenderScenesUnsupported
    );

    let undo_only = Core::for_test(Document::default()).unwrap();
    undo_only.request(Command::Do(add)).unwrap();
    undo_only.request(Command::Undo).unwrap();
    assert!(live(&undo_only).blender_scenes.is_empty());
    assert!(matches!(
        Ja1EditingSession::new(dir.root(), &undo_only, StorageLimits::default()),
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_BLENDER_SCENES_UNSUPPORTED
    ));
    undo_only.request(Command::Redo).unwrap();
}

fn sample_scene(id: u64, sha: char) -> BlenderScene {
    BlenderScene {
        id: BlenderSceneId(id),
        sha256: sha.to_string().repeat(64),
        byte_len: 4096,
        title: format!("Scene {id}"),
        source_path: format!("/offline/scene-{id}.blend"),
    }
}

#[test]
fn scene_history_capacity_refusals_preserve_retained_files() {
    let origin = |step: u64| crate::operation_history::CreationOrigin {
        branch: serde_json::from_str(&format!("\"{:032x}\"", 1)).unwrap(),
        batch: serde_json::from_str(&format!("\"{step:032x}\"")).unwrap(),
    };

    // Spare capacity in baseline scene strings counts against document capacity.
    let mut oversized_scene = sample_scene(1, 'a');
    oversized_scene.source_path.reserve(1 << 20);
    let pool = HistoryPool::new(PoolLimits::default());
    let tight = RoleBounds {
        document_live_bytes: 512 << 10,
        decoded_history_bytes: 512 << 10,
        ..RoleBounds::ORDINARY
    };
    let mut doc = Document::default();
    doc.blender_scenes.push(oversized_scene);
    assert!(matches!(
        OwnerHistory::measured(
            &pool,
            Role::Ordinary,
            RetentionPolicy::Fold,
            &origin(1),
            tight,
            || Ok(doc),
        ),
        Err(HistoryError::History(UndoError::DocumentCapacity))
    ));

    // Oversized operation spare capacity refuses atomically without altering retained files.
    let first = sample_scene(1, 'a');
    let mut owner = OwnerHistory::measured(
        &pool,
        Role::Ordinary,
        RetentionPolicy::Fold,
        &origin(1),
        tight,
        || Ok(Document::default()),
    )
    .unwrap();
    owner
        .execute(
            Command::Do(Operation::SetBlenderScene {
                scene: first.clone(),
                previous_sha256: None,
            }),
            origin(2),
            vec![],
            None,
        )
        .unwrap();
    let before_files = owner.resources().blender_scene_files();
    let mut bloated = sample_scene(1, 'b');
    bloated.title.reserve(1 << 20);
    assert_eq!(
        owner.execute(
            Command::Do(Operation::SetBlenderScene {
                scene: bloated,
                previous_sha256: Some(first.sha256.clone()),
            }),
            origin(3),
            vec![],
            None,
        ),
        Err(HistoryError::History(UndoError::Capacity))
    );
    assert_eq!(owner.resources().blender_scene_files(), before_files);
    assert_eq!(owner.history().document().blender_scenes, vec![first]);
}

#[test]
fn max_scene_catalog_updates_and_roundtrips_through_portable_history() {
    let full = Document {
        blender_scenes: (1..=BlenderScene::PROJECT_LIMIT as u64)
            .map(|id| sample_scene(id, 'a'))
            .collect(),
        ..Document::default()
    };
    let core = Core::for_test(full).unwrap();
    let replacement = sample_scene(BlenderScene::PROJECT_LIMIT as u64, 'f');
    core.request(Command::Do(Operation::SetBlenderScene {
        scene: replacement.clone(),
        previous_sha256: Some("a".repeat(64)),
    }))
    .unwrap();
    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let reopened = Core::peer_for_test(serde_json::from_slice(&wire).unwrap()).unwrap();
    assert_eq!(
        live(&reopened).blender_scenes.len(),
        BlenderScene::PROJECT_LIMIT
    );
    assert_eq!(
        live(&reopened).blender_scenes[BlenderScene::PROJECT_LIMIT - 1],
        replacement
    );
    let retained = reopened.export_history().unwrap();
    assert!(retained.resources().contains(&Resource::BlenderScene {
        sha256: "a".repeat(64),
        byte_len: 4096,
    }));
    assert!(retained.resources().contains(&Resource::BlenderScene {
        sha256: "f".repeat(64),
        byte_len: 4096,
    }));
}

#[test]
fn first_save_verifies_existing_scenes_without_a_second_copy() {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = TempDirectory::new("blender-in-place");
    let target = temp.path("first.kinewright");
    let store = LutStore::for_project(&target).unwrap();
    let scene = store_scene(&store, 1, "Cube", b"BLENDER-cube");
    let path = scene_path(&store, &scene.sha256);
    let dir = path.parent().unwrap();
    let mut doc = Document {
        blender_scenes: vec![scene],
        ..Document::default()
    };

    let original = fs::metadata(dir).unwrap().permissions();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
    let saved = write_project_document(&doc, &target, None);
    fs::set_permissions(dir, original).unwrap();
    saved.unwrap();
    assert_eq!(load_document(&target).unwrap().0, doc);

    doc.blender_scenes[0].byte_len += 1;
    assert!(write_project_document(&doc, &target, None).is_err());
    doc.blender_scenes[0].byte_len -= 1;
    fs::write(path, b"BLENDER-edit").unwrap();
    assert!(write_project_document(&doc, &target, None).is_err());
    assert_eq!(load_document(&target).unwrap().0, doc);
}
