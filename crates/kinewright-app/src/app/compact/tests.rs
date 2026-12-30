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
    app.focused_mut().select_clip(ClipId(1));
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
        assert_eq!(app.focused().selection.main(), Some(ClipId(1)));
    }
}

#[test]
fn seek_split_undo_and_loop_in_the_compact_editor_then_resize() {
    use egui::{Key, Modifiers};
    let mut bench = Bench::new();
    bench.screen = egui::vec2(360.0, 700.0);
    bench.show_picture([160, 90]);
    bench.app.focused_mut().select_clip(ClipId(1));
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
fn play_and_the_timeline_share_a_short_window() {
    let mut bench = Bench::new();
    bench.show_picture([160, 90]);
    for screen in [
        egui::vec2(360.0, 700.0),
        egui::vec2(980.0, 700.0),
        egui::vec2(360.0, 480.0),
        egui::vec2(980.0, 480.0),
    ] {
        bench.screen = screen;
        for _ in 0..3 {
            bench.frame(Vec::new(), draw);
        }
        let monitor = bench.rect("compact_monitor").unwrap();
        let transport = bench.rect("compact_transport").unwrap();
        let canvas = bench.rect("timeline_canvas").unwrap();
        assert!(
            transport.bottom() <= monitor.bottom() && canvas.top() < screen.y - 60.0,
            "{screen:?}: {monitor:?} {transport:?} {canvas:?}"
        );
    }
}

#[test]
fn the_monitor_keeps_its_height_when_the_window_narrows_and_widens() {
    let mut bench = Bench::new();
    bench.show_picture([160, 90]);
    let heights = [999.0, 360.0, 999.0, 360.0, 999.0].map(|width| {
        bench.screen = egui::vec2(width, 700.0);
        for _ in 0..4 {
            bench.frame(Vec::new(), draw);
        }
        bench.rect("compact_monitor").unwrap().height()
    });
    assert!(
        heights
            .iter()
            .all(|height| (height - heights[0]).abs() < 0.5),
        "{heights:?}"
    );
}

#[test]
fn a_cued_source_fits_beside_program_and_closes() {
    let mut document = crate::graphic_copy_ui::tests::project();
    document.media_pool = crate::preview_ui::mo2_tests::transform_document(false).media_pool;
    let source = document.media_pool[0].id;
    let mut bench = Bench::on(document);
    bench.show_picture([160, 90]);
    bench.app.focused_mut().select_clip(ClipId(1));
    bench.app.focused_mut().cue_source_asset(source);
    bench.app.compact_dock = super::Dock::Media;
    for width in [360.0, 980.0] {
        bench.screen = egui::vec2(width, 700.0);
        bench.frame(Vec::new(), draw);
        let picture = bench.rect("program_picture").unwrap();
        assert!(bench.shows("SOURCE") && bench.shows("PATCH DESTINATIONS"));
        assert!(
            picture.left() > width / 2.0 && picture.right() < width,
            "{width}: {picture:?}"
        );
    }
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    click(&ctx, &mut bench.app, 360.0, "Close Source");
    bench.screen.x = 360.0;
    bench.frame(Vec::new(), draw);
    assert!(!bench.shows("SOURCE"));
    assert!(bench.rect("program_picture").unwrap().width() > 260.0);
    let session = bench.app.focused();
    assert_eq!(session.selection.main(), Some(ClipId(1)));
    assert_eq!(session.selected_asset, None);
}

#[cfg(target_os = "linux")]
#[test]
fn recording_keeps_stop_in_reach_and_the_project_name_when_there_is_room() {
    use crate::ix1_tests::layout_text_position;

    let root = kinewright_media::test_support::TempDirectory::new("compact-recording");
    let mut bench = Bench::new();
    crate::recording::fake_recording(&mut bench.app, &root.path("take.wav"), false);
    let app = &mut bench.app;
    let name = app.focused().display_name();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    for width in [980.0, 360.0] {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 700.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| draw(app, ui));
        let stop = layout_text_position(&output, |text| text.starts_with("REC "));
        if width > 900.0 {
            assert!(crate::theme::painted_text(&output).contains(&name));
        } else {
            click_text(&ctx, stop, egui::PointerButton::Primary, |ui| draw(app, ui));
        }
    }
    assert!(!matches!(
        app.recording,
        crate::recording::Recorder::Capturing { .. }
    ));
}

