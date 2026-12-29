use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{ClipContent, CompositeId, Document, Operation, TimeCode};
use kinewright_media::{ModelStore, model_fixture, test_support::TempDirectory};

use crate::{
    app::{KinewrightApp, tests::wait_for_worker},
    graphic_copy_ui::tests::{Bench, button},
    shapes_ui::tests::{PLATE, project},
};

fn saved(dir: &TempDirectory, mut document: Document) -> Bench {
    document.resolution = (160, 90);
    let mut bench = Bench::on(document);
    bench
        .app
        .write_project(&dir.path("edit.kinewright"))
        .unwrap();
    bench
}

fn triangle(dir: &TempDirectory) -> PathBuf {
    let path = dir.path("Triangle.GLB");
    std::fs::write(&path, model_fixture()).unwrap();
    path
}

fn change(path: &Path) {
    let mut glb = model_fixture();
    // Move the tip of the triangle but leave its bounding box unchanged.
    let tip = glb.len() - 12;
    glb[tip..tip + 4].copy_from_slice(&0.85_f32.to_le_bytes());
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap());
    let extra = br#""extensionsUsed":["VENDOR_finish"],"#;
    let mut add = extra.to_vec();
    add.resize(add.len().next_multiple_of(4), b' ');
    let len = u32::try_from(add.len()).unwrap();
    glb.splice(21..21, add);
    let total = u32::try_from(glb.len()).unwrap();
    glb[8..12].copy_from_slice(&total.to_le_bytes());
    glb[12..16].copy_from_slice(&(json_len + len).to_le_bytes());
    std::fs::write(path, glb).unwrap();
}

