use kinewright_core::{
    AutomationCurve, Command, Document, Keyframe, KeyframeInterpolation, MotionFollower,
    MotionSample, MotionTarget, MotionTrack, ParamValue, TrackMotion,
};

use super::mo2_tests::{CLIP, settle, show_clip, transform_document};
use super::*;
use crate::app::in1_tests::{in1_drain_core, in1_harness, in1_shutdown};
use crate::matte_overlay_ui::{feather_handle_point, rotation_handle_point, window_handle_points};
use crate::project::ProjectSession;
use crate::viewer_tool::{ToolChoice, ToolKind, ViewerTool};
use kinewright_project::sidecar::SidecarMode;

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
        show_clip(&mut app, document, Some(CLIP), 25);
        app.focused_mut().viewer_tool = Some(ViewerTool {
            target: TARGET,
            kind: ToolKind::Handles,
        });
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
        for project in 0..self.app.projects.len() {
            in1_drain_core(&mut self.app, project);
        }
    }

    /// Open a tool the way its card does.
    fn open(&mut self, kind: ToolKind) -> ViewerTool {
        let tool = ViewerTool {
            target: TARGET,
            kind,
        };
        let mut edits = InspectorEdits::default();
        edits.choose_viewer_tool(ToolChoice::Open(tool));
        self.app.submit_inspector_edits(edits);
        assert_eq!(self.app.focused().viewer_tool, Some(tool));
        tool
    }

    fn edit(&mut self, operations: Vec<Operation>) {
        let before = self.app.focused().revision;
        let sent = (self.app.focused_mut()).send_manual_command(Command::DoBatch(operations));
        assert!(sent.is_ok(), "the core takes edits");
        settle(&mut self.app);
        assert_ne!(
            self.app.focused().revision,
            before,
            "the edit is a legal one"
        );
    }

    /// Press, move along a path and hold on.
    fn grab(&mut self, from: egui::Pos2, path: &[egui::Pos2]) {
        let press = egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(from), press]);
        for to in path {
            self.frame(vec![egui::Event::PointerMoved(*to)]);
        }
    }

    fn drag(&mut self, from: egui::Pos2, path: &[egui::Pos2]) {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.grab(from, path);
        self.frame(vec![button(*path.last().expect("a path"), false)]);
        settle(&mut self.app);
    }

    fn undo(&mut self) {
        self.app.undo();
        settle(&mut self.app);
    }

    fn redo(&mut self) {
        self.app.redo();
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

/// An effect with the mask's number.
fn successor(name: &str) -> Operation {
    Operation::AddEffect {
        clip: CLIP,
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: MASK,
            name: name.to_owned(),
            parameters: std::collections::BTreeMap::new(),
            keyframes: std::collections::BTreeMap::new(),
        },
    }
}

const GONE: Operation = Operation::RemoveEffect {
    clip: CLIP,
    effect: MASK,
};

/// The mask replaced in its place, as applying a saved move does it.
fn swapped() -> Vec<Operation> {
    let Operation::AddEffect { clip, effect } = successor("mask") else {
        unreachable!()
    };
    let index = 1;
    let next = Operation::InsertEffect {
        clip,
        index,
        effect,
    };
    vec![GONE, next]
}

/// An edit that is none of the mask's business.
fn elsewhere(percent: i64) -> Vec<Operation> {
    let name = "scale_percent".to_owned();
    vec![Operation::SetEffectParam {
        clip: CLIP,
        effect: EffectId(2),
        name,
        value: ParamValue::Integer(percent),
    }]
}

/// Numbers are given out again. An open tool goes with the effect it was
/// opened on, and neither its successor nor an undo brings it back.
#[test]
fn an_open_tool_goes_with_its_effect() {
    let edits = [
        vec![GONE],
        vec![Operation::DeleteClip { clip: CLIP }],
        vec![GONE, successor("chroma_key")],
    ];
    for edit in edits {
        let mut bench = Bench::new(document(&[("window_count", 1)]));
        let tool = bench.open(ToolKind::Matte);
        // Its own values are the tool's business.
        bench.edit(vec![Operation::SetEffectParam {
            clip: CLIP,
            effect: MASK,
            name: "window0_feather_basis_points".to_owned(),
            value: ParamValue::Integer(300),
        }]);
        assert_eq!(bench.app.focused().viewer_tool, Some(tool));

        bench.edit(edit.clone());
        assert_eq!(bench.app.focused().viewer_tool, None, "{edit:?}");
        assert!(bench.app.matte_overlay_context().is_none(), "{edit:?}");
        bench.undo();
        assert_eq!(bench.app.focused().viewer_tool, None, "{edit:?}");
        bench.close();
    }
}

