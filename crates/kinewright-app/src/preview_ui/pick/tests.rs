use kinewright_core::{
    Effect, KEY_METHOD_PARAMETER, KEY_METHOD_SCREEN, Operation, ParamValue, SolidColor, Track,
    TrackId, TrackKind,
};

use super::super::mo2_tests::{CLIP, settle, show_clip, transform_document};
use super::super::viewer_sense;
use super::*;
use crate::app::in1_tests::{in1_drain_core, in1_harness, in1_shutdown};
use crate::matte_overlay_ui::MatteTarget;
use crate::viewer_tool::{ToolKind, ViewerTool};

const KEY: EffectId = EffectId(7);
const TARGET: MatteTarget = MatteTarget::new(CLIP, KEY);
const TOOL: ViewerTool = ViewerTool {
    target: TARGET,
    kind: ToolKind::Pick,
};

fn document() -> Document {
    let mut document = transform_document(true);
    document.tracks[0].clips[0].effects.push(Effect {
        enabled: true,
        enabled_curve: None,
        id: KEY,
        name: "chroma_key".to_owned(),
        parameters: [(
            KEY_METHOD_PARAMETER.to_owned(),
            ParamValue::Integer(KEY_METHOD_SCREEN),
        )]
        .into(),
        keyframes: std::collections::BTreeMap::new(),
    });
    document.validate().expect("the fixture is a legal project");
    document
}

/// Ten pixels wide: grey on the left, a green screen with one odd pixel in it
/// on the right.
struct Drawn;

impl MatteProofSource for Drawn {
    fn matte_proof(
        &self,
        _document: Arc<Document>,
        _at: TimeCode,
        _clip: ClipId,
        _effect: EffectId,
    ) -> Result<RgbaImage, MediaError> {
        let mut pixels = Vec::new();
        for index in 0..100 {
            pixels.extend(match (index % 10, index / 10) {
                // The clip ends short of the top of the frame, and what lies
                // there is a green nobody can see.
                (_, 0) => [46, 190, 72, 12],
                (0..5, _) => [120, 120, 120, 255],
                (7, 5) => [71, 190, 47, 255],
                _ => [46, 190, 72, 255],
            });
        }
        Ok(RgbaImage {
            width: 10,
            height: 10,
            pixels,
        })
    }
}

fn image() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(400.0, 200.0))
}

struct Bench {
    ctx: egui::Context,
    app: KinewrightApp,
    engine: Arc<kinewright_media::FfmpegMediaEngine>,
}

impl Bench {
    /// The picker open on the key, with the clip's picture drawn.
    fn new() -> Self {
        let (mut app, engine) = in1_harness(document());
        show_clip(&mut app, document(), Some(CLIP), 25);
        app.focused_mut().viewer_tool = Some(TOOL);
        app.matte_overlay.report_clip_tool(TARGET, ToolKind::Pick);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut bench = Self { ctx, app, engine };
        bench.draw();
        bench
    }

    fn draw(&mut self) {
        let key = self.context().key;
        let view = Arc::new(document());
        let overlay = &mut self.app.matte_overlay;
        overlay.request_view(Arc::new(Drawn), view, key);
        for _ in 0..2_000 {
            overlay.poll(kinewright_core::TimelineRevision::default());
            if overlay.coverage_for(key).is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("the picture never came");
    }

    fn context(&self) -> MatteOverlayContext {
        self.app
            .matte_overlay_context()
            .expect("the picker is open")
    }

    fn click(&mut self, pos: egui::Pos2) {
        self.click_with(pos, |_| {});
    }

    fn click_with(&mut self, pos: egui::Pos2, before_release: impl Fn(&mut KinewrightApp)) {
        let context = self.context();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for (i, events) in [
            vec![egui::Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
        ]
        .into_iter()
        .enumerate()
        {
            if i == 2 {
                before_release(&mut self.app);
            }
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700.0, 500.0),
                )),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            let _ = self.ctx.run_ui(input, |ui| {
                let response = ui.allocate_rect(ui.max_rect(), viewer_sense(true));
                app.pick_key_colour(&response, image(), &context);
            });
            in1_drain_core(&mut self.app, 0);
        }
        settle(&mut self.app);
    }

    fn picked(&self) -> [Option<i64>; 3] {
        let clip = self.app.focused().view().clip(CLIP).expect("the clip");
        let key = clip.effects.iter().find(|effect| effect.id == KEY);
        let key = key.expect("the key");
        ["key_red", "key_green", "key_blue"].map(|name| key.static_integer_parameter(name))
    }

    fn close(mut self) {
        in1_shutdown(&mut self.app);
        drop(self.engine);
    }
}

