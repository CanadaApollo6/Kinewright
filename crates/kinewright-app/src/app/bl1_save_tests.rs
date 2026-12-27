use crate::graphic_copy_ui::tests::Bench;
use kinewright_core::{
    Command, Document, ModelAssetId, Operation, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{ModelStore, model_fixture, test_support::TempDirectory};
use std::{fs, time::Duration};

#[test]
fn a_branch_can_review_and_merge_its_first_model_after_save_as() {
    let dir = TempDirectory::new("bl1-thread");
    let old = dir.path("before.kinewright");
    let target = dir.path("after.kinewright");
    let mut bench = Bench::on(Document {
        resolution: (128, 72),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    });
    let app = &mut bench.app;
    app.write_project(&old).unwrap();
    let store = ModelStore::for_project(&old).unwrap();
    let path = dir.path("branch.glb");
    fs::write(&path, model_fixture()).unwrap();
    let asset = store.import(&path, ModelAssetId(1)).unwrap();
    let proposal = app.focused().threads[0].branch.clone();
    proposal
        .core()
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset {
                asset: asset.clone(),
            },
            Operation::AddModelClip {
                track: TrackId(1),
                model_asset: asset.id,
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![],
            },
        ]))
        .unwrap();
    assert!(app.focused().document.model_assets.is_empty());
    app.write_project(&target).unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(old.with_extension("kinewright-assets"), dir.path("offline")).unwrap();
    ModelStore::for_project(&target)
        .unwrap()
        .verify(&asset)
        .unwrap();
    let ctx = eframe::egui::Context::default();
    let document = proposal.compare().unwrap().document;
    assert_eq!(document.model_assets, [asset]);
    app.review_agent_branch(&ctx, 0, 0, document);
    let reply = app
        .ui_replies
        .1
        .recv_timeout(Duration::from_secs(20))
        .unwrap();
    reply(app, &ctx);
    let texture = app.texture.as_ref().expect(&app.status).id();
    let updates = ctx
        .run_ui(eframe::egui::RawInput::default(), |_| {})
        .textures_delta;
    let (_, upload) = updates.set.iter().find(|(id, _)| *id == texture).unwrap();
    let eframe::egui::ImageData::Color(image) = &upload.image;
    let [width, height] = image.size;
    let center = image.pixels[(height / 2) * width + width / 2];
    assert!(center.r() > 80 && image.pixels[0].r() < 10, "{center:?}");
    assert!(matches!(
        proposal.merge_into(&app.focused().core).unwrap(),
        kinewright_agent::BranchApplyOutcome::Applied { .. }
    ));
}

fn saved_model(dir: &TempDirectory) -> (Bench, crate::media_access::MediaPorts) {
    let mut bench = Bench::on(Document {
        resolution: (240, 144),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    });
    let initial = bench.app.focused().media();
    let project = dir.path("live.kinewright");
    bench.app.write_project(&project).unwrap();
    let path = dir.path("mesh.glb");
    fs::write(&path, model_fixture()).unwrap();
    let asset = ModelStore::for_project(&project)
        .unwrap()
        .import(&path, ModelAssetId(1))
        .unwrap();
    fs::remove_file(path).unwrap();
    let event = bench
        .app
        .focused()
        .core
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset { asset },
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(12),
                effects: vec![],
            },
        ]))
        .unwrap();
    assert!(matches!(
        event,
        kinewright_core::Event::DocumentChanged { .. }
    ));
    bench.settle();
    assert_eq!(bench.document().model_assets.len(), 1);
    (bench, initial)
}

#[test]
fn a_thread_open_before_save_as_can_preview_after_the_original_store_goes_offline() {
    let dir = TempDirectory::new("bl1-retained-thread");
    let (mut bench, _) = saved_model(&dir);
    let thread = bench.app.focused().analysis();
    let document = bench.document();
    let frame = || {
        thread
            .thumbnail_for_document(document.clone(), TimeCode(5), 240)
            .unwrap()
    };
    let before = frame();
    let next = dir.path("moved.kinewright");
    bench.app.write_project(&next).unwrap();
    fs::rename(dir.path("live.kinewright-assets"), dir.path("offline")).unwrap();
    thread.publish_model_store(&document, &next);
    assert!(before.pixels == frame().pixels, "moved model frame changed");
}

#[test]
fn an_exporter_created_before_first_save_can_render_a_later_thread_document() {
    use kinewright_core::{
        DeliveryEncodeDepth, DeliveryProfile, DeliveryVerificationRequest, ExportCancellation,
    };
    let dir = TempDirectory::new("bl1-retained-queue");
    let (mut bench, initial) = saved_model(&dir);
    let document = bench.document();
    bench
        .app
        .focused()
        .analysis()
        .publish_model_store(&document, &dir.path("live.kinewright"));
    let out = dir.path("queued.mp4");
    let settings = DeliveryProfile::SourceMaster.export_settings(
        &document,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (tx, _rx) = crossbeam_channel::unbounded();
    initial
        .exporter
        .export_document(document.clone(), &out, settings.clone(), tx)
        .unwrap();
    bench.app.undo();
    bench.settle();
    assert!(bench.document().model_assets.is_empty());
    let request = DeliveryVerificationRequest::new(
        DeliveryEncodeDepth::Eight,
        settings.delivery_color.clone(),
    );
    let report = initial
        .analysis
        .verify_delivery_output(document, &out, &settings, request)
        .unwrap();
    assert!(report.technical_pass, "{:?}", report.exceptions);
}

#[test]
fn rendering_the_export_snapshot_survives_removal_from_the_live_catalog() {
    let dir = TempDirectory::new("bl1-export-snapshot");
    let (mut bench, _) = saved_model(&dir);
    let snapshot = bench.document();
    let analysis = bench.app.focused().analysis();
    let render = || {
        analysis
            .thumbnail_for_document(snapshot.clone(), TimeCode(5), 240)
            .unwrap()
    };
    let before = render();
    bench.app.undo();
    bench.settle();
    assert!(bench.document().model_assets.is_empty());
    assert!(
        before.pixels == render().pixels,
        "snapshot changed after Undo"
    );
}
