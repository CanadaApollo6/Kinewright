use kinewright_core::{AutomationCurve, Document, Keyframe, KeyframeInterpolation, ParamValue};

use super::mo2_tests::{CLIP, select, settle, transform_document};
use super::*;
use crate::app::in1_tests::{in1_drain_core, in1_harness, in1_shutdown};
use crate::matte_overlay_ui::{feather_handle_point, rotation_handle_point, window_handle_points};
use crate::viewer_tool::{ToolChoice, ToolKind, ViewerTool};

const MASK: EffectId = EffectId(7);
const TARGET: MatteTarget = MatteTarget::new(CLIP, MASK);

fn image() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(400.0, 225.0))
}

/// A turned, shrunken clip with a mask, so a wrong step through its transform
/// shows in what a drag writes. The playhead is on the clip's frame 5.
fn document(parameters: &[(&str, i64)]) -> Document {
    let mut document = transform_document(true);
    let effects = &mut document.tracks[0].clips[0].effects;
    for (name, value) in [
        ("scale_percent", 80),
        ("scale_x_percent", 75),
        ("rotation_centidegrees", 9_000),
    ] {
        effects[0]
            .parameters
            .insert(name.to_owned(), ParamValue::Integer(value));
    }
    effects.push(Effect {
        enabled: true,
        enabled_curve: None,
        id: MASK,
        name: "mask".to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
    });
    document.validate().expect("the fixture is a legal project");
    document
}

struct Bench {
    ctx: egui::Context,
    app: KinewrightApp,
    engine: Arc<kinewright_media::FfmpegMediaEngine>,
    time: f64,
}

impl Bench {
    fn new(document: Document) -> Self {
        let (mut app, engine) = in1_harness(document.clone());
        select(&mut app, document, Some(CLIP), 25);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut bench = Self {
            ctx,
            app,
            engine,
            time: 0.0,
        };
        bench
            .app
            .matte_overlay
            .report_clip_tool(TARGET, ToolKind::Handles);
        bench.frame(Vec::new());
        bench
    }

    fn context(&self) -> MatteOverlayContext {
        self.app.matte_overlay_context().expect("the handles show")
    }

    fn window(&self, index: usize) -> (MatteWindowParams, MatteFrame) {
        let context = self.context();
        (context.matte.windows[index], context.frame(image()))
    }

    fn mask(&self) -> Effect {
        let clip = self.app.focused().view().clip(CLIP).expect("the clip");
        clip.effects[1].clone()
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        self.time += 0.05;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 500.0),
            )),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let _ = self.ctx.run_ui(input, |ui| {
            let response = ui.allocate_rect(ui.max_rect(), viewer_sense(true));
            let context = app.matte_overlay_context().expect("the handles show");
            app.handle_matte_pointer(&response, image(), &context);
        });
        in1_drain_core(&mut self.app, 0);
    }

    fn drag(&mut self, from: egui::Pos2, path: &[egui::Pos2]) {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(from), button(from, true)]);
        for to in path {
            self.frame(vec![egui::Event::PointerMoved(*to)]);
        }
        self.frame(vec![button(*path.last().expect("a path"), false)]);
        settle(&mut self.app);
    }

    fn undo(&mut self) {
        self.app.undo();
        settle(&mut self.app);
    }

    fn close(mut self) {
        in1_shutdown(&mut self.app);
        drop(self.engine);
    }
}

fn near(value: i64, expected: i64) {
    assert!((value - expected).abs() <= 2, "{value} for {expected}");
}

