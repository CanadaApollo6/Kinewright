use kinewright_core::{AutomationCurve, Document, Keyframe, SolidColor, Track, TrackId, TrackKind};

use super::super::motion_section;
use super::*;
use crate::viewer_tool::{ToolChoice, ViewerTool};

const CLIP: ClipId = ClipId(1);
const MASK: EffectId = EffectId(1);

fn document(parameters: &[(&str, i64)]) -> Document {
    let mut document = Document::default();
    let effect = Effect {
        enabled: true,
        enabled_curve: None,
        id: MASK,
        name: "mask".to_owned(),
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
            duration: TimeCode(200),
            color: SolidColor { r: 9, g: 9, b: 9 },
        },
        Operation::AddEffect { clip: CLIP, effect },
    ] {
        operation.apply(&mut document).unwrap();
    }
    document
}

fn curve(keys: &[(i64, i64)], interpolation: KeyframeInterpolation) -> AutomationCurve {
    AutomationCurve {
        keyframes: (keys.iter())
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    }
}

/// The section on its own, pressed where it was laid out at frame 10.
struct Bench {
    ctx: egui::Context,
    document: Document,
    shown: Shown,
}

impl Bench {
    fn new(parameters: &[(&str, i64)]) -> Self {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        Self {
            ctx,
            document: document(parameters),
            shown: Shown::default(),
        }
    }

    fn mask(&self) -> &Effect {
        &self.document.clip(CLIP).unwrap().effects[0]
    }

    fn windows(&self) -> MatteParams {
        mask_windows(self.mask()).expect("windows")
    }

    fn frame(
        &mut self,
        events: Vec<egui::Event>,
    ) -> (Vec<(String, egui::Rect)>, InspectorEdits, Vec<String>) {
        let mut pending = InspectorEdits::default();
        let clip = self.document.clip(CLIP).unwrap().clone();
        self.shown.clone().publish(&self.ctx);
        let _ = crate::mixer_ui::take_strip_rects();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 3_000.0),
            )),
            events,
            ..Default::default()
        };
        let output = self.ctx.run_ui(input, |ui| {
            let length = TimeCode(200);
            motion_section(ui, &clip, 10, length, length, false, &mut pending);
        });
        for operation in pending.operations() {
            operation.apply(&mut self.document).unwrap();
        }
        if let Some((window, _)) = pending.matte_selected_window() {
            self.shown.window = window;
        }
        let text = crate::theme::painted_text(&output);
        (crate::mixer_ui::take_strip_rects(), pending, text)
    }

    fn press_nth(&mut self, control: &str, nth: usize) -> InspectorEdits {
        self.frame(Vec::new());
        let (rects, ..) = self.frame(Vec::new());
        let pos = (rects.iter().filter(|(name, _)| name == control))
            .nth(nth)
            .unwrap_or_else(|| panic!("no `{control}` in {rects:?}"))
            .1
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        self.frame(vec![button(false)]).1
    }

    fn press(&mut self, control: &str) -> InspectorEdits {
        self.press_nth(control, 0)
    }
}

#[test]
fn a_new_mask_starts_with_one_window() {
    let mut document = document(&[]);
    let clip = document.clip(CLIP).unwrap().clone();
    let added = super::super::add_effect_operation(&clip, &effect_descriptor("mask").unwrap());
    added.apply(&mut document).unwrap();
    let mask = &document.clip(CLIP).unwrap().effects[1];
    assert_eq!(mask.parameters.len(), 1, "nothing but the count is written");
    let windows = mask_windows(mask).expect("windows");
    assert_eq!(windows.window_count, 1);
    assert_eq!(windows.windows[0], MatteWindowParams::NEUTRAL);
}