/// Only the edit that swaps the mask, undone or done again, closes the tool
/// and ends a drag. The edits before and after it leave both alone.
#[test]
fn a_swap_closes_the_tool_and_later_edits_do_not() {
    let mut bench = Bench::new(document(&[("window_count", 1)]));
    let open = Some(bench.open(ToolKind::Handles));
    bench.edit(elsewhere(70));
    bench.edit(swapped());
    assert_eq!(bench.app.focused().viewer_tool, None);

    // The successor holds a single shape, which the drag makes a window.
    bench.open(ToolKind::Handles);
    let centre = image().center();
    let to = |y| centre + egui::vec2(0.0, y);
    bench.drag(centre, &[to(6.0), to(12.0)]);
    bench.edit(elsewhere(60));
    for _ in 0..2 {
        bench.undo();
        assert_eq!(bench.app.focused().viewer_tool, open);
    }
    for _ in 0..2 {
        bench.redo();
        assert_eq!(bench.app.focused().viewer_tool, open);
    }
    // A held drag outlives the undo of another edit, not that of the swap.
    bench.grab(to(12.0), &[to(20.0), to(26.0)]);
    assert!(bench.app.matte_overlay.drag().is_some());
    bench.undo();
    bench.undo();
    assert!(bench.app.matte_overlay.drag().is_some());
    bench.undo();
    assert_eq!(bench.mask().parameters.len(), 0, "the successor, untouched");
    assert!(bench.app.matte_overlay.drag().is_some());
    bench.undo();
    assert!(bench.app.matte_overlay.drag().is_none());
    assert_eq!(bench.app.focused().viewer_tool, None);

    bench.open(ToolKind::Handles);
    bench.redo();
    assert_eq!(bench.app.focused().viewer_tool, None, "swapped again");
    bench.undo();

    // A new edit drops the swap from the history for good.
    bench.open(ToolKind::Handles);
    bench.edit(elsewhere(50));
    for _ in 0..3 {
        bench.undo();
        bench.redo();
        bench.redo();
        assert_eq!(bench.app.focused().viewer_tool, open);
    }
    bench.close();
}

/// A clip can take the number, the source and the mask of the one it replaced
/// in the same edit. The tool still belongs to the one it was opened on.
#[test]
fn a_tool_never_crosses_to_a_clip_with_the_same_number() {
    let mut document = document(&[("window_count", 1)]);
    let mut other = document.tracks[0].clips[0].clone();
    other.id = kinewright_core::ClipId(CLIP.0 - 1);
    other.timeline_start = TimeCode(100);
    other.effects.clear();
    document.tracks[0].clips.push(other);
    document.duration = TimeCode(130);
    document.validate().expect("a legal project");
    let solid = Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode(20),
        duration: TimeCode(30),
        color: kinewright_core::SolidColor { r: 9, g: 9, b: 9 },
    };
    let same_source = Operation::AddClip {
        track: TrackId(1),
        asset: kinewright_core::AssetId(1),
        at: TimeCode(20),
        source: TimeCode(0)..TimeCode(30),
    };
    for next in [solid, same_source] {
        let mut bench = Bench::new(document.clone());
        let swap = vec![
            Operation::DeleteClip { clip: CLIP },
            next.clone(),
            successor("mask"),
        ];
        bench.edit(swap.clone());
        assert_eq!(bench.app.focused().viewer_tool, None, "{next:?}");
        // The same swap once more: now both clips are alike in every way.
        for _ in 0..2 {
            bench.open(ToolKind::Handles);
            bench.edit(swap.clone());
            assert_eq!(bench.app.focused().viewer_tool, None, "{next:?}");
        }
        for back in [true, true, true, false, false, false] {
            bench.open(ToolKind::Handles);
            let context = bench.context();
            bench.app.matte_overlay.begin_drag(MatteDrag {
                session_id: context.key.session_id,
                target: TARGET,
                window: 0,
                hit: crate::matte_overlay_ui::MatteHit::Move,
                start: context.matte.windows[0],
                start_pointer: image().center(),
            });
            if back {
                bench.undo();
            } else {
                bench.redo();
            }
            assert_eq!(bench.app.focused().viewer_tool, None, "{next:?} {back}");
            assert!(bench.app.matte_overlay.drag().is_none(), "{next:?} {back}");
        }
        bench.close();
    }
}