/// Every handle writes its own value, through a clip that is turned and
/// scaled differently each way.
#[test]
fn the_handles_move_size_turn_and_soften_a_window() {
    let mut bench = Bench::new(document(&[
        ("window_count", 2),
        ("window1_center_x_basis_points", 5_000),
    ]));
    let stored = (*bench.app.focused().document).clone();
    bench.app.matte_overlay.select_window(1, 2);
    // The clip is 0.6 as wide and 0.8 as high, turned a quarter clockwise:
    // its right is the picture's down and its down is the picture's left.
    let centre = image().center();
    let (width, height) = (400.0 * 0.6, 225.0 * 0.8);
    let down = |pixels: f32| egui::vec2(0.0, pixels);
    let left = |pixels: f32| egui::vec2(-pixels, 0.0);

    let to = centre + down(width * 0.1);
    bench.drag(centre, &[centre + down(5.0), to]);
    near(bench.window(1).0.center_x_bp, 6_000);
    near(bench.window(1).0.center_y_bp, 5_000);

    let (window, frame) = bench.window(1);
    let right = window_handle_points(&window, frame)[3];
    assert!((right - (to + down(width * 0.25))).length() < 0.1);
    bench.drag(right, &[right + down(3.0), to + down(width * 0.3)]);
    near(bench.window(1).0.half_width_bp, 3_000);

    let (window, frame) = bench.window(1);
    let handle = feather_handle_point(&window, frame);
    // Half the window's half height further out is a feather of a half.
    let softer = handle + left(height * 0.125);
    bench.drag(handle, &[handle + left(3.0), softer]);
    near(bench.window(1).0.feather_bp, 5_000);
    let (window, frame) = bench.window(1);
    let settled = feather_handle_point(&window, frame);
    assert!((settled - softer).length() < 0.1, "it stays in the hand");
    bench.drag(settled, &[settled - left(40.0), to]);
    assert_eq!(bench.window(1).0.feather_bp, 0, "no softer than hard");

    let (window, frame) = bench.window(1);
    let arm = rotation_handle_point(&window, frame);
    // Up is the picture's right; its down is a quarter turn on from there.
    bench.drag(arm, &[arm + down(8.0), to + down(120.0)]);
    near(bench.window(1).0.rotation_cd, 9_000);

    assert_eq!(bench.window(0).0, MatteWindowParams::NEUTRAL);
    for _ in 0..5 {
        bench.undo();
    }
    assert_eq!(
        *bench.app.focused().document,
        stored,
        "one undo for each drag"
    );
    bench.close();
}

/// Dragging an old single shape makes it a window that starts where the shape
/// was, and one undo brings the old mask back.
#[test]
fn dragging_an_old_shape_makes_it_a_window_in_one_undo_step() {
    let old = [("width_percent", 50), ("height_percent", 50)];
    let mut bench = Bench::new(document(&old));
    let stored = (*bench.app.focused().document).clone();
    let centre = image().center();
    let to = centre + egui::vec2(0.0, 24.0);
    bench.drag(centre, &[centre + egui::vec2(0.0, 6.0), to]);
    let mask = bench.mask();
    let windows = kinewright_core::mask_windows(&mask).expect("windows");
    assert_eq!(windows.window_count, 1);
    near(windows.windows[0].center_x_bp, 6_000);
    assert_eq!(windows.windows[0].half_width_bp, 2_500);
    bench.undo();
    assert_eq!(*bench.app.focused().document, stored);
    bench.close();
}

/// A value with keys is keyed where the playhead is, so the drag shows.
#[test]
fn a_drag_keys_a_moving_window_at_the_playhead() {
    let mut document = document(&[("window_count", 1)]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    document.tracks[0].clips[0].effects[1].keyframes.insert(
        "window0_center_x_basis_points".to_owned(),
        AutomationCurve {
            keyframes: vec![key(0, 5_000), key(10, 5_000)],
            motion: None,
        },
    );
    let mut bench = Bench::new(document);
    let centre = image().center();
    let to = centre + egui::vec2(0.0, 24.0);
    bench.drag(centre, &[centre + egui::vec2(0.0, 6.0), to]);
    let mask = bench.mask();
    let curve = &mask.keyframes["window0_center_x_basis_points"];
    assert_eq!(curve.keyframes.len(), 3);
    near(curve.value_at(TimeCode(5)).expect("a value"), 6_000);
    assert_eq!(curve.value_at(TimeCode(10)), Some(5_000));
    near(bench.window(0).0.center_x_bp, 6_000);
    bench.close();
}

/// The tool belongs to the project it was opened in, colour measurements never
/// take a mask for a correction's matte, and a card that goes away takes the
/// handles with it.
#[test]
fn the_tool_stays_with_its_project_and_goes_with_its_card() {
    let mut bench = Bench::new(document(&[("window_count", 1)]));
    let app = &mut bench.app;
    let mut edits = InspectorEdits::default();
    let tool = ViewerTool {
        target: TARGET,
        kind: ToolKind::Matte,
    };
    edits.choose_viewer_tool(ToolChoice::Open(tool));
    edits.report_viewer_tool(tool);
    app.submit_inspector_edits(edits);
    assert_eq!(app.focused().viewer_tool, Some(tool));
    assert!(app.matte_overlay.matte_view());
    assert_eq!(app.matte_overlay.expanded(), Some(TARGET));
    assert_eq!(app.matte_overlay.colour_target(), None);
    // A correction's own section starts from the picture, not the matte.
    let correction = MatteTarget::new(CLIP, EffectId(3));
    app.matte_overlay.report_expanded(correction);
    assert_eq!(app.matte_overlay.colour_target(), Some(correction));
    assert!(!app.matte_overlay.matte_view());
    app.matte_overlay.expire_unreported();
    app.matte_overlay.expire_unreported();
    assert!(app.matte_overlay_context().is_none());
    bench.close();
}