#[test]
fn windows_are_added_joined_chosen_and_removed() {
    let mut bench = Bench::new(&[
        ("window_count", 1),
        ("window0_center_x_basis_points", 2_000),
    ]);
    let (.., text) = bench.frame(Vec::new());
    assert!(text.iter().any(|text| text == "Centre X"), "{text:?}");
    assert!(!text.iter().any(|text| text.contains("window0_")));
    assert!(!text.iter().any(|text| text == "Combine"));
    assert!(
        bench.press("mask_remove_window").operations().is_empty(),
        "the last window stays"
    );

    bench.press("mask_add_window");
    assert_eq!(bench.windows().window_count, 2);
    assert_eq!(bench.shown.window, 1, "the new window is the one shown");
    bench.press("Ellipse");
    bench.press("Outside");
    bench.press("Intersection");
    let windows = bench.windows();
    assert_eq!(windows.combine_token, 1);
    assert_eq!(windows.windows[0].center_x_bp, 2_000);
    assert_eq!(
        (windows.windows[1].shape_token, windows.windows[1].invert),
        (2, 1)
    );

    bench.press_nth("mask_window", 0);
    assert_eq!(bench.shown.window, 0);
    bench.press("mask_remove_window");
    let windows = bench.windows();
    assert_eq!(windows.window_count, 1);
    assert_eq!(windows.windows[0].shape_token, 2, "the ellipse moved up");
}

#[test]
fn add_window_cannot_replace_a_tracked_shape_with_a_default_window() {
    let mut bench = Bench::new(&[("shape_token", 2), ("width_percent", 40)]);
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: MASK,
        name: "mask_tx".to_owned(),
        curve: curve(&[(10, 0), (20, 125_000)], KeyframeInterpolation::Linear),
    }
    .apply(&mut bench.document)
    .unwrap();
    let edits = bench.press("mask_add_window");
    assert!(edits.operations().is_empty());
    assert!(edits.matte_selected_window().is_none());
    assert!(matches!(
        bench.press("viewer_tool").viewer_tool_choice(),
        Some(ToolChoice::Open(ViewerTool {
            kind: ToolKind::Matte,
            ..
        }))
    ));
}

/// An old mask keeps its own card until it is given a second window, which
/// carries its shape and keys over.
#[test]
fn an_old_mask_keeps_its_card_until_a_window_is_added() {
    let mut bench = Bench::new(&[("shape_token", 2), ("width_percent", 40)]);
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: MASK,
        name: "center_x_percent".to_owned(),
        curve: curve(&[(0, 20), (20, 80)], KeyframeInterpolation::Linear),
    }
    .apply(&mut bench.document)
    .unwrap();
    let before = shown_windows(CLIP, bench.mask(), TimeCode(10), TimeCode(200));
    assert_eq!(before.windows[0].center_x_bp, 5_000);
    let (_, edits, text) = bench.frame(Vec::new());
    assert!(edits.operations().is_empty(), "looking changes nothing");
    for label in ["Shape", "Centre X", "Width", "Height", "Feather", "Invert"] {
        assert!(text.iter().any(|text| text == label), "{label}: {text:?}");
    }
    assert!(!text.iter().any(|text| text.contains('_')), "{text:?}");

    bench.press("mask_add_window");
    let after = mask_windows(&bench.mask().evaluated_at(TimeCode(10))).unwrap();
    assert_eq!(after.window_count, 2);
    assert_eq!(after.windows[0], before.windows[0]);
    let mask = bench.mask();
    assert!(!mask.keyframes.contains_key("center_x_percent"));
    let moved = &mask.keyframes["window0_center_x_basis_points"];
    assert_eq!(moved.value_at(TimeCode(20)), Some(8_000));
}

