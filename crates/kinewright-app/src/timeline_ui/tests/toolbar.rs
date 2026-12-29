use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown};

fn button(output: &egui::FullOutput, row: egui::Rect, label: &str) -> egui::Rect {
    let center = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text)
                if text.galley.text() == label && row.y_range().contains(text.pos.y) =>
            {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {label} in timeline toolbar"));
    output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Rect(r)
                if r.rect.contains(center)
                    && r.rect.height() <= size::TIMELINE_TOOLBAR_HEIGHT
                    && shape.clip_rect.contains_rect(r.rect) =>
            {
                Some(r.rect)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("clipped {label} at {center:?}"))
}

#[test]
fn fit_shows_both_ends_of_a_zoomed_cut() {
    let mut cut = gapped_fixture(Rational::new(30, 1).unwrap());
    cut.tracks[1].clips[0].timeline_start = TimeCode::ZERO;
    cut.tracks[1].clips[1].timeline_start = TimeCode(370);
    let (mut app, _engine) = in1_harness(cut);
    app.show_material_strip = true;
    app.ripple_mode = true;
    for width in [1_000.0, 1_100.0, 1_440.0] {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        let draw = |app: &mut KinewrightApp, ui: &mut egui::Ui| {
            eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest());
        };
        let frame = |app: &mut KinewrightApp, time| {
            let _ = crate::mixer_ui::take_strip_rects();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 700.0),
                )),
                time: Some(time),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| draw(app, ui));
            let rects: BTreeMap<_, _> = crate::mixer_ui::take_strip_rects().into_iter().collect();
            (output, rects)
        };
        let click = |app: &mut KinewrightApp, at| {
            crate::ix1_tests::click_text(&ctx, at, egui::PointerButton::Primary, |ui| {
                draw(app, ui);
            });
        };
        let session = app.focused_mut();
        session.position = TimeCode(200);
        session.timeline_zoom_target = 10.0;
        session.timeline_scroll_target = 1_600.0;
        frame(&mut app, 0.0);
        let (output, rects) = frame(&mut app, 0.5);
        let row = rects["timeline_tool"];
        let fit = button(&output, row, "Fit");
        let minus = button(&output, row, "−");
        let plus = button(&output, row, "+");
        for target in [minus, plus, fit] {
            assert!(
                target.right() <= width - space::ONE
                    && target.width() >= 24.0
                    && target.height() >= 24.0,
                "{target:?} at {width}"
            );
        }
        assert!(plus.left() - minus.right() >= 72.0 && plus.right() < fit.left());
        assert!(!rects.contains_key("timeline_clip:1") && !rects.contains_key("timeline_clip:2"));
        click(&mut app, plus.center());
        assert!((app.focused().timeline_zoom_target - 12.5).abs() < 0.001);
        click(&mut app, minus.center());
        assert!((app.focused().timeline_zoom_target - 10.0).abs() < 0.001);
        click(&mut app, fit.center());
        let (_, fitted) = frame(&mut app, 1.0);
        let start = fitted["timeline_clip:1"].left();
        let end = fitted["timeline_clip:2"].right();
        assert!(
            start >= TRACK_LABEL_WIDTH && (width * 0.95..width).contains(&end),
            "{start}..{end} at {width}"
        );
        assert!(app.focused().timeline_scroll_target.abs() < 0.001);
        assert_eq!(app.focused().position, TimeCode(200));
        click(
            &mut app,
            minus.right_center().lerp(plus.left_center(), 0.75),
        );
        assert!(app.focused().timeline_zoom_target > 4.0);
    }
    in1_shutdown(&mut app);
}
