use eframe::egui;
use kinewright_core::{EffectId, ModelCamera, Operation, TimeCode};
use kinewright_media::test_support::TempDirectory;

use super::{
    camera_tests::{DEMO, camera_bench, camera_scene, choose_dolly, open_camera_scene},
    screen_tests::{bind_picture, picture, viewer},
};
use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::{Bench, Draw},
    inspector_ui::model_tests::{MODEL, enter, key, model},
    shapes_ui::tests::effect,
};

fn start(bench: &mut Bench) -> egui::Rect {
    bind_picture(bench);
    bench.press("model_match", KinewrightApp::inspector);
    let image = picture(bench);
    assert!(bench.rect("model_ring").is_none());
    assert!(bench.rect("model_light").is_none());
    image
}

// A floor rectangle projected with a 36 mm lens at 23° tilt, 37° yaw and 8° roll.
fn rectangle(image: egui::Rect, dx: f32) -> [egui::Pos2; 4] {
    [
        [1_077.068_2, 957.306_76],
        [1_508.543, 664.866],
        [1_122.826_2, 542.452],
        [716.959_7, 741.697_8],
    ]
    .map(|[x, y]| image.min + image.size() * egui::vec2((x + dx) / 1920., y / 1080.))
}

fn draw(bench: &mut Bench, [a, b, c, d]: [egui::Pos2; 4]) {
    bench.drag(a, a, viewer);
    bench.drag(b, b, viewer);
    for (start, end) in [(d, c), (b, c), (a, d)] {
        bench.drag(start, end, viewer);
    }
    bench.settle();
    picture(bench);
    assert_eq!(bench.rects("model_guide").len(), 4);
    assert!(bench.app.focused().models.picking.is_none());
}

#[test]
fn model_camera_match_opens_on_the_picture_instead_of_dragging_the_layer() {
    let dir = TempDirectory::new("camera-guides");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let before = bench.document();
    bench.app.playing = true;
    let image = start(&mut bench);
    assert!(!bench.app.playing);
    let from = image.center();
    bench.drag(from, from + egui::vec2(40., 10.), viewer);
    bench.drag(from, from, viewer);
    assert!(bench.app.focused().models.picking.is_none());
    bench.settle();
    assert_eq!(before, bench.document());
    bench.press("model_cancel", KinewrightApp::inspector);
    picture(&mut bench);
    assert!(bench.rect("model_ring").is_some());
    assert_eq!(before, bench.document());
}

#[test]
fn model_camera_match_grid_survives_confirm_and_placement_on_main_and_in_a_shot() {
    for nested in [false, true] {
        let dir = TempDirectory::new("camera-match");
        let (mut bench, _) = camera_bench(&dir, false, nested);
        bench.press("model_shutter", KinewrightApp::inspector);
        bench.settle();
        enter(&mut bench, "shutter_degrees", "135");
        key(&mut bench, "shutter_degrees");
        bench.app.send_operation(Operation::AddEffect {
            clip: MODEL,
            effect: effect(EffectId(10), "transform", &[("x_percent", -10)]),
        });
        bench.settle();
        if !nested {
            let plate = bench.document().tracks[0].clips[0].id;
            bench.app.send_operation(Operation::AddEffect {
                clip: plate,
                effect: effect(EffectId(11), "transform", &[("x_percent", 5)]),
            });
            bench.settle();
        }
        let before = bench.document();
        let source = model(&bench).clone();
        let image = start(&mut bench);
        draw(&mut bench, rectangle(image, if nested { 0. } else { 96. }));
        let grid = bench.rects("model_grid");
        assert!(grid.len() > 2);
        assert_eq!(bench.document(), before);
        bench.press("model_confirm", KinewrightApp::inspector);
        bench.settle();
        let matched = bench.document();
        let Some(ModelCamera::Matched(camera)) = model(&bench).content.model_camera() else {
            panic!("{}", bench.app.status);
        };
        assert!(camera.lens_um.abs_diff(36_000) < 3, "{camera:?}");
        assert!(camera.tilt_mdeg.abs_diff(23_000) < 2);
        assert!(camera.yaw_mdeg.abs_diff(37_000) < 2);
        assert!(camera.roll_mdeg.abs_diff(8_000) < 2);
        assert_eq!(camera.center_x_ppm, if nested { 600_000 } else { 650_000 });
        assert_eq!(camera.center_y_ppm, 500_000);
        assert_eq!(model(&bench).effects, source.effects);
        assert_eq!(
            model(&bench).content.model_screen(),
            source.content.model_screen()
        );
        bind_picture(&mut bench);
        picture(&mut bench);
        assert_eq!(bench.rects("model_grid"), grid);
        let from = bench.rect("model_ring").unwrap().center();
        bench.drag(from, from + egui::vec2(24., 12.), viewer);
        bench.settle();
        assert_ne!(model(&bench).effects, source.effects);
        bind_picture(&mut bench);
        picture(&mut bench);
        assert_eq!(bench.rects("model_grid"), grid);
        for expected in [matched, before] {
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), expected);
        }
    }
}

