use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::Bench,
    ix1_tests::{click_text, layout_text_position},
    studio::Mode,
};
use eframe::egui;
use kinewright_core::{ClipId, TimeCode};

fn draw(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest());
}

fn click(
    ctx: &egui::Context,
    app: &mut KinewrightApp,
    width: f32,
    label: &str,
) -> egui::FullOutput {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 700.0));
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| draw(app, ui),
    );
    let at = layout_text_position(&output, |text| text == label);
    assert!(screen.contains(at), "{label} at {at:?}");
    click_text(ctx, at, egui::PointerButton::Primary, |ui| draw(app, ui));
    let _ = crate::mixer_ui::take_strip_rects();
    ctx.run_ui(egui::RawInput::default(), |ui| draw(app, ui))
}

#[test]
fn editor_opens_the_timeline_and_returns_to_the_same_edit() {
    let mut bench = Bench::new();
    let app = &mut bench.app;
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.focused_mut().studio.mode = Mode::Studio;
    app.focused_mut().selected_clip = Some(ClipId(1));
    "Keep this take".clone_into(&mut app.active_thread_mut().input);
    for width in [360.0, 600.0, 980.0, 999.0, 1000.0] {
        app.show_material_strip = width >= 1000.0;
        let output = click(&ctx, app, width, "Editor");
        assert_eq!(app.focused().studio.mode, Mode::Editor);
        let rects = crate::mixer_ui::take_strip_rects();
        assert!(
            rects.iter().any(|(name, rect)| name == "timeline_canvas"
                && rect.left() < width
                && rect.top() < 700.0),
            "no timeline at {width}: {:?}",
            crate::theme::painted_text(&output)
        );
        assert_eq!(
            rects.iter().any(|(name, _)| name == "agent-composer"),
            width >= 1000.0
        );
        if width < 400.0 {
            for (tab, control) in [
                ("Transcript", "Selected asset"),
                ("Media", "Import"),
                ("Inspector", "Solid"),
                ("Threads", "+ New thread"),
            ] {
                let output = click(&ctx, app, width, tab);
                let text = crate::theme::painted_text(&output);
                assert!(text.iter().any(|line| line == control), "{tab}: {text:?}");
            }
            click(&ctx, app, width, "Chat");
            assert!(
                crate::mixer_ui::take_strip_rects()
                    .iter()
                    .any(|(name, _)| name == "agent-composer")
            );
        }
        let output = click(&ctx, app, width, "Studio");
        assert_eq!(app.focused().studio.mode, Mode::Studio);
        assert!(
            crate::theme::painted_text(&output)
                .iter()
                .any(|line| line == "Keep this take")
        );
        assert_eq!(app.program_position(), TimeCode(100));
        assert_eq!(app.focused().selected_clip, Some(ClipId(1)));
    }
}

#[test]
fn seek_split_undo_and_loop_in_the_compact_editor_then_resize() {
    use egui::{Key, Modifiers};
    let mut bench = Bench::new();
    bench.screen = egui::vec2(360.0, 700.0);
    bench.show_picture([160, 90]);
    bench.app.focused_mut().selected_clip = Some(ClipId(1));
    bench.app.material_tab = crate::app::MaterialTab::Transcript;
    bench.app.show_material_strip = true;
    bench.frame(Vec::new(), draw);
    let picture = bench.rect("program_picture").unwrap();
    let canvas = bench.rect("timeline_canvas").unwrap();
    assert!(picture.width() > 260.0 && picture.bottom() < canvas.top());
    let ruler = canvas.left_top() + egui::vec2(15.0 * bench.app.focused().pixels_per_frame, 8.0);
    bench.drag(ruler, ruler, draw);
    assert_eq!(bench.app.program_position(), TimeCode(15));

    let tap = |key, modifiers| {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            })
            .to_vec()
    };
    let original = bench.document();
    bench.frame(tap(Key::S, Modifiers::NONE), draw);
    bench.settle();
    let edited = bench.document();
    assert_eq!(edited.tracks[0].clips.len(), 2);
    assert_eq!(edited.tracks[0].clips[1].timeline_start, TimeCode(15));
    bench.frame(tap(Key::Z, Modifiers::CTRL), draw);
    bench.settle();
    assert_eq!(bench.document(), original);
    bench.frame(tap(Key::Space, Modifiers::SHIFT), draw);
    assert!(bench.shows("LOOP CUT"), "{}", bench.app.status);
    bench.frame(tap(Key::Space, Modifiers::SHIFT), draw);
    assert!(!bench.shows("LOOP CUT"));
    bench.frame(tap(Key::M, Modifiers::CTRL | Modifiers::SHIFT), draw);
    assert!(bench.rect("master_fader").is_some());
    bench.screen.x = 1000.0;
    bench.frame(Vec::new(), draw);
    assert!(bench.shows("Selected asset"));
    assert!(bench.rect("master_fader").is_none());
    bench.screen.x = 999.0;
    bench.frame(Vec::new(), draw);
    assert!(bench.rect("master_fader").is_some());
    assert_eq!(bench.app.program_position(), TimeCode(15));
}

#[test]
fn a_selected_version_stays_in_studio_even_in_editor_mode() {
    let fixtures = crate::studio::tests::fixtures();
    let version = &fixtures.contexts[0];
    let mut bench = Bench::new();
    bench.screen = egui::vec2(360.0, 700.0);
    bench
        .app
        .install_studio_context(std::sync::Arc::clone(version))
        .unwrap();
    bench.app.focused_mut().studio.mode = Mode::Editor;
    bench.frame(Vec::new(), draw);
    assert!(bench.rect("compact-input").is_some());
    assert!(bench.rect("timeline_canvas").is_none());
    assert_eq!(
        bench.app.studio_selected_key().as_ref(),
        Some(&version.snapshot.descriptor.key)
    );
}