fn until(bench: &mut Bench, ready: impl Fn(&Bench) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        bench.settle();
        bench.frame(Vec::new(), KinewrightApp::media_bin);
        if ready(bench) {
            return;
        }
        assert!(Instant::now() < deadline, "{}", bench.app.status);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn import(bench: &mut Bench, path: &Path) {
    bench.app.import_media_path(path.to_owned());
    until(bench, |b| b.shows("Triangle"));
}

#[test]
fn glb_needs_a_saved_local_project_before_probing() {
    let mut bench = Bench::on(project());
    let before = bench.document();
    bench.app.import_media_path("Triangle.GLB".into());
    assert!(bench.app.status.contains("Save"), "{}", bench.app.status);
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn mixed_drop_places_only_the_picture_and_keeps_each_model_in_the_bin() {
    let dir = TempDirectory::new("model-mixed");
    let mut bench = saved(&dir, project());
    let png = dir.path("still.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 0, 0, 255]))
        .save(&png)
        .unwrap();
    let other = dir.path("Other.glb");
    change(&other);
    let cube = dir.path("look.cube");
    std::fs::write(
        &cube,
        "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
    )
    .unwrap();
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        dropped_files: [triangle(&dir), png, other, cube]
            .into_iter()
            .map(|path| egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| bench.app.handle_look_drop_input(ui.ctx()));
    until(&mut bench, |b| {
        let doc = b.document();
        doc.model_assets.len() == 2 && doc.lut_assets.len() == 1 && doc.every_clip().count() == 2
    });
    let doc = bench.document();
    assert_eq!(doc.media_pool.len(), 1);
    assert_eq!(doc.model_assets[0].title, "Triangle");
    assert_eq!(doc.model_assets[1].title, "Other");
    assert!(bench.shows("VENDOR_finish"));
    assert!(
        !doc.every_clip()
            .any(|clip| matches!(clip.content, ClipContent::Model(_)))
    );
    doc.validate().unwrap();
}

fn editor(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    ui.allocate_ui(egui::vec2(300.0, 350.0), |ui| app.media_bin(ui));
    app.timeline(ui);
}

fn endpoints(bench: &mut Bench) -> (egui::Pos2, egui::Pos2) {
    bench.screen = egui::vec2(1800.0, 900.0);
    for _ in 0..3 {
        bench.frame(Vec::new(), editor);
    }
    let from = bench.rect("model_card").unwrap().center();
    let canvas = bench.rect("timeline_canvas").unwrap();
    let to = egui::pos2(
        canvas.left() + 10.0 * bench.app.focused().pixels_per_frame,
        canvas.center().y,
    );
    (from, to)
}

#[test]
fn card_drag_places_selects_and_renders_the_layer_only_in_the_open_timeline() {
    for inside in [false, true] {
        let dir = TempDirectory::new("model-drag");
        let mut doc = project();
        let shot = CompositeId(1);
        if inside {
            Operation::MakeComposite {
                composite: shot,
                name: "Plate".into(),
                clips: vec![PLATE],
            }
            .apply(&mut doc)
            .unwrap();
        }
        let mut bench = saved(&dir, doc);
        if inside {
            bench.app.open_shot(shot);
            bench.settle();
        }
        import(&mut bench, &triangle(&dir));
        let before = bench.document();
        assert!(bench.app.show_media_rail);
        assert!(before.media_pool.is_empty());
        assert!(!bench.shows("No media imported"));
        let (from, to) = endpoints(&mut bench);
        bench.drag(from, to, editor);
        bench.settle();
        let session = bench.app.focused();
        let selected = session
            .selection
            .main()
            .unwrap_or_else(|| panic!("{}", bench.app.status));
        let view = session.view();
        let clip = view.clip(selected).unwrap();
        assert_eq!(
            clip.content,
            ClipContent::Model(before.model_assets[0].id.into())
        );
        assert_eq!(clip.timeline_start, TimeCode(10));
        assert_eq!(view.clip_duration(clip).unwrap(), TimeCode(60));
        assert_eq!(session.position, TimeCode(10));
        assert_eq!(view.tracks.len(), 2);
        assert_eq!(crate::studio::clip_label(view, clip), "Triangle");
        if inside {
            assert_eq!(session.document.tracks, before.tracks);
            assert_eq!(session.open_timeline(), shot);
        } else {
            let image = session
                .analysis()
                .monitor_proof_for_document(bench.document(), TimeCode(10))
                .unwrap()
                .image;
            let center = (45 * 160 + 80) * 4;
            assert!(image.pixels[center] > image.pixels[0]);
        }
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), before);
    }
}

#[test]
fn a_card_drag_cannot_follow_a_revision_change() {
    let dir = TempDirectory::new("model-stale");
    let mut bench = saved(&dir, project());
    import(&mut bench, &triangle(&dir));
    let (from, to) = endpoints(&mut bench);
    bench.frame(vec![egui::Event::PointerMoved(from)], editor);
    bench.frame(vec![button(from, true)], editor);
    bench.frame(vec![egui::Event::PointerMoved(to)], editor);
    bench.add_marker();
    bench.settle();
    let after = bench.document();
    bench.frame(vec![button(to, false)], editor);
    bench.settle();
    assert_eq!(bench.document(), after);
}

#[test]
fn source_change_waits_for_update_and_save_as_retains_both_versions_for_undo() {
    let dir = TempDirectory::new("model-update");
    let mut bench = saved(&dir, project());
    let path = triangle(&dir);
    import(&mut bench, &path);
    let (from, to) = endpoints(&mut bench);
    bench.drag(from, to, editor);
    bench.settle();
    let original = bench.document();
    assert_eq!(
        original
            .model_asset_references(original.model_assets[0].id)
            .len(),
        1
    );
    change(&path);
    until(&mut bench, |b| b.shows("Newer file found"));
    assert_eq!(original, bench.document());
    bench.press("Update", KinewrightApp::media_bin);
    assert!(
        bench.app.status.starts_with("Importing"),
        "{}",
        bench.app.status
    );
    until(&mut bench, |b| {
        b.shows("VENDOR_finish") && !b.shows("Newer file found")
    });
    let updated = bench.document();
    assert_eq!(updated.model_assets[0].id, original.model_assets[0].id);
    assert_ne!(
        updated.model_assets[0].sha256,
        original.model_assets[0].sha256
    );
    let copy = dir.path("copy.kinewright");
    let before_save = bench.app.playback.stamp();
    bench.app.write_project(&copy).unwrap();
    assert_ne!(before_save.epoch, bench.app.playback.stamp().epoch);
    let previous = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    for document in [&original, &updated] {
        std::fs::remove_file(previous.path_for(&document.model_assets[0].sha256).unwrap()).unwrap();
    }
    let store = ModelStore::for_project(&copy).unwrap();
    store.verify(&updated.model_assets[0]).unwrap();
    assert_eq!(updated.tracks, original.tracks);
    let proof = |bench: &Bench| {
        bench
            .app
            .focused()
            .analysis()
            .monitor_proof_for_document(bench.document(), TimeCode(10))
            .unwrap()
            .image
    };
    let latest = proof(&bench);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), original);
    store.verify(&original.model_assets[0]).unwrap();
    let restored = proof(&bench);
    assert!(
        restored
            .pixels
            .iter()
            .zip(&latest.pixels)
            .any(|(a, b)| a.abs_diff(*b) > 80)
    );
    bench.app.redo();
    bench.settle();
    assert_eq!(bench.document(), updated);
    assert_eq!(latest, proof(&bench));

    let missing = dir.path("without-assets.kinewright");
    std::fs::copy(&copy, &missing).unwrap();
    bench.app.open_project(&missing);
    until(&mut bench, |b| b.shows("Missing model"));
    assert!(
        bench
            .app
            .focused()
            .analysis()
            .monitor_proof_for_document(bench.document(), TimeCode(10))
            .is_err()
    );
    bench.app.focus_project(0);
    proof(&bench);
}