/// A project that arrives whole, without the edits that made it, keeps the
/// tool open only on the very effect it was opened on.
#[test]
fn a_project_from_elsewhere_keeps_the_tool_on_the_same_effect_only() {
    let start = document(&[("window_count", 1)]);
    let mut unrelated = start.clone();
    unrelated.tracks[0].clips[0].effects[0]
        .parameters
        .insert("scale_percent".to_owned(), ParamValue::Integer(40));
    let mut other_mask = start.clone();
    other_mask.tracks[0].clips[0].effects[1] =
        document(&[("window_count", 2)]).tracks[0].clips[0].effects[1].clone();
    let mut other_clip = start.clone();
    other_clip.tracks[0].clips[0].content =
        kinewright_core::ClipContent::Solid(kinewright_core::SolidColor { r: 9, g: 9, b: 9 });
    for (arrived, stays) in [
        (start.clone(), true),
        (unrelated, true),
        (other_mask, false),
        (other_clip, false),
    ] {
        let mut bench = Bench::new(start.clone());
        let tool = bench.open(ToolKind::Handles);
        let before = Arc::clone(&bench.app.focused().document);
        bench.app.focused_mut().adopt_document(Arc::new(arrived));
        bench.app.settle_viewer_tool(0, &before, None, None);
        assert_eq!(bench.app.focused().viewer_tool, stays.then_some(tool));
        assert_eq!(bench.app.matte_overlay_context().is_some(), stays);
        bench.close();
    }
}

/// A project that comes with another effect under the number closes the tool,
/// whichever way it came.
#[test]
fn a_tool_closes_on_an_effect_it_does_not_work_on() {
    let mut bench = Bench::new(document(&[("window_count", 1)]));
    for (kind, name, fits) in [
        (ToolKind::Handles, "mask", true),
        (ToolKind::Matte, "mask", true),
        (ToolKind::Pick, "mask", false),
        (ToolKind::Handles, "chroma_key", false),
        (ToolKind::Matte, "chroma_key", true),
        (ToolKind::Pick, "chroma_key", true),
        (ToolKind::Matte, "opacity", false),
    ] {
        let tool = bench.open(kind);
        let mut other = document(&[]);
        name.clone_into(&mut other.tracks[0].clips[0].effects[1].name);
        bench.app.focused_mut().adopt_document(Arc::new(other));
        let open = bench.app.focused().viewer_tool;
        assert_eq!(open, fits.then_some(tool), "{kind:?} on {name}");
    }
    bench.close();
}

/// A choice is what the viewer draws next. The card that made it was drawn
/// with the old tool, which stays closed.
#[test]
fn a_choice_of_tool_shows_at_once_and_a_closed_tool_stays_closed() {
    let mut bench = Bench::new(document(&[("window_count", 1)]));
    let handles = bench.open(ToolKind::Handles);
    assert!(bench.app.matte_overlay_context().is_some());
    assert!(!bench.app.matte_overlay.matte_view());
    let matte = ViewerTool {
        kind: ToolKind::Matte,
        ..handles
    };
    for (choice, shown) in [
        (ToolChoice::Open(matte), Some(true)),
        (ToolChoice::Open(handles), Some(false)),
        (ToolChoice::Close, None),
    ] {
        let mut edits = InspectorEdits::default();
        let old = bench.app.focused().viewer_tool.expect("an open tool");
        edits.choose_viewer_tool(choice);
        edits.report_viewer_tool(old);
        bench.app.submit_inspector_edits(edits);
        bench.app.matte_overlay.expire_unreported();
        let app = &bench.app;
        let seen = (app.matte_overlay_context()).map(|_| app.matte_overlay.matte_view());
        assert_eq!(seen, shown, "{choice:?}");
    }
    bench.close();
}

/// While a matte is drawn in the background the window asks to be drawn again,
/// so the matte shows with the mouse at rest.
#[test]
fn a_matte_on_its_way_shows_without_the_mouse() {
    let mut bench = Bench::new(document(&[("window_count", 1)]));
    bench.open(ToolKind::Matte);
    let mut waits = Vec::new();
    for _ in 0..4 {
        let app = &mut bench.app;
        app.matte_overlay.report_clip_tool(TARGET, ToolKind::Matte);
        let output = bench.ctx.run_ui(egui::RawInput::default(), |ui| {
            let context = app.matte_overlay_context().expect("the matte is open");
            let _ = app.matte_view_texture(ui.ctx(), false, &context);
        });
        let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        waits.push((bench.app.matte_overlay.view_is_pending(), delay));
    }
    let (_, delay) = (waits.iter().rev())
        .find(|(pending, _)| *pending)
        .expect("a render on its way");
    assert!(*delay <= std::time::Duration::from_millis(50), "{waits:?}");
    bench.close();
}

