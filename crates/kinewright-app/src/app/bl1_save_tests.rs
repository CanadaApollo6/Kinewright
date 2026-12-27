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
    assert!(app.texture.is_some(), "{}", app.status);
    assert!(matches!(
        proposal.merge_into(&app.focused().core).unwrap(),
        kinewright_agent::BranchApplyOutcome::Applied { .. }
    ));
}