#[test]
fn an_opened_document_cannot_authorize_its_original_or_replace_a_missing_copy() {
    let dir = TempDirectory::new("model-missing");
    let path = triangle(&dir);
    let mut doc = project();
    let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    let asset = store
        .import(&path, doc.next_model_asset_id().unwrap())
        .unwrap();
    doc.model_assets.push(asset.clone());
    change(&path);
    let saved_path = dir.path("edit.kinewright");
    std::fs::write(
        &saved_path,
        kinewright_project::serialize_project_document(&doc).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(store.path_for(&asset.sha256).unwrap()).unwrap();
    let mut bench = Bench::on(project());
    bench.app.open_project(&saved_path);
    assert_eq!(bench.app.focused().project_path.as_ref(), Some(&saved_path));
    until(&mut bench, |b| b.shows("Missing model"));
    assert!(!bench.shows("Newer file found"));
    assert!(bench.rect("Update").is_none());
    assert_eq!(bench.document().model_assets, vec![asset]);
}

#[test]
fn revoking_media_while_import_is_queued_prevents_a_store_write() {
    let dir = TempDirectory::new("model-retired");
    let mut bench = saved(&dir, project());
    let grant = bench.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    bench.app.import_media_path(triangle(&dir));
    hold.wait(1);
    bench.app.focused().source_admission.revoke_legacy_media();
    drop(hold);
    until(&mut bench, |b| b.app.status.contains("unavailable"));
    assert!(bench.document().model_assets.is_empty());
    assert!(!dir.path("edit.kinewright-assets/models").exists());
}

#[test]
fn a_pending_update_cannot_overwrite_a_later_edit() {
    let dir = TempDirectory::new("model-update-conflict");
    let mut bench = saved(&dir, project());
    let path = triangle(&dir);
    import(&mut bench, &path);
    change(&path);
    until(&mut bench, |b| b.shows("Newer file found"));
    let hold = bench.app.focused().legacy_media().unwrap().hold_work();
    bench.press("Update", KinewrightApp::media_bin);
    assert!(
        bench.app.status.starts_with("Importing"),
        "{}",
        bench.app.status
    );
    hold.wait(1);
    bench.add_marker();
    bench.settle();
    let after = bench.document();
    drop(hold);
    until(&mut bench, |b| {
        b.app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|incident| incident.code.code() == "edit_revision_conflict")
    });
    bench.settle();
    assert_eq!(bench.document(), after);
}