#[test]
fn the_keyboard_reaches_the_editor_and_its_timeline() {
    let mut bench = Bench::new();
    let app = &mut bench.app;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    crate::theme::install(&ctx);
    app.focused_mut().studio.mode = Mode::Studio;
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 700.0));
    let mut tap = |key| {
        let mut focus = String::new();
        for pressed in [true, false] {
            let event = egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = crate::mixer_ui::take_strip_rects();
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![event],
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| draw(app, ui));
            let tree = output.platform_output.accesskit_update.unwrap();
            let focused = tree.nodes.iter().find(|(id, _)| *id == tree.focus);
            focus = focused
                .and_then(|(_, node)| node.label())
                .unwrap_or_default()
                .to_owned();
        }
        (focus, crate::mixer_ui::take_strip_rects())
    };
    for (name, control) in [
        ("Editor", "timeline_canvas"),
        ("Mixer", "master_fader"),
        ("Timeline", "timeline_canvas"),
    ] {
        assert!(
            (0..80).any(|_| tap(egui::Key::Tab).0 == name),
            "Tab never reached {name}"
        );
        let (_, rects) = tap(egui::Key::Enter);
        assert!(rects.iter().any(|(drawn, _)| drawn == control), "{name}");
    }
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

#[derive(Default)]
struct Monitor(std::sync::atomic::AtomicI32);

