use std::{path::Path, sync::Arc};

use eframe::egui;
use kinewright_core::Document;
use kinewright_media::test_support::TempDirectory;

use super::{KinewrightApp, in1_harness};

#[test]
fn astra_review_screenshot_exit_finalizes_on_success_and_failure() {
    const TAKE: &str = "KINEWRIGHT_TEST_SCREENSHOT_TAKE";
    if let Some(take) = std::env::var_os(TAKE) {
        let (mut app, _engine) = in1_harness(Document::default());
        crate::recording::fake_recording(&mut app, Path::new(&take), false);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Screenshot {
                viewport_id: egui::ViewportId::ROOT,
                user_data: egui::UserData::default(),
                image: Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::BLACK)),
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            if let Some(code) = app.screenshot_exit_code(ui.ctx()) {
                std::process::exit(code);
            }
        });
        panic!("the screenshot event must request process exit");
    }
    let root = TempDirectory::new("screenshot-recorder");
    let mut kept = [false; 2];
    for (code, retained) in kept.iter_mut().enumerate() {
        let take = root.path(&format!("take-{code}.wav"));
        let screenshot = root.path(&format!("shot-{code}.png"));
        if code == 1 {
            std::fs::create_dir(&screenshot).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::in1_tests::recording_exit::astra_review_screenshot_exit_finalizes_on_success_and_failure",
            ])
            .env(TAKE, &take)
            .env("KINEWRIGHT_SCREENSHOT_TO", screenshot)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(i32::try_from(code).unwrap()),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        *retained = kinewright_media::probe_fixture_observed(&take, &()).is_ok();
    }
    assert_eq!(
        kept,
        [true, true],
        "both screenshot exit routes must finalize their recording"
    );
}

#[test]
fn astra_review_quit_path_appears_in_startup_recovery() {
    fn has_text(shape: &egui::Shape, expected: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.job.text == expected,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_text(shape, expected)),
            _ => false,
        }
    }

    let (mut app, engine) = in1_harness(Document::default());
    let directory = app.data_dir.join("recordings").join("Project 1");
    std::fs::create_dir_all(&directory).unwrap();
    let take = directory.join("Recording 1.wav");
    crate::recording::fake_recording(&mut app, &take, false);
    eframe::App::on_exit(&mut app);
    drop(app);

    let mut restarted = KinewrightApp::new(engine, None).unwrap();
    let ctx = egui::Context::default();
    let mut drawn = false;
    for _ in 0..2 {
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            restarted.show_recovery_dialogs(ui.ctx());
        });
        let expected = format!("Recording kept at {}", take.display());
        drawn |= output
            .shapes
            .iter()
            .any(|shape| has_text(&shape.shape, &expected));
    }
    assert!(
        drawn,
        "the next startup must show the kept path in recovery"
    );
    assert!(take.is_file());
}
