use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown};
use kinewright_media::test_support::TempDirectory;

fn drop_cubes(app: &mut KinewrightApp, ctx: &egui::Context, paths: &[PathBuf]) {
    let input = egui::RawInput {
        dropped_files: paths
            .iter()
            .map(|path| egui::DroppedFile {
                path: Some(path.clone()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| app.import_dropped_files(ui.ctx()));
}

#[test]
fn hdr_drop_waits_for_a_choice_before_starting_a_worker() {
    let dir = TempDirectory::new("hdr-lut-drop");
    let mut document = import_document(vec![]);
    document.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let (mut app, _engine) = in1_harness(document);
    app.focused_mut().lut_store =
        Some(LutStore::for_project(&dir.path("shot.kinewright")).unwrap());
    let ctx = egui::Context::default();
    drop_cubes(
        &mut app,
        &ctx,
        &[dir.path("one.cube"), dir.path("two.CUBE")],
    );
    assert_eq!(app.lut_worker_pending, 0);
    in1_shutdown(&mut app);
}