impl kinewright_core::Playback for Monitor {
    fn set_document(&self, _: std::sync::Arc<kinewright_core::Document>) {}
    fn request_frame(&self, _: TimeCode) {}
    fn frames(&self) -> crossbeam_channel::Receiver<kinewright_core::PreviewFrame> {
        crossbeam_channel::never()
    }
    fn events(&self) -> crossbeam_channel::Receiver<kinewright_core::MediaEvent> {
        crossbeam_channel::never()
    }
    fn play(&self, _: TimeCode) {}
    fn pause(&self) {}
    fn seek(&self, _: TimeCode) {}
    fn position(&self) -> TimeCode {
        TimeCode::ZERO
    }
    fn output_peaks(&self) -> [f32; 2] {
        [0.0; 2]
    }
    fn loudness(&self) -> kinewright_core::LoudnessSnapshot {
        kinewright_core::LoudnessSnapshot {
            integrated_lufs_hundredths: Some(-1_600),
            ..Default::default()
        }
    }
    fn set_monitor_gain_tenth_db(&self, gain: i32) {
        self.0.store(gain, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Monitor {
    fn gain(&self) -> i32 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn hold_the_monitor(
    width: f32,
    prepare: fn(&mut KinewrightApp),
) -> (Bench, std::sync::Arc<Monitor>) {
    let mut bench = Bench::new();
    let monitor = std::sync::Arc::new(Monitor::default());
    bench.app.playback = std::sync::Arc::clone(&monitor) as _;
    bench.app.mixer_selection = Some(crate::mixer_ui::MixerSelection::Master);
    bench.app.compact_dock = super::Dock::Mixer;
    bench.app.material_tab = crate::app::MaterialTab::Mixer;
    prepare(&mut bench.app);
    bench.screen = egui::vec2(width, 1000.0);
    for _ in 0..8 {
        bench.frame(Vec::new(), draw);
    }
    let hold = bench.rect("ab_hold").expect("the Mixer is drawn").center();
    bench.frame(vec![egui::Event::PointerMoved(hold)], draw);
    let press = egui::Event::PointerButton {
        pos: hold,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![press], draw);
    assert_eq!(monitor.gain(), -70, "{hold:?} at {width}");
    (bench, monitor)
}

fn assert_released(mut bench: Bench, monitor: &Monitor) {
    for _ in 0..12 {
        bench.frame(Vec::new(), draw);
    }
    assert!(bench.rect("ab_hold").is_none());
    assert_eq!(monitor.gain(), 0);
}

#[test]
fn widening_past_the_mixer_with_the_strip_closed_releases_the_monitor() {
    let (mut bench, monitor) = hold_the_monitor(999.0, |_| {});
    bench.screen.x = 1000.0;
    assert_released(bench, &monitor);
}

#[test]
fn closing_the_strip_releases_the_monitor() {
    let (mut bench, monitor) = hold_the_monitor(1200.0, |app| app.show_material_strip = true);
    bench.app.show_material_strip = false;
    assert_released(bench, &monitor);
}

#[test]
fn a_strip_held_open_by_a_confirmation_keeps_the_monitor_hold() {
    let (mut bench, monitor) = hold_the_monitor(1200.0, |app| {
        app.active_thread_mut().confirmations = None;
        app.active_thread_mut()
            .pending_confirmations
            .push(kinewright_agent::ConfirmationRequest {
                id: 1,
                tool_name: "split".into(),
                description: "Split".into(),
                incident: None,
            });
    });
    assert!(!bench.app.show_material_strip);
    bench.frame(Vec::new(), draw);
    assert_eq!(monitor.gain(), -70);
    bench.app.active_thread_mut().pending_confirmations.clear();
    assert_released(bench, &monitor);
}

#[test]
fn entering_studio_releases_the_monitor_in_the_same_frame() {
    let (mut bench, monitor) = hold_the_monitor(999.0, |_| {});
    bench.app.focused_mut().studio.mode = Mode::Studio;
    bench.frame(Vec::new(), draw);
    assert_eq!(monitor.gain(), 0);
    assert_released(bench, &monitor);
}

#[test]
fn choosing_a_version_releases_the_monitor_in_the_same_frame() {
    let (mut bench, monitor) = hold_the_monitor(999.0, |_| {});
    let fixtures = crate::studio::tests::fixtures();
    bench
        .app
        .install_studio_context(std::sync::Arc::clone(&fixtures.contexts[0]))
        .unwrap();
    assert_eq!(bench.app.focused().studio.mode, Mode::Editor);
    bench.frame(Vec::new(), draw);
    assert_eq!(monitor.gain(), 0);
    assert_released(bench, &monitor);
}

#[test]
fn opening_a_comparison_releases_the_monitor() {
    let (mut bench, monitor) = hold_the_monitor(999.0, |_| {});
    bench.frame(Vec::new(), |app, ui| {
        let branch = app.focused().threads[0].branch.clone();
        app.compare_branch(ui.ctx(), 0, &branch.compare().unwrap());
        assert!(app.comparison.is_some());
        draw(app, ui);
    });
    assert_eq!(monitor.gain(), 0);
    assert_released(bench, &monitor);
}

#[test]
fn the_mixer_shortcut_in_a_narrow_studio_leaves_the_desktop_strip_alone() {
    let mut bench = Bench::new();
    bench.app.focused_mut().studio.mode = Mode::Studio;
    let press = egui::Event::Key {
        key: egui::Key::M,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
    };
    bench.screen = egui::vec2(999.0, 700.0);
    bench.frame(vec![press.clone()], draw);
    let state = |app: &KinewrightApp| (app.material_tab, app.show_material_strip);
    assert_eq!(
        state(&bench.app),
        (crate::app::MaterialTab::Timeline, false)
    );
    bench.screen.x = 1000.0;
    bench.frame(vec![press], draw);
    assert_eq!(state(&bench.app), (crate::app::MaterialTab::Mixer, true));
}

fn editor(ctx: &egui::Context, app: &mut KinewrightApp, width: f32) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 700.0),
        )),
        ..Default::default()
    };
    ctx.run_ui(input, |ui| app.compact_editor(ui))
}

