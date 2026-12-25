use kinewright_core::{Effect, KEY_METHOD_PARAMETER, KEY_METHOD_SCREEN, ParamValue};

use super::super::mo2_tests::{CLIP, select, settle, transform_document};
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
        select(&mut app, document(), Some(CLIP), 25);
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
        let context = self.context();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
        ] {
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