/// A click takes the mean colour around it, in one undo step, and closes the
/// picker. Grey, and a click beside the picture, change nothing.
#[test]
fn a_click_takes_the_colour_under_it() {
    let mut bench = Bench::new();
    let before = bench.picked();
    bench.click(egui::pos2(180.0, 200.0));
    assert_eq!(bench.picked(), before, "grey is no screen");
    assert!(bench.app.matte_overlay.pick_refused());
    bench.click(egui::pos2(50.0, 50.0));
    assert_eq!(bench.picked(), before);
    assert_eq!(bench.app.focused().viewer_tool, Some(TOOL));

    bench.click(egui::pos2(390.0, 210.0));
    // One pixel in 25 is 25 codes off.
    assert_eq!(bench.picked(), [Some(47), Some(190), Some(71)]);
    assert_eq!(bench.app.focused().viewer_tool, None);
    bench.app.undo();
    settle(&mut bench.app);
    assert_eq!(bench.picked(), before);
    bench.close();
}

/// The picture on screen is of one frame. A click after the playhead moved
/// takes nothing until that frame is drawn.
#[test]
fn a_click_never_takes_a_colour_from_another_frame() {
    let mut bench = Bench::new();
    let before = bench.picked();
    bench.click(egui::pos2(180.0, 200.0));
    bench.app.projects[0].position = TimeCode(26);
    bench.click(egui::pos2(390.0, 210.0));
    assert_eq!(bench.picked(), before);
    assert!(bench.app.matte_overlay.pick_refused());
    bench.draw();
    assert!(!bench.app.matte_overlay.pick_refused());
    bench.click(egui::pos2(390.0, 210.0));
    assert_ne!(bench.picked(), before);
    bench.close();
}

/// Beside the clip's own picture there is nothing to take, in either method.
#[test]
fn a_click_where_the_clip_is_not_takes_nothing() {
    for method in [0, KEY_METHOD_SCREEN] {
        let mut bench = Bench::new();
        let key_method = Operation::SetEffectParam {
            clip: CLIP,
            effect: KEY,
            name: KEY_METHOD_PARAMETER.to_owned(),
            value: ParamValue::Integer(method),
        };
        let sent =
            (bench.app.focused_mut()).send_manual_command(kinewright_core::Command::Do(key_method));
        assert!(sent.is_ok(), "the core takes edits");
        settle(&mut bench.app);
        let key = &bench.app.focused().view().clip(CLIP).unwrap().effects[1];
        let stored = key.static_integer_parameter(KEY_METHOD_PARAMETER);
        assert_eq!(stored, Some(method));
        bench.draw();
        let before = bench.picked();
        bench.click(egui::pos2(390.0, 105.0));
        assert_eq!(bench.picked(), before, "method {method}");
        assert!(!bench.app.matte_overlay.pick_refused());
        assert_eq!(bench.app.focused().viewer_tool, Some(TOOL));
        // Just inside that edge there is.
        bench.click(egui::pos2(390.0, 125.0));
        assert_eq!(bench.picked(), [Some(46), Some(190), Some(72)]);
        bench.close();
    }
}

/// The picture to pick from is the clip's own, switched off or not, and tells
/// where the clip is not.
#[test]
fn a_disabled_clip_shows_its_picture_and_where_it_ends() {
    let (mut app, engine) = in1_harness(Document::default());
    let analysis = app.focused().analysis();
    let mut document = Document::default();
    let effect = |id, name: &str, parameters: &[(&str, i64)]| Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: name.to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
    };
    for operation in [
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            color: SolidColor {
                r: 40,
                g: 190,
                b: 70,
            },
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(1, "transform", &[("scale_percent", 50)]),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(7, "chroma_key", &[]),
        },
        Operation::SetClipEnabled {
            clip: ClipId(1),
            enabled: false,
        },
    ] {
        operation.apply(&mut document).expect("a legal edit");
    }
    let picture = UnkeyedPicture(analysis)
        .matte_proof(Arc::new(document), TimeCode(5), ClipId(1), KEY)
        .expect("a picture");
    let green = colour_at(&picture, egui::vec2(0.5, 0.5)).expect("the clip is here");
    assert!(green[1] > 150 && is_screen_color(green), "{green:?}");
    for beside in [[0.1, 0.1], [0.9, 0.5], [0.0, 1.0]] {
        assert_eq!(colour_at(&picture, beside.into()), None, "{beside:?}");
    }
    in1_shutdown(&mut app);
    drop(engine);
}

