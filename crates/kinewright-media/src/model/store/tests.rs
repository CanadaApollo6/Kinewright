use super::*;
use crate::{sha256_bytes, test_support::TempDirectory};
use std::{fs, os::unix::fs::symlink};

#[test]
fn only_canonical_digests_name_files_in_the_project_store() {
    let dir = TempDirectory::new("model-names");
    let project = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let hash = "ab".repeat(32);
    assert_eq!(
        store.path_for(&hash).unwrap(),
        project
            .with_extension("kinewright-assets")
            .join("models")
            .join(format!("{hash}.glb"))
    );
    for invalid in ["../x".into(), hash.to_uppercase(), "a".repeat(63)] {
        assert!(store.path_for(&invalid).is_err());
    }
}

#[test]
fn selected_source_changes_only_affect_the_digest_check() {
    let dir = TempDirectory::new("model-provenance");
    let source = dir.path("source.glb");
    let store = ModelStore::for_project(&dir.path("a.kinewright")).unwrap();
    fs::write(&source, b"old").unwrap();
    let asset = ModelAsset {
        id: ModelAssetId(1),
        title: "source".into(),
        source_path: source.to_str().unwrap().into(),
        byte_len: 3,
        sha256: sha256_bytes(b"old"),
        cameras: None,
        parts: None,
        triangles: 1,
        animation: None,
        ignored_extensions: Vec::new(),
    };
    assert!(!store.source_changed(&asset).unwrap());
    fs::write(&source, b"new").unwrap();
    assert!(store.source_changed(&asset).unwrap());
    assert!(store.verify(&asset).is_err());
    assert!(matches!(
        store.load(&asset, &|| true),
        Err(MediaError::Cancelled)
    ));
    fs::remove_file(&source).unwrap();
    assert!(!store.source_changed(&asset).unwrap());
}

