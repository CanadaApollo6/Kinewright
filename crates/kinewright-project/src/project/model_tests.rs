use super::*;
use crate::{
    operation_actor::{Core, PortableHistory},
    operation_history::Resource,
};
use kinewright_core::{
    Command, ModelAsset, ModelAssetId, Operation, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{ModelStore, model_fixture, test_support::TempDirectory};

fn import(store: &ModelStore, path: &Path, x: f32) -> ModelAsset {
    let mut bytes = model_fixture();
    let third_x = bytes.len() - 12;
    bytes[third_x..third_x + 4].copy_from_slice(&x.to_le_bytes());
    fs::write(path, bytes).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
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
    assert_eq!(clip.content, ClipContent::Model(first.id));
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

#[test]
fn studio_refuses_imports_and_model_projects_before_copy_or_activation() {
    use crate::{
        bundle::{BundleError, BundleWriteAdmission, ProjectBundle},
        editing_session::{Ja1EditingSession, OrdinaryCopy},
        operation_inputs::ManualInputs,
        storage_budget::StorageLimits,
    };
    let dir = TempDirectory::new("bl1-studio");
    let project = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let asset = import(&store, &dir.path("triangle.glb"), 0.0);
    let document = Document {
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    let before = serialize_project_document(&document).unwrap();
    write_project_document(&document, &project, None).unwrap();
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