#[test]
fn model_camera_bad_guides_can_be_repaired_and_cancelled_after_a_valid_fit() {
    let dir = TempDirectory::new("camera-repair");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let before = bench.document();
    let image = start(&mut bench);
    let [a, b, c, d] = rectangle(image, 0.);
    let bad = a + (c - b) * 0.8;
    for (start, end) in [(a, b), (d, c), (b, c), (a, bad)] {
        bench.drag(start, end, viewer);
    }
    picture(&mut bench);
    assert!(bench.rect("model_grid").is_none());
    bench.press("model_confirm", KinewrightApp::inspector);
    bench.settle();
    assert_eq!(before, bench.document());
    bench.drag(bad, d, viewer);
    picture(&mut bench);
    assert!(bench.rect("model_grid").is_some());
    bench.frame(
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        viewer,
    );
    bench.settle();
    picture(&mut bench);
    assert!(bench.rect("model_ring").is_some());
    assert!(bench.rect("model_grid").is_none());
    assert_eq!(bench.document(), before);
}

#[test]
fn model_camera_match_drops_a_stale_frame_revision_selection_or_grant() {
    let dir = TempDirectory::new("camera-stale-match");
    let (mut bench, _) = camera_bench(&dir, false, false);
    for change in ["time", "seek", "revision", "clip", "grant"] {
        bench.app.focused_mut().select_clip(MODEL);
        bench.app.focused_mut().position = TimeCode(30);
        let image = start(&mut bench);
        draw(&mut bench, rectangle(image, 0.));
        assert!(bench.rect("model_grid").is_some());
        match change {
            "time" => bench.app.focused_mut().position = TimeCode(31),
            "seek" => bench.app.seek_to(TimeCode(30)),
            "revision" => bench.add_marker(),
            "clip" => bench.app.focused_mut().selection = crate::selection::Selection::Empty,
            "grant" => bench.app.focused().source_admission.revoke_legacy_media(),
            _ => unreachable!(),
        }
        bench.settle();
        picture(&mut bench);
        assert!(bench.rect("model_grid").is_none(), "{change}");
        bench.frame(Vec::new(), KinewrightApp::inspector);
        assert!(bench.rect("model_confirm").is_none(), "{change}");
        assert!(model(&bench).content.model_camera().is_none());
    }
}

#[test]
fn model_camera_overlap_requires_an_optical_centre_and_allows_offscreen_input() {
    use kinewright_core::{TrackId, TrackKind};
    let dir = TempDirectory::new("camera-centre");
    let (mut bench, _) = camera_scene(&dir, false, false, |doc| {
        let track = TrackId(20);
        doc.tracks
            .insert(0, crate::timeline_ui::empty_track(track, TrackKind::Video));
        Operation::AddCompositeClip {
            track,
            composite: DEMO,
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(100),
        }
        .apply(doc)
        .unwrap();
    });
    let image = start(&mut bench);
    // All four corners lie below the optical centre, one pixel above the frame.
    let shifted = rectangle(image, 0.).map(|p| p - egui::vec2(0., image.height() * 541. / 1080.));
    draw(&mut bench, shifted);
    assert!(bench.rect("model_grid").is_none());
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.shows("optical centre"));
    bench.press("model_optical", KinewrightApp::inspector);
    enter(&mut bench, "model_optical_y", "-1");
    picture(&mut bench);
    assert!(bench.rect("model_grid").is_some());
    bench.press("model_confirm", KinewrightApp::inspector);
    bench.settle();
    let Some(ModelCamera::Matched(camera)) = model(&bench).content.model_camera() else {
        panic!("{}", bench.app.status)
    };
    assert_eq!(camera.center_y_ppm, -926);
    assert!(camera.lens_um.abs_diff(36_000) < 3);
}

