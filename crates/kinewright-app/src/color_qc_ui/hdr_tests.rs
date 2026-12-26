use std::time::{Duration, Instant};

use super::*;
use crate::{
    app::in1_tests::{in1_harness_with_engine, in1_shutdown},
    graphic_copy_ui::tests::{clip, track},
    ix1_tests::{click_text, layout_text_position},
};
use kinewright_core::{ClipContent, ColorContext, Rational, SolidColor};
use kinewright_media::{FfmpegMediaEngine, test_support::TempDirectory};

fn white() -> Document {
    let solid = ClipContent::Solid(SolidColor {
        r: 255,
        g: 255,
        b: 255,
    });
    Document {
        resolution: (64, 32),
        duration: TimeCode(4),
        fps: Rational::new(24, 1).unwrap(),
        color_context: ColorContext::hdr_rec2020(),
        tracks: vec![track(1, vec![clip(ClipId(1), solid, 0, 4)])],
        ..Document::default()
    }
}

fn click(app: &mut KinewrightApp, ctx: &egui::Context, label: &str) {
    let mut draw = |ui: &mut egui::Ui| app.show_color_qc_window(ui.ctx());
    let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let painted = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let at = layout_text_position(&painted, |text| text == label);
    click_text(ctx, at, egui::PointerButton::Primary, draw);
}

fn measure(app: &mut KinewrightApp, ctx: &egui::Context) -> String {
    click(app, ctx, "Measure current frame");
    assert!(app.color_qc.is_pending());
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.color_qc.is_pending() {
        assert!(Instant::now() < deadline);
        app.color_qc.poll(app.focused().revision);
        thread::sleep(Duration::from_millis(2));
    }
    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        app.show_color_qc_window(ui.ctx());
    });
    theme::painted_text(&output).join("\n")
}

#[test]
fn hdr_dialog_measures_delivery_light_only_on_request() {
    let root = TempDirectory::new("hdr-qc-dialog");
    let engine = Arc::new(
        FfmpegMediaEngine::new_with_paced_test_audio(
            FfmpegMediaEngine::test_gpu_context().unwrap(),
            root.path("engine"),
        )
        .unwrap(),
    );
    let (mut app, _engine) = in1_harness_with_engine(white(), engine);
    let before = serde_json::to_vec(&**app.focused().view()).unwrap();
    let revision = app.focused().revision;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    app.color_qc.open = true;
    let sdr = measure(&mut app, &ctx);
    assert!(sdr.contains("88.24 nits"), "{sdr}");
    assert!(sdr.contains("Frame estimate"), "{sdr}");
    assert!(!sdr.contains("Per node"));
    assert!(!sdr.contains("MaxCLL"));
    click(&mut app, &ctx, "YouTube HLG · 10-bit");
    assert!(!app.color_qc.is_pending());
    assert_eq!(app.color_qc.spawned_workers(), 1);
    let hlg = measure(&mut app, &ctx);
    assert!(hlg.contains("203.00 nits"), "{hlg}");
    assert_eq!(app.focused().revision, revision);
    assert_eq!(serde_json::to_vec(&**app.focused().view()).unwrap(), before);
    in1_shutdown(&mut app);
}