/// The matte and the picture to pick from never stand in for each other.
#[test]
fn the_matte_is_not_a_picture_to_pick_from() {
    let mut bench = Bench::new();
    let picking = bench.context().key;
    assert!(bench.app.matte_overlay.coverage_for(picking).is_some());
    bench
        .app
        .matte_overlay
        .report_clip_tool(TARGET, ToolKind::Matte);
    let matte = bench.context().key;
    assert_ne!(matte, picking);
    assert!(bench.app.matte_overlay.coverage_for(picking).is_none());
    assert!(bench.app.matte_overlay.needs_view(matte));
    bench.close();
}

#[test]
fn screen_picker_sees_the_shifted_solid_before_picture_effects() {
    let (mut app, engine) = in1_harness(Document::default());
    let analysis = app.focused().analysis();
    let mut document = Document::default();
    let effect = |id, name: &str, parameters: &[(&str, i64)]| Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: name.to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
    };
    for operation in [
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            color: SolidColor { r: 0, g: 255, b: 0 },
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(1, "transform", &[("scale_percent", 50), ("y_percent", 10)]),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(
                7,
                "chroma_key",
                &[(KEY_METHOD_PARAMETER, KEY_METHOD_SCREEN)],
            ),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(
                8,
                "gaussian_blur",
                &[("radius_basis_points", 500), ("edge_token", 1)],
            ),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(
                9,
                "glow",
                &[("threshold_percent", 0), ("tint_percent", 100)],
            ),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect(
                10,
                "drop_shadow",
                &[
                    ("angle_centidegrees", 18_000),
                    ("distance_basis_points", 1200),
                    ("softness_basis_points", 0),
                    ("opacity_percent", 100),
                ],
            ),
        },
        Operation::SetClipEnabled {
            clip: ClipId(1),
            enabled: false,
        },
    ] {
        operation.apply(&mut document).expect("a legal edit");
    }
    let shown = unkeyed_picture(&document, ClipId(1)).unwrap();
    let picture = UnkeyedPicture(analysis)
        .matte_proof(Arc::new(document), TimeCode(5), ClipId(1), KEY)
        .expect("a picture");
    in1_shutdown(&mut app);
    drop(engine);

    // The solid spans 35% to 85% of the frame. Only its shadow reaches 91%.
    for y in [0.6, 0.8] {
        assert_eq!(colour_at(&picture, egui::vec2(0.5, y)), Some([0, 255, 0]));
    }
    for y in [0.3, 0.91] {
        assert_eq!(colour_at(&picture, egui::vec2(0.5, y)), None, "y={y}");
    }
    // A uniform interior can hide a blur even when it is still running.
    for effect in &shown.clip(ClipId(1)).unwrap().effects {
        if effect.name != "transform" {
            assert!(!effect.is_enabled_at(TimeCode(5)), "{}", effect.name);
        }
    }
}

#[test]
fn a_pick_cannot_recolour_a_key_restored_on_release() {
    let mut bench = Bench::new();
    let before = bench.picked();
    let mut effect = document().clip(CLIP).unwrap().effects[1].clone();
    assert_eq!(effect.id, KEY);
    effect
        .parameters
        .insert("key_red".to_owned(), ParamValue::Integer(10));
    let swap = vec![
        Operation::RemoveEffect {
            clip: CLIP,
            effect: KEY,
        },
        Operation::AddEffect { clip: CLIP, effect },
    ];
    bench
        .app
        .focused_mut()
        .send_manual_command(kinewright_core::Command::DoBatch(swap))
        .unwrap();
    settle(&mut bench.app);
    let replacement = bench.picked();
    assert_ne!(replacement, before);
    bench.app.focused_mut().viewer_tool = Some(TOOL);
    bench
        .app
        .matte_overlay
        .report_clip_tool(TARGET, ToolKind::Pick);
    bench.draw();
    bench.click_with(egui::pos2(390.0, 210.0), |app| {
        app.undo();
        assert!(app.focused().history_pending());
    });
    assert_eq!(bench.picked(), before);
    bench.app.redo();
    settle(&mut bench.app);
    assert_eq!(bench.picked(), replacement);
    bench.close();
}