fn header_text(output: &egui::FullOutput, prefix: &str) -> Vec<egui::Rect> {
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text().starts_with(prefix) => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                (rect.top() < 40.0 && shape.clip_rect.expand(1.0).contains_rect(rect))
                    .then_some(rect)
            }
            _ => None,
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn incidents_and_the_audit_log_open_from_the_narrow_editor_during_a_take() {
    use kinewright_core::{IncidentSubject, LabelIncident};

    let root = kinewright_media::test_support::TempDirectory::new("compact-incidents");
    let mut bench = Bench::new();
    let app = &mut bench.app;
    let name = app.focused().display_name();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    assert!(header_text(&editor(&ctx, app, 360.0), "0").is_empty());
    app.note_label(
        LabelIncident::Mixer,
        IncidentSubject::Project,
        "missing audio",
    );
    app.route_incidents();
    let output = editor(&ctx, app, 360.0);
    assert_eq!(header_text(&output, "1").len(), 1);
    assert_eq!(header_text(&output, &name[..3]).len(), 1);
    crate::recording::fake_recording(app, &root.path("take.wav"), false);
    let output = editor(&ctx, app, 360.0);
    let badge = header_text(&output, "1")[0];
    let stop = header_text(&output, "REC ")[0];
    assert!(!badge.intersects(stop));
    click_text(&ctx, badge.center(), egui::PointerButton::Primary, |ui| {
        app.compact_editor(ui);
    });
    assert!(app.incidents_open);
    for (label, button) in [("Audit log", "Audit log"), ("Error log", "Clear")] {
        let mut output = None;
        for _ in 0..4 {
            output = Some(ctx.run_ui(egui::RawInput::default(), |ui| {
                app.compact_editor(ui);
                crate::incident_ui::show_incidents_panel(app, ui.ctx());
                app.show_error_log(ui.ctx());
            }));
        }
        let output = output.unwrap();
        let at = layout_text_position(&output, |text| text == button);
        assert!(at.x > 0.0 && at.x < 360.0, "{label}: {at:?}");
        click_text(&ctx, at, egui::PointerButton::Primary, |ui| {
            app.compact_editor(ui);
            crate::incident_ui::show_incidents_panel(app, ui.ctx());
            app.show_error_log(ui.ctx());
        });
        assert!(app.error_log_open);
    }
    assert_eq!(app.error_log.len(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn finishing_a_take_shows_its_path_once_beside_the_project_name() {
    let root = kinewright_media::test_support::TempDirectory::new("compact-finalizing");
    let mut bench = Bench::new();
    let app = &mut bench.app;
    let take = root.path(&format!("{}take.wav", "recording-".repeat(15)));
    crate::recording::fake_recording(app, &take, false);
    let name = app.focused().display_name();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    for width in [360.0, 999.0] {
        assert_eq!(header_text(&editor(&ctx, app, width), "REC ").len(), 1);
    }
    let stop = header_text(&editor(&ctx, app, 360.0), "REC ")[0].center();
    click_text(&ctx, stop, egui::PointerButton::Primary, |ui| {
        app.compact_editor(ui);
    });
    for width in [360.0, 600.0, 999.0] {
        let output = editor(&ctx, app, width);
        let text = crate::theme::painted_text(&output);
        let path = header_text(&output, "Fin");
        assert_eq!(path.len(), 1, "{width}: {text:?}");
        let title = header_text(&output, &name[..3]);
        assert_eq!(title.len(), 1, "{width}: {text:?}");
        assert!(!title[0].intersects(path[0]), "{width}");
    }
    "Ready".clone_into(&mut app.status);
    let output = editor(&ctx, app, 999.0);
    let text = crate::theme::painted_text(&output);
    let shown = ["Fin", &name[..3], "Ready"].map(|text| header_text(&output, text));
    assert!(shown.iter().all(|found| found.len() == 1), "{text:?}");
    assert!(shown[0][0].right() < shown[1][0].left() && shown[1][0].right() < shown[2][0].left());
}