#[test]
fn model_camera_matching_over_a_file_camera_survives_save_and_reopen_in_a_shot() {
    let dir = TempDirectory::new("camera-save");
    let (mut bench, _) = camera_bench(&dir, false, true);
    enter(&mut bench, "lens_mm", "85");
    bench.press("model_floor", KinewrightApp::inspector);
    bench.settle();
    enter(&mut bench, "tilt_tenths", "19.5");
    let fitted = model(&bench).clone();
    choose_dolly(&mut bench);
    let with_file = bench.document();
    let image = start(&mut bench);
    let corners = rectangle(image, 0.);
    draw(&mut bench, corners);
    assert!(bench.rect("model_grid").is_some());
    bench.press("model_line:0", KinewrightApp::inspector);
    // The first and fourth edges meet here. The selected edge owns this endpoint.
    let moved = corners[0] + (corners[1] - corners[0]) * 0.1;
    bench.drag(corners[0], moved, viewer);
    picture(&mut bench);
    let edited = bench.rects("model_guide")[0];
    let expected = egui::Rect::from_two_pos(moved, corners[1]);
    assert!(edited.min.distance(expected.min) < 0.001);
    assert!(edited.max.distance(expected.max) < 0.001);
    let grid = bench.rects("model_grid");
    assert!(!grid.is_empty());
    bench.press("model_confirm", KinewrightApp::inspector);
    bench.settle();
    let matched = bench.document();
    assert!(matches!(
        model(&bench).content.model_camera(),
        Some(ModelCamera::Matched(_))
    ));
    assert_eq!(model(&bench).effects, fitted.effects);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), with_file);
    bench.app.redo();
    bench.settle();
    assert_eq!(bench.document(), matched);
    bench
        .app
        .write_project(&dir.path("edit.kinewright"))
        .unwrap();
    drop(bench);
    let mut bench = open_camera_scene(&dir, true);
    assert_eq!(bench.document(), matched);
    picture(&mut bench);
    assert_eq!(bench.rects("model_grid"), grid);
    bench.press("model_camera", KinewrightApp::inspector);
    bench.press("model_camera_fitted", KinewrightApp::inspector);
    bench.settle();
    assert_eq!(model(&bench), &fitted);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.rect("lens_mm").is_some() && bench.rect("tilt_tenths").is_some());
}

#[test]
fn model_camera_rejects_an_old_picture_and_quits_when_the_open_timeline_changes() {
    let dir = TempDirectory::new("camera-stale-timeline");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let before = bench.document();
    bench.app.seek_to(TimeCode(30));
    bench.press("model_match", KinewrightApp::inspector);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.rect("model_confirm").is_none());
    let image = start(&mut bench);
    draw(&mut bench, rectangle(image, 0.));
    assert!(bench.rect("model_grid").is_some());
    bench.app.open_shot(DEMO);
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), DEMO);
    assert!(bench.app.focused().models.matching.is_none());
    assert_eq!(bench.document(), before);
}