/// The handles on a single shape are those of the window it becomes, whatever
/// window values an older project left on it.
#[test]
fn a_single_shape_shows_the_window_it_becomes() {
    let mut document = document(&[("width_percent", 50)]);
    let mask = &mut document.tracks[0].clips[0].effects[0];
    for name in ["window0_rotation_centidegrees", "combine_token"] {
        (mask.parameters).insert(name.to_owned(), ParamValue::Integer(1));
    }
    let mask = mask.clone();
    let (at, length) = (TimeCode(0), TimeCode(200));
    let shown = shown_windows(CLIP, &mask, at, length);
    for operation in windowed(CLIP, &mask, length).0 {
        operation.apply(&mut document).unwrap();
    }
    let becomes = &document.clip(CLIP).unwrap().effects[0];
    assert_eq!(Some(shown), mask_windows(becomes));
    assert_eq!((shown.windows[0].rotation_cd, shown.combine_token), (0, 0));
}

#[test]
fn a_switch_with_keys_is_keyed_at_the_playhead_and_holds() {
    let mut bench = Bench::new(&[("window_count", 1)]);
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: MASK,
        name: "window0_invert".to_owned(),
        curve: curve(&[(0, 0)], KeyframeInterpolation::Hold),
    }
    .apply(&mut bench.document)
    .unwrap();
    bench.press("Outside");
    let invert = &bench.mask().keyframes["window0_invert"];
    assert_eq!(invert.value_at(TimeCode(9)), Some(0));
    assert_eq!(invert.value_at(TimeCode(10)), Some(1));
    // The first key on a switch without any holds as well.
    bench.press("motion_add_key");
    let keyed = bench.press_nth("motion_add_key", 1);
    let [Operation::UpsertEffectKeyframe { name, key, .. }] = keyed.operations() else {
        panic!("{:?}", keyed.operations());
    };
    assert_eq!(name, "window0_shape_token");
    assert_eq!(key.interpolation, KeyframeInterpolation::Hold);
}

/// Windows that follow a saved track, and a count with keys, keep their
/// windows until the track or the keys are taken off.
#[test]
fn a_followed_or_keyed_mask_keeps_its_windows() {
    let mut bench = Bench::new(&[("window_count", 2)]);
    bench.shown.linked = vec![MASK];
    assert!(bench.press("mask_remove_window").operations().is_empty());
    // More windows are no harm to the ones that follow.
    assert!(!bench.press("mask_add_window").operations().is_empty());
    bench.shown.linked.clear();
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: MASK,
        name: MASK_WINDOW_COUNT_PARAMETER.to_owned(),
        curve: curve(&[(0, 2), (50, 3)], KeyframeInterpolation::Hold),
    }
    .apply(&mut bench.document)
    .unwrap();
    assert!(bench.press("mask_remove_window").operations().is_empty());
    assert!(bench.press("mask_add_window").operations().is_empty());
}

#[test]
fn a_tool_opens_reports_while_its_card_is_drawn_and_closes() {
    let mut bench = Bench::new(&[("window_count", 1)]);
    let handles = ViewerTool {
        target: MatteTarget::new(CLIP, MASK),
        kind: ToolKind::Handles,
    };
    let (_, edits, _) = bench.frame(Vec::new());
    assert_eq!(edits.viewer_tool_report(), None);
    let opened = bench.press("viewer_tool");
    assert_eq!(opened.viewer_tool_choice(), Some(ToolChoice::Open(handles)));
    bench.shown.tool = Some(handles);
    let (_, edits, _) = bench.frame(Vec::new());
    assert_eq!(edits.viewer_tool_report(), Some(handles));
    let matte = ViewerTool {
        kind: ToolKind::Matte,
        ..handles
    };
    let pressed = bench.press_nth("viewer_tool", 1).viewer_tool_choice();
    assert_eq!(pressed, Some(ToolChoice::Open(matte)));
    let pressed = bench.press("viewer_tool").viewer_tool_choice();
    assert_eq!(pressed, Some(ToolChoice::Close));
}

#[test]
fn reset_puts_the_windows_back_and_keeps_how_many_there_are() {
    let mut bench = Bench::new(&[
        ("window_count", 2),
        ("combine_token", 1),
        ("invert", 1),
        ("window1_feather_basis_points", 900),
    ]);
    bench.press("motion_reset_effect");
    let neutral = MatteParams {
        enabled: 1,
        window_count: 2,
        ..MatteParams::NEUTRAL
    };
    assert_eq!(bench.windows(), neutral);
}