#[test]
fn studio_refuses_models_before_starting_a_copy() {
    let dir = TempDirectory::new("model-studio");
    let mut bench = saved(&dir, project());
    import(&mut bench, &triangle(&dir));
    let before = bench.document();
    bench.app.enable_ja1();
    assert!(
        bench.app.status.contains("Studio") && bench.app.status.contains("model"),
        "{}",
        bench.app.status
    );
    assert!(!bench.app.focused().is_owned());
    assert_eq!(bench.document(), before);
}

#[test]
fn studio_import_refuses_a_glb_before_opening_it() {
    use kinewright_media::test_support::workspace_target_dir;
    use kinewright_project::{bundle::BundleWriteAdmission, editing_session::Ja1EditingSession};

    let dir = TempDirectory::new_in(&workspace_target_dir(), "model-studio-import");
    let core = kinewright_project::operation_actor::Core::for_test(project()).unwrap();
    let mut owner = Ja1EditingSession::activate(
        &dir.path("studio.kinewright"),
        BundleWriteAdmission::new_document(),
        &core,
        None,
    )
    .unwrap();
    owner.save_active().unwrap();
    let mut bench = Bench::on(Document::default());
    crate::studio::tests::attach(&mut bench.app, owner);
    let before = bench.document();
    bench.app.import_media_path(triangle(&dir));
    assert!(bench.app.status.contains("Studio"), "{}", bench.app.status);
    assert!(bench.app.focused().ja1_job.is_none());
    assert_eq!(before, bench.document());
    assert!(!dir.path("studio.kinewright-assets/models").exists());
}

#[test]
fn importing_a_duplicate_does_not_stop_checking_the_first_file() {
    let dir = TempDirectory::new("model-duplicate");
    let mut bench = saved(&dir, project());
    let path = triangle(&dir);
    import(&mut bench, &path);
    let original = bench.document();
    let duplicate = dir.path("duplicate.glb");
    std::fs::copy(&path, &duplicate).unwrap();
    bench.app.import_media_path(duplicate);
    until(&mut bench, |b| {
        b.app.status.contains("already in the media bin")
    });
    change(&path);
    until(&mut bench, |b| b.shows("Newer file found"));
    assert_eq!(bench.document(), original);
}

#[test]
fn dropping_onto_a_new_project_creates_its_first_track_at_the_drop_frame() {
    let dir = TempDirectory::new("model-empty");
    let mut bench = saved(&dir, Document::default());
    import(&mut bench, &triangle(&dir));
    let (from, to) = endpoints(&mut bench);
    bench.drag(from, to, editor);
    bench.settle();
    let session = bench.app.focused();
    let selected = session
        .selection
        .main()
        .unwrap_or_else(|| panic!("{}", bench.app.status));
    assert_eq!(
        session.view().clip(selected).unwrap().timeline_start,
        TimeCode(10)
    );
    assert_eq!(session.view().tracks.len(), 1);
}

#[test]
fn a_rejected_model_names_the_file_and_does_not_block_the_next_import() {
    let dir = TempDirectory::new("model-rejected");
    let mut bench = saved(&dir, project());
    let before = bench.document();
    let invalid = dir.path("Broken.glb");
    std::fs::write(&invalid, b"malformed").unwrap();
    bench.app.import_media_path(invalid);
    import(&mut bench, &triangle(&dir));
    let document = bench.document();
    assert_eq!(document.model_assets.len(), 1);
    assert_eq!(
        document.model_assets[0].id,
        before.next_model_asset_id().unwrap()
    );
    assert_eq!(document.tracks, before.tracks);
    assert_eq!(document.media_pool, before.media_pool);
    assert!(
        bench
            .app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|incident| incident.observed.contains("Broken.glb"))
    );
}

