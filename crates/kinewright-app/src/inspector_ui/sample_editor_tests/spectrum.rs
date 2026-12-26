use super::*;
use egui::emath::Numeric;

fn whistle(doc: &mut Document) {
    paged_recording(doc);
    let asset = &mut doc.media_pool[0];
    let samples = (0..57_023)
        .flat_map(|n| {
            let phase = f64::from(n) * std::f64::consts::TAU / 48_000.;
            let tone = if (16_000..40_000).contains(&n) {
                (phase * 3004.).sin() * 0.4
            } else {
                0.
            };
            [f32::from_f64((phase * 440.).sin() * 0.2 + tone); 2]
        })
        .collect::<Vec<_>>();
    std::fs::write(&asset.path, wav_f32(&samples, 48_000, 2)).unwrap();
    asset.source_fingerprint = kinewright_media::source_fingerprint(&asset.path).unwrap();
}

fn draw(ui: &mut Inspector) {
    let rect = ui.rect("spectral_plot");
    let at = |time: f32, hz: f64| {
        egui::pos2(
            rect.left() + time * rect.width(),
            rect.bottom() - f32::from_f64((1. + hz / 500.).ln() / 49_f64.ln()) * rect.height(),
        )
    };
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let start = at(0.25, 2930.);
    ui.frame(vec![Event::PointerMoved(start), button(start, true)]);
    ui.frame(vec![Event::PointerMoved(at(0.5, 3000.))]);
    ui.frame(vec![button(at(0.75, 3070.), false)]);
}

#[test]
fn spectral_repair_uses_trimmed_source_samples_and_one_undo_per_action() {
    let mut ui = Inspector::new(whistle);
    let picture = ui.doc().tracks[0].clone();
    ui.enter("sample_in", "4000");
    ui.enter("sample_out", "52000");
    ui.click("Trim");
    ui.click("1 →");
    assert_eq!(ui.audio(0).source, 4000..52_000);
    assert_eq!(ui.audio(0).at, 4001);
    let original = ui.doc().tracks.clone();
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.enter("spectral_db", "30.5");
    assert_eq!(ui.doc().tracks, original);
    ui.click("Apply");
    let applied = ui.doc().tracks.clone();
    let repair =
        |ui: &Inspector| serde_json::to_value(ui.audio(0)).unwrap()["settings"]["repair"].clone();
    assert_eq!(
        repair(&ui),
        serde_json::json!({
            "frames": {"start": 16000, "end": 40000},
            "band_hz": {"start": 2930, "end": 3070},
            "attenuation_tenth_db": 305,
            "enabled": true
        })
    );
    ui.click("Bypass");
    assert_eq!(repair(&ui)["enabled"], false);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks, applied);
    ui.app.redo();
    ui.settle();
    assert_eq!(repair(&ui)["enabled"], false);
    ui.click("Enable");
    assert_eq!(ui.doc().tracks, applied);
    ui.click("Remove");
    assert_eq!(ui.doc().tracks, original);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks, applied);
    assert_eq!(ui.doc().tracks[0], picture);
}