/// A single shape that follows a saved track has no window to hand it to.
#[test]
fn a_followed_single_shape_gets_no_window() {
    let mut bench = Bench::new(&[("width_percent", 40)]);
    bench.shown.linked = vec![MASK];
    let before = bench.document.clone();
    assert!(bench.press("mask_add_window").operations().is_empty());
    assert_eq!(bench.document, before);
}

/// The keys that say how many windows there are stay in reach at a frame
/// where they say none.
#[test]
fn the_count_row_shows_wherever_it_has_keys() {
    let mut bench = Bench::new(&[]);
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: MASK,
        name: MASK_WINDOW_COUNT_PARAMETER.to_owned(),
        curve: curve(&[(0, 0), (50, 2)], KeyframeInterpolation::Hold),
    }
    .apply(&mut bench.document)
    .unwrap();
    let (.., text) = bench.frame(Vec::new());
    assert!(text.iter().any(|text| text == "Windows"), "{text:?}");
    assert!(!text.iter().any(|text| text.contains("window_count")));
}

/// Labels name a control and explain nothing, also while the pointer rests on
/// one that cannot be pressed.
#[test]
fn a_control_that_is_off_explains_nothing() {
    let mut bench = Bench::new(&[("window_count", 1)]);
    bench.frame(Vec::new());
    let (rects, ..) = bench.frame(Vec::new());
    let (_, remove) = (rects.iter())
        .find(|(name, _)| name == "mask_remove_window")
        .expect("the button");
    let mut seen = Vec::new();
    bench.frame(vec![egui::Event::PointerMoved(remove.center())]);
    for _ in 0..120 {
        seen = bench.frame(Vec::new()).2;
    }
    assert!(seen.iter().any(|text| text == "Remove window"), "{seen:?}");
    let said = |text: &String| text.contains("Detach") || text.contains("at least one");
    assert!(!seen.iter().any(said), "{seen:?}");
}

/// Windows that only keys show are put back too.
#[test]
fn reset_covers_a_keyed_window_count() {
    let mut bench = Bench::new(&[]);
    let keys = curve(&[(0, 2)], KeyframeInterpolation::Hold);
    for operation in [
        Operation::SetEffectKeyframes {
            clip: CLIP,
            effect: MASK,
            name: MASK_WINDOW_COUNT_PARAMETER.to_owned(),
            curve: keys.clone(),
        },
        Operation::SetEffectParam {
            clip: CLIP,
            effect: MASK,
            name: "window1_feather_basis_points".to_owned(),
            value: ParamValue::Integer(900),
        },
    ] {
        operation.apply(&mut bench.document).unwrap();
    }
    bench.press("motion_reset_effect");
    let mask = bench.mask();
    assert_eq!(mask.keyframes[MASK_WINDOW_COUNT_PARAMETER], keys);
    let windows = mask_windows(&mask.evaluated_at(TimeCode(10))).unwrap();
    assert_eq!(windows.windows[1], MatteWindowParams::NEUTRAL);
}

/// The tool of another card, left over under this one's number, is not this
/// card's: nothing here is open, and it is not kept open from here.
#[test]
fn a_card_knows_only_its_own_tools() {
    let mut bench = Bench::new(&[("window_count", 1)]);
    let own = |kind| ViewerTool {
        target: MatteTarget::new(CLIP, MASK),
        kind,
    };
    bench.shown.tool = Some(own(ToolKind::Pick));
    let (_, edits, _) = bench.frame(Vec::new());
    assert_eq!(edits.viewer_tool_report(), None);
    let pressed = bench.press("viewer_tool");
    let handles = ToolChoice::Open(own(ToolKind::Handles));
    assert_eq!(pressed.viewer_tool_choice(), Some(handles));
    assert_eq!(pressed.viewer_tool_report(), None);
}