#[test]
fn ordinary_save_keeps_the_in_flight_model_import() {
    let dir = TempDirectory::new("model-save-in-flight");
    let mut bench = saved(&dir, project());
    let grant = bench.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    bench.app.import_media_path(triangle(&dir));
    hold.wait(1);
    let path = bench.app.focused().agent_project_path.clone();
    let (locked, ready) = std::sync::mpsc::channel();
    let (saved, release) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let peer = path.read().unwrap();
        locked.send(peer.clone()).unwrap();
        wait_for_worker(&release);
        drop(peer);
    });
    let destination = wait_for_worker(&ready);
    bench
        .app
        .write_project(&dir.path("edit.kinewright"))
        .unwrap();
    saved.send(()).expect("Save waited on a path reader");
    reader.join().unwrap();
    assert_eq!(destination, bench.app.focused().project_io_path());
    drop(hold);
    until(&mut bench, |b| {
        !b.document().model_assets.is_empty() || b.app.status.contains("unavailable")
    });
    assert_eq!(
        bench.document().model_assets.len(),
        1,
        "{}",
        bench.app.status
    );
}

#[test]
fn a_card_waiting_for_verification_cannot_start_a_drag() {
    fn unchecked(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        editor(app, ui);
        assert!(!egui::DragAndDrop::has_payload_of_type::<super::ModelDrag>(
            ui.ctx()
        ));
    }
    let dir = TempDirectory::new("unchecked-model-drag");
    let mut bench = saved(&dir, project());
    import(&mut bench, &triangle(&dir));
    let grant = bench.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    let (from, to) = endpoints(&mut bench);
    bench.app.focused_mut().models.refresh();
    bench.frame(vec![egui::Event::PointerMoved(from)], unchecked);
    bench.frame(vec![button(from, true)], unchecked);
    bench.frame(vec![egui::Event::PointerMoved(to)], unchecked);
    drop(hold);
}

#[test]
fn a_model_drop_rechecks_the_card_after_a_refresh() {
    let dir = TempDirectory::new("stale-model-drag");
    let mut bench = saved(&dir, project());
    import(&mut bench, &triangle(&dir));
    until(&mut bench, |b| {
        !b.app.focused().models.checks.status.is_empty()
    });
    let (from, to) = endpoints(&mut bench);
    let before = bench.document();
    bench.frame(vec![egui::Event::PointerMoved(from)], editor);
    bench.frame(vec![button(from, true)], editor);
    bench.frame(vec![egui::Event::PointerMoved(to)], editor);
    let grant = bench.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    std::fs::remove_file(store.path_for(&before.model_assets[0].sha256).unwrap()).unwrap();
    bench.app.focused_mut().models.refresh();
    bench.frame(vec![button(to, false)], editor);
    drop(hold);
    until(&mut bench, |b| b.shows("Missing model"));
    assert_eq!(bench.document(), before);
}