#[test]
fn only_explicitly_accessible_regular_glbs_can_be_imported() {
    let dir = TempDirectory::new("model-refuse");
    let project = dir.path("a.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let source = dir.path("source.glb");
    let link = dir.path("link.glb");
    fs::write(&source, b"not a model").unwrap();
    symlink(&source, &link).unwrap();
    for invalid in [&link, &source, &dir.path("missing.glb")] {
        assert!(store.import(invalid, ModelAssetId(1)).is_err());
    }
    fs::File::create(&source)
        .unwrap()
        .set_len(kinewright_core::MODEL_BYTE_LIMIT + 1)
        .unwrap();
    assert!(store.import(&source, ModelAssetId(1)).is_err());
    assert!(!project.with_extension("kinewright-assets").exists());
}

#[test]
fn imports_are_content_addressed_and_load_checks_the_record_and_stored_bytes() {
    let dir = TempDirectory::new("model-import");
    let store = ModelStore::for_project(&dir.path("a.kinewright")).unwrap();
    let source = dir.path("Triangle.GLB");
    let bytes = crate::model_fixture();
    fs::write(&source, &bytes).unwrap();
    let asset = store.import(&source, ModelAssetId(7)).unwrap();
    assert_eq!(asset.id, ModelAssetId(7));
    assert_eq!(asset.title, "Triangle");
    assert_eq!(asset.parts, Some(vec![]));
    assert_eq!(asset.triangles, 1);
    assert_eq!(asset.sha256, sha256_bytes(&bytes));
    assert_eq!(asset.byte_len, bytes.len() as u64);
    let stored = store.path_for(&asset.sha256).unwrap();
    assert_eq!(fs::read(&stored).unwrap(), bytes);
    assert_eq!(store.import(&source, asset.id).unwrap(), asset);
    fs::remove_file(&source).unwrap();
    assert_eq!(store.load(&asset, &|| false).unwrap().triangles, 1);
    for change in 0..4 {
        let mut wrong = asset.clone();
        match change {
            0 => wrong.triangles += 1,
            1 => wrong.animation = Some("Spin".into()),
            2 => wrong.ignored_extensions.push("OPTIONAL".into()),
            _ => wrong.byte_len -= 1,
        }
        assert!(store.verify(&wrong).is_err());
    }
    let mut changed = bytes.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&stored, &changed).unwrap();
    fs::write(&source, &bytes).unwrap();
    assert!(store.verify(&asset).is_err());
    assert!(store.import(&source, asset.id).is_err());
    assert_eq!(fs::read(&stored).unwrap(), changed);
    assert_eq!(fs::read_dir(stored.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn sidecar_links_and_owned_export_cannot_open_models() {
    let dir = TempDirectory::new("model-links");
    let project = dir.path("a.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let source = dir.path("Triangle.glb");
    fs::write(&source, crate::model_fixture()).unwrap();
    let id = ModelAssetId(7);
    let wrong_ext = dir.path("Triangle.bin");
    fs::copy(&source, &wrong_ext).unwrap();
    assert!(store.import(&wrong_ext, id).is_err());
    assert!(store.import(&source, ModelAssetId(0)).is_err());
    let root = project.with_extension("kinewright-assets");
    let outside = dir.path("elsewhere");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &root).unwrap();
    assert!(store.import(&source, id).is_err());
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    symlink(&outside, root.join("models")).unwrap();
    assert!(store.import(&source, id).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(root.join("models")).unwrap();
    let asset = store.import(&source, id).unwrap();
    {
        let _guard = crate::locator::DenyLocatorOpens::enter();
        assert!(store.import(&source, id).is_err());
        assert!(store.verify(&asset).is_err());
        assert!(store.source_changed(&asset).is_err());
    }
    let path = store.path_for(&asset.sha256).unwrap();
    fs::remove_file(&path).unwrap();
    symlink(&source, &path).unwrap();
    assert!(store.verify(&asset).is_err());
    assert!(store.import(&source, id).is_err());
    assert!(path.is_symlink());
    assert!(store.stamp(&asset).is_err());
    fs::remove_file(&path).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, &path, rustix::fs::Mode::RWXU).unwrap();
    assert!(store.stamp(&asset).is_err());
    assert!(store.verify(&asset).is_err());
    assert!(store.import(&path, id).is_err());
}

#[test]
fn changed_file_identity_and_revocation_refuse_otherwise_valid_bytes() {
    let dir = TempDirectory::new("model-replacement");
    let store = ModelStore::for_project(&dir.path("a.kinewright")).unwrap();
    let source = dir.path("triangle.glb");
    fs::write(&source, crate::model_fixture()).unwrap();
    let asset = store.import(&source, ModelAssetId(1)).unwrap();
    let stored = store.path_for(&asset.sha256).unwrap();
    let original = store.stamp(&asset).unwrap();
    let replacement = dir.path("replacement.glb");
    fs::copy(&stored, &replacement).unwrap();
    let (folder, file) = store.stored(stored.file_name().unwrap()).unwrap();
    let cancelled = || {
        if replacement.exists() {
            fs::rename(&replacement, &stored).unwrap();
        }
        false
    };
    assert!(files::read(&folder, stored.file_name().unwrap(), file, &cancelled).is_err());
    assert_ne!(store.stamp(&asset).unwrap(), original);
    store.verify(&asset).unwrap();

    let origin = kinewright_core::MediaSourceOrigin::new_project();
    let grant = origin.legacy_media().unwrap();
    let _authority = crate::locator::LocatorAuthority::enter(&grant);
    origin.revoke_legacy_media();
    assert!(store.stamp(&asset).is_err());
    assert!(store.import(&source, asset.id).is_err());
    assert!(store.source_changed(&asset).is_err());
    assert!(store.verify(&asset).is_err());
}

#[test]
fn the_stored_glb_defines_the_catalog_and_accepts_an_older_record() {
    let dir = TempDirectory::new("model-surfaces");
    let store = ModelStore::for_project(&dir.path("saved.kinewright")).unwrap();
    let source = dir.path("display.glb");
    fs::write(&source, crate::model_screen_fixture()).unwrap();
    let mut asset = store.import(&source, ModelAssetId(11)).unwrap();
    fs::remove_file(&source).unwrap();
    let keys = store.load(&asset, &|| false).unwrap().screen_parts();
    assert_eq!(keys.len(), 1);
    assert!(keys[0].starts_with("Display#"));
    assert_eq!(asset.parts.as_ref(), Some(&keys));
    asset.parts = None;
    assert_eq!(store.load(&asset, &|| false).unwrap().screen_parts(), keys);
    for incorrect in [Vec::new(), vec![keys[0].replace("Display", "Lens")]] {
        asset.parts = Some(incorrect);
        validate_model_asset(&asset).unwrap();
        assert!(store.verify(&asset).is_err());
    }
}

#[test]
fn import_identifies_the_camera_and_a_forged_catalog_cannot_describe_the_saved_copy() {
    let dir = TempDirectory::new("model-cameras");
    let store = ModelStore::for_project(&dir.path("saved.kinewright")).unwrap();
    let source = dir.path("display.glb");
    fs::write(&source, crate::model_camera_fixture()).unwrap();
    let mut asset = store.import(&source, ModelAssetId(1)).unwrap();
    fs::remove_file(&source).unwrap();
    let cameras = asset.cameras.take().expect("inspected at import");
    assert_eq!(cameras.len(), 1);
    assert!(cameras[0].starts_with("Dolly#"));
    assert!(asset.parts.as_ref().unwrap()[0].starts_with("Display#"));
    store.verify(&asset).unwrap();
    for keys in [vec![], vec![cameras[0].replace("Dolly", "Other")]] {
        asset.cameras = Some(keys);
        validate_model_asset(&asset).unwrap();
        assert!(
            matches!(store.verify(&asset), Err(MediaError::Backend(error)) if error.contains("scene metadata"))
        );
    }
    asset.cameras = Some(cameras);
    store.verify(&asset).unwrap();
    fs::write(&source, crate::model_fixture()).unwrap();
    let plain = store.import(&source, ModelAssetId(2)).unwrap();
    assert_eq!(plain.cameras, Some(vec![]));
}