/// A single shape that follows a saved track stays one: its handles show where
/// it is, and no drag of any length writes a window's values.
#[test]
fn a_followed_single_shape_is_not_dragged() {
    let mut document = document(&[("width_percent", 50), ("height_percent", 50)]);
    let sample = |frame| MotionSample {
        frame: TimeCode(frame),
        center: [5_000, 5_000],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 10_000,
        held: false,
        pose_carried: false,
        recovered: false,
    };
    let track = MotionTrack {
        timeline: kinewright_core::MAIN_TIMELINE,
        source_clip: Some(CLIP),
        source_signature: "b".repeat(64),
        center: [5_000, 5_000],
        box_size: [1_000, 1_000],
        step_frames: 10,
        corrections: Vec::new(),
        motion: TrackMotion::Position,
        samples: [20, 30].map(sample).to_vec(),
        followers: vec![MotionFollower {
            clip: CLIP,
            effect: MASK,
            target: MotionTarget::Mask,
            signature: "a".repeat(64),
        }],
    };
    document.motion_tracks.insert("Subject".to_owned(), track);
    document.validate().expect("a legal project");
    let mut bench = Bench::new(document);
    let stored = (*bench.app.focused().document).clone();
    let centre = image().center();
    let steps = [6.0, 12.0, 18.0, 24.0].map(|y| centre + egui::vec2(0.0, y));
    bench.grab(centre, &steps);
    assert!(bench.app.matte_overlay.drag().is_none());
    settle(&mut bench.app);
    assert_eq!(*bench.app.focused().document, stored);
    bench.close();
}

/// Every frame of a drag stands on its own: until the project holds windows,
/// it brings them along.
#[test]
fn every_frame_of_a_first_drag_makes_the_window() {
    let bench = Bench::new(document(&[("width_percent", 50)]));
    let context = bench.context();
    let mut next = context.matte.windows[0];
    let drag = MatteDrag {
        session_id: context.key.session_id,
        target: TARGET,
        window: 0,
        hit: crate::matte_overlay_ui::MatteHit::Move,
        start: next,
        start_pointer: image().center(),
    };
    next.center_x_bp += 700;
    let (operations, _) = context.drag_operations(&drag, &next);
    let mut document = (*bench.app.focused().document).clone();
    for operation in &operations {
        operation.apply(&mut document).expect("a legal edit");
    }
    let clip = document.clip(CLIP).expect("the clip");
    let windows = kinewright_core::mask_windows(&clip.effects[1]).expect("a window");
    assert_eq!(windows.windows[0].center_x_bp, 5_700);
    bench.close();
}

/// A drag changes the project it began in. It ends when another takes the
/// focus, though that one holds the same clip, effect and open tool.
#[test]
fn a_drag_belongs_to_one_project() {
    let document = document(&[("window_count", 1)]);
    let mut bench = Bench::new(document.clone());
    bench.open(ToolKind::Handles);
    let second = ProjectSession::create(
        2,
        "B",
        document.clone(),
        kinewright_project::bundle::BundleWriteAdmission::new_document(),
        None,
        crate::media_access::MediaBackend::Engine(Arc::clone(&bench.engine)),
        &SidecarMode::None,
        None,
        None,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
        &bench.app.data_dir,
    );
    bench.app.projects.push(second.expect("a second project"));
    let tool = bench.app.focused().viewer_tool;
    let second = &mut bench.app.projects[1];
    second.selected_clip = Some(CLIP);
    second.position = TimeCode(25);
    second.viewer_tool = tool;

    let centre = image().center();
    let to = |y| centre + egui::vec2(0.0, y);
    bench.grab(centre, &[to(6.0), to(12.0)]);
    let begun = bench.app.matte_overlay.drag().expect("a drag");
    bench.app.focus_project(1);
    assert!(bench.app.matte_overlay.drag().is_none(), "it ended");
    assert_eq!(bench.context().target, TARGET, "B's own tool shows");
    // Even one that was still held writes nothing here.
    bench.app.matte_overlay.begin_drag(begun);
    bench.frame(vec![egui::Event::PointerMoved(to(24.0))]);
    bench.frame(vec![egui::Event::PointerMoved(to(30.0))]);
    settle(&mut bench.app);
    in1_drain_core(&mut bench.app, 1);
    assert_eq!(*bench.app.projects[1].document, document);
    bench.close();
}