#[test]
fn model_camera_match_survives_scrolling_between_the_picture_and_controls() {
    fn dock(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        app.end_shape_gestures(ui.ctx());
        app.monitor_dock(ui);
    }
    let dir = TempDirectory::new("camera-dock");
    let (mut bench, _) = camera_bench(&dir, false, false);
    bench.screen = egui::vec2(800., 360.);
    bind_picture(&mut bench);
    let scroll = |bench: &mut Bench, y: f32, delta: f32| {
        let pointer = egui::pos2(100., y);
        bench.frame(vec![egui::Event::PointerMoved(pointer)], dock);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., delta),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        bench.frame(vec![wheel], dock);
        for _ in 0..15 {
            bench.frame(Vec::new(), dock);
        }
    };
    scroll(&mut bench, 70., 0.);
    let before = bench.document();
    let program = bench.rect("program_picture").unwrap();
    let button = bench.rect("model_match").unwrap();
    assert!(button.center().y > bench.screen.y, "{button:?}");
    // The inspector has its own scrollbar inside the monitor dock.
    let reach = |bench: &mut Bench, name: &str| {
        for y in [70., 305., 305.] {
            let rect = bench.rect(name).unwrap();
            if (310. ..350.).contains(&rect.center().y) {
                return;
            }
            scroll(bench, y, 326. - rect.center().y);
        }
        let target = bench.rect(name).unwrap();
        assert!(
            (310. ..350.).contains(&target.center().y),
            "{name} {target:?}"
        );
    };
    reach(&mut bench, "model_match");
    let target = bench.rect("model_match").unwrap();
    assert!(bench.app.can_match_camera(), "not enabled at {target:?}");
    bench.press("model_match", dock);
    assert!(
        bench.app.focused().models.matching.is_some(),
        "missed {target:?} now at {:?} ({:?})",
        bench.rect("model_match"),
        bench.rect("program_picture")
    );
    scroll(&mut bench, 70., 900.);
    scroll(&mut bench, 70., 900.);
    assert!(bench.rect("model_cancel").is_some(), "{}", bench.app.status);
    let image = bench.rect("program_picture").unwrap();
    assert!((image.center() - program.center()).length() < 1.);
    let [a, b, c, d] = rectangle(image, 0.);
    for (from, to) in [(a, b), (d, c), (b, c), (a, d)] {
        bench.drag(from, to, dock);
    }
    bench.frame(Vec::new(), dock);
    assert_eq!(bench.rects("model_guide").len(), 4);
    assert!(bench.rects("model_grid").len() > 2);
    assert_eq!(bench.document(), before);
    reach(&mut bench, "model_confirm");
    bench.press("model_confirm", dock);
    bench.settle();
    let Some(ModelCamera::Matched(camera)) = model(&bench).content.model_camera() else {
        panic!("{}", bench.app.status);
    };
    assert!(camera.lens_um.abs_diff(36_000) < 5, "{camera:?}");
    bench.app.undo();
    bench.settle();
    assert_eq!(before, bench.document());
}

#[test]
fn camera_guides_survive_window_focus_loss() {
    let dir = TempDirectory::new("camera-focus");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let image = start(&mut bench);
    draw(&mut bench, rectangle(image, 0.));
    let lines = bench.rects("model_guide");
    bench.frame(vec![egui::Event::WindowFocused(false)], viewer);
    bench.frame(vec![egui::Event::WindowFocused(true)], viewer);
    assert_eq!(bench.rects("model_guide"), lines);
    assert!(bench.rect("model_grid").is_some());
}

fn edit_center(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    app.end_shape_gestures(ui.ctx());
    app.inspector(ui);
}

fn with_transcript_selection(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    app.end_shape_gestures(ui.ctx());
    // Transcript checks Escape before the inspector is drawn.
    if !ui.ctx().egui_wants_keyboard_input() {
        assert!(
            !ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)),
            "Transcript took Escape from the optical centre"
        );
    }
    app.inspector(ui);
}

fn type_center(bench: &mut Bench, field: &str, panel: Draw) -> Vec<egui::Rect> {
    let image = start(bench);
    draw(bench, rectangle(image, 0.));
    let grid = bench.rects("model_grid");
    assert!(!grid.is_empty());
    bench.press("model_optical", panel);
    bench.press(field, panel);
    bench.frame(vec![egui::Event::Text("123".into())], panel);
    assert!(bench.shows("123"));
    grid
}