#[test]
fn model_screen_update_names_a_missing_part_and_preserves_a_compatible_screen() {
    let dir = TempDirectory::new("model-update-screen");
    let mut doc = project();
    let shot = CompositeId(1);
    Operation::MakeComposite {
        composite: shot,
        name: "Demo".into(),
        clips: vec![PLATE],
    }
    .apply(&mut doc)
    .unwrap();
    let mut bench = saved(&dir, doc);
    let path = dir.path("Triangle.glb");
    std::fs::write(&path, kinewright_media::model_screen_fixture()).unwrap();
    import(&mut bench, &path);
    let (from, to) = endpoints(&mut bench);
    bench.drag(from, to, editor);
    bench.settle();
    let clip = bench.app.focused().selection.main().unwrap();
    let part = bench.document().model_assets[0].parts.as_ref().unwrap()[0].clone();
    let before = bench.document();
    bench.app.send_operation(Operation::SetModelScreen {
        clip,
        screen: Some(kinewright_core::ModelScreen { part, shot }),
    });
    bench.settle();
    let shown = bench.document();
    assert!(shown.clip(clip).unwrap().content.model_screen().is_some());
    std::fs::write(&path, model_fixture()).unwrap();
    until(&mut bench, |b| b.shows("Newer file found"));
    bench.press("Update", KinewrightApp::media_bin);
    until(&mut bench, |b| {
        b.app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|incident| {
                incident.observed == format!("Missing model part “Display” on clip {clip}.")
            })
    });
    assert_eq!(bench.document(), shown);

    // Change one V coordinate without renaming the display or its material.
    let mut replacement = kinewright_media::model_screen_fixture();
    let last = replacement.len() - 4;
    replacement[last..].copy_from_slice(&0.25_f32.to_le_bytes());
    std::fs::write(&path, replacement).unwrap();
    bench.app.focused_mut().models.refresh();
    until(&mut bench, |b| b.shows("Newer file found"));
    bench.press("Update", KinewrightApp::media_bin);
    until(&mut bench, |b| {
        b.document().model_assets[0].sha256 != shown.model_assets[0].sha256
    });
    let updated = bench.document();
    assert_eq!(updated.clip(clip), shown.clip(clip));
    assert_eq!(updated.model_assets[0].parts, shown.model_assets[0].parts);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), shown);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn model_camera_update_keeps_shutter_and_screen_and_names_a_missing_camera() {
    let dir = TempDirectory::new("camera-update");
    let mut doc = project();
    let shot = CompositeId(1);
    Operation::MakeComposite {
        composite: shot,
        name: "Demo".into(),
        clips: vec![PLATE],
    }
    .apply(&mut doc)
    .unwrap();
    let mut bench = saved(&dir, doc);
    let path = dir.path("Triangle.glb");
    let glb = kinewright_media::model_camera_fixture();
    std::fs::write(&path, &glb).unwrap();
    import(&mut bench, &path);
    let (from, to) = endpoints(&mut bench);
    bench.drag(from, to, editor);
    bench.settle();
    let clip = bench.app.focused().selection.main().unwrap();
    let part = bench.document().model_assets[0].parts.as_ref().unwrap()[0].clone();
    bench.app.send_operation(Operation::SetModelScreen {
        clip,
        screen: Some(kinewright_core::ModelScreen { part, shot }),
    });
    bench.settle();
    bench.screen.y = 2400.;
    bench.press("model_shutter", KinewrightApp::inspector);
    bench.settle();
    crate::inspector_ui::model_tests::enter(&mut bench, "shutter_degrees", "180");
    crate::inspector_ui::model_tests::key(&mut bench, "shutter_degrees");
    super::camera_tests::choose_dolly(&mut bench);
    let shown = bench.document();
    assert!(shown.clip(clip).unwrap().content.model_camera().is_some());
    let mut renamed = glb.clone();
    let name = renamed
        .windows(5)
        .position(|chunk| chunk == b"Dolly")
        .unwrap();
    // The node, not just the optional camera title, identifies the camera.
    for chunk in [
        name,
        glb.windows(5).rposition(|chunk| chunk == b"Dolly").unwrap(),
    ] {
        renamed[chunk..chunk + 5].copy_from_slice(b"Crane");
    }
    std::fs::write(&path, renamed).unwrap();
    until(&mut bench, |b| b.shows("Newer file found"));
    bench.press("Update", KinewrightApp::media_bin);
    until(&mut bench, |b| {
        b.app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|incident| {
                incident.observed == format!("Missing model camera “Dolly” on clip {clip}.")
            })
    });
    assert_eq!(bench.document(), shown);

    let mut replacement = glb;
    let z = replacement.len() - 4;
    replacement[z..].copy_from_slice(&5_f32.to_le_bytes());
    std::fs::write(&path, replacement).unwrap();
    bench.app.focused_mut().models.refresh();
    until(&mut bench, |b| b.shows("Newer file found"));
    bench.press("Update", KinewrightApp::media_bin);
    until(&mut bench, |b| {
        b.document().model_assets[0].sha256 != shown.model_assets[0].sha256
    });
    assert_eq!(bench.document().clip(clip), shown.clip(clip));
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), shown);
}