fn check_cancelled_center(bench: &mut Bench, grid: &[egui::Rect]) {
    bench.frame(Vec::new(), edit_center);
    assert!(bench.shows("960") && bench.shows("540"));
    picture(bench);
    assert_eq!(bench.rects("model_grid"), grid);
    bench.frame(vec![escape_key()], viewer);
    assert!(bench.app.focused().models.matching.is_none());
}

#[test]
fn escape_in_the_optical_center_field_preserves_the_draft() {
    let dir = TempDirectory::new("camera-field");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let grid = type_center(&mut bench, "model_optical_x", edit_center);
    bench.frame(vec![escape_key()], edit_center);
    check_cancelled_center(&mut bench, &grid);
}

#[test]
fn escape_cancels_the_optical_center_before_transcript() {
    let dir = TempDirectory::new("camera-transcript");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let grid = type_center(&mut bench, "model_optical_y", with_transcript_selection);
    bench.frame(vec![escape_key()], with_transcript_selection);
    check_cancelled_center(&mut bench, &grid);
}

#[test]
fn escape_cancels_the_optical_center_as_the_window_regains_focus() {
    let dir = TempDirectory::new("camera-refocus");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let grid = type_center(&mut bench, "model_optical_x", with_transcript_selection);
    bench.frame_with_focus(
        vec![egui::Event::WindowFocused(false)],
        false,
        with_transcript_selection,
    );
    bench.frame(
        vec![egui::Event::WindowFocused(true), escape_key()],
        with_transcript_selection,
    );
    check_cancelled_center(&mut bench, &grid);
}

#[test]
fn escape_cancels_the_optical_center_as_the_window_loses_focus() {
    let dir = TempDirectory::new("camera-blur");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let grid = type_center(&mut bench, "model_optical_y", with_transcript_selection);
    bench.frame_with_focus(
        vec![escape_key(), egui::Event::WindowFocused(false)],
        false,
        with_transcript_selection,
    );
    bench.frame(
        vec![egui::Event::WindowFocused(true)],
        with_transcript_selection,
    );
    check_cancelled_center(&mut bench, &grid);
}

#[test]
fn modified_escape_keeps_the_optical_center_text_for_enter() {
    let dir = TempDirectory::new("camera-shift-escape");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let grid = type_center(&mut bench, "model_optical_x", edit_center);
    for modifiers in [
        egui::Modifiers::SHIFT,
        egui::Modifiers::CTRL,
        egui::Modifiers::ALT,
    ] {
        bench.frame(vec![key_event(egui::Key::Escape, modifiers)], edit_center);
        assert!(bench.shows("123"), "{modifiers:?}");
    }
    bench.frame(
        vec![key_event(egui::Key::Enter, egui::Modifiers::NONE)],
        edit_center,
    );
    bench.frame(Vec::new(), edit_center);
    assert!(bench.shows("123"));
    picture(&mut bench);
    assert_ne!(bench.rects("model_grid"), grid);
    assert!(bench.app.focused().models.matching.is_some());
}

fn escape_key() -> egui::Event {
    key_event(egui::Key::Escape, egui::Modifiers::NONE)
}

fn key_event(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

#[test]
fn escape_outside_the_inspector_leaves_the_camera_guides_alone() {
    fn text_field(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        app.end_shape_gestures(ui.ctx());
        let field = ui.text_edit_singleline(&mut String::new());
        if !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            field.request_focus();
        }
    }
    let dir = TempDirectory::new("camera-escape");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let image = start(&mut bench);
    draw(&mut bench, rectangle(image, 0.));
    let lines = bench.rects("model_guide");
    bench.frame(Vec::new(), text_field);
    bench.frame(vec![escape_key()], text_field);
    picture(&mut bench);
    assert_eq!(bench.rects("model_guide"), lines);
    // If the focused widget disappears, the next Escape belongs to the guides.
    bench.frame(Vec::new(), text_field);
    bench.frame(Vec::new(), |app, ui| app.end_shape_gestures(ui.ctx()));
    bench.frame(vec![escape_key()], viewer);
    assert!(bench.app.focused().models.matching.is_none());
}
