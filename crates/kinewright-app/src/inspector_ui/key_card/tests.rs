use kinewright_core::{
    AutomationCurve, Document, Keyframe, KeyframeInterpolation, SolidColor, Track, TrackId,
    TrackKind, effect_descriptor,
};

use super::super::{add_effect_operation, motion_section};
use super::*;
use crate::viewer_tool::{ToolChoice, ViewerTool};

const CLIP: ClipId = ClipId(1);

/// A clip with the key the "+" button adds, or an old one.
fn document(old: bool) -> Document {
    let mut document = Document::default();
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
    ] {
        operation.apply(&mut document).unwrap();
    }
    let clip = document.clip(CLIP).unwrap().clone();
    let mut add = add_effect_operation(&clip, &effect_descriptor("chroma_key").unwrap());
    if let Operation::AddEffect { effect, .. } = &mut add
        && old
    {
        effect.parameters.clear();
    }
    add.apply(&mut document).unwrap();
    document
}

fn key(document: &Document) -> &Effect {
    &document.clip(CLIP).unwrap().effects[0]
}

/// One frame of the section, then a press on a control when one is named.
fn section(document: &mut Document, press: Option<&str>) -> (Vec<String>, InspectorEdits) {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let frame = |document: &Document, events| {
        let clip = document.clip(CLIP).unwrap().clone();
        let mut pending = InspectorEdits::default();
        let _ = crate::mixer_ui::take_strip_rects();
        let size = egui::vec2(600.0, 3_000.0);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            let length = TimeCode(200);
            motion_section(ui, &clip, 10, length, length, false, &mut pending);
        });
        let text = crate::theme::painted_text(&output);
        (text, pending, crate::mixer_ui::take_strip_rects())
    };
    frame(document, Vec::new());
    let (text, mut pending, rects) = frame(document, Vec::new());
    if let Some(control) = press {
        let pos = (rects.iter().find(|(name, _)| name == control))
            .unwrap_or_else(|| panic!("no `{control}` in {rects:?}"))
            .1
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(document, vec![egui::Event::PointerMoved(pos), button(true)]);
        pending = frame(document, vec![button(false)]).1;
        for operation in pending.operations() {
            operation.apply(document).unwrap();
        }
    }
    (text, pending)
}

#[test]
fn a_new_key_takes_the_screen_out_and_an_old_one_keeps_its_controls() {
    let has = |text: &[String], label: &str| text.iter().any(|text| text == label);
    let mut new = document(false);
    assert!(is_screen(key(&new), TimeCode(0)));
    let (text, edits) = section(&mut new, None);
    assert!(edits.operations().is_empty(), "looking changes nothing");
    for label in [
        "Pick colour",
        "Matte",
        "Green",
        "Screen removal",
        "Edge softness",
    ] {
        assert!(has(&text, label), "{label} in {text:?}");
    }
    assert!(!has(&text, "Threshold"));

    let mut old = document(true);
    let (text, _) = section(&mut old, None);
    assert!(has(&text, "Threshold") && has(&text, "Spill removal"));
    assert!(!text.iter().any(|text| text.contains('_')), "{text:?}");
    assert!(!has(&text, "Screen removal"));
    section(&mut old, Some("Screen"));
    assert!(is_screen(key(&old), TimeCode(0)));
    let (text, _) = section(&mut old, None);
    assert!(has(&text, "Screen removal") && !has(&text, "Threshold"));
}

#[test]
fn a_reset_key_still_takes_the_screen_out() {
    let mut document = document(false);
    for name in ["screen_removal_percent", "threshold_percent"] {
        Operation::SetEffectParam {
            clip: CLIP,
            effect: key(&document).id,
            name: name.to_owned(),
            value: ParamValue::Integer(70),
        }
        .apply(&mut document)
        .unwrap();
    }
    section(&mut document, Some("motion_reset_effect"));
    let key = key(&document);
    assert!(is_screen(key, TimeCode(0)));
    let removal = key.integer_parameter_at("screen_removal_percent", TimeCode(0));
    assert_eq!(removal, Some(25));
}

/// Reset puts back what the key uses. The other way keeps its values, and an
/// old key says nothing it did not say before.
#[test]
fn reset_leaves_the_other_way_alone() {
    let read = |document: &Document, name: &str| key(document).parameters.get(name).cloned();
    for (old, own, other) in [
        (true, "threshold_percent", "screen_removal_percent"),
        (false, "screen_removal_percent", "threshold_percent"),
    ] {
        let mut document = document(old);
        let effect = key(&document).id;
        let set = |name: &str| Operation::SetEffectParam {
            clip: CLIP,
            effect,
            name: name.to_owned(),
            value: ParamValue::Integer(70),
        };
        set(own).apply(&mut document).unwrap();
        section(&mut document, Some("motion_reset_effect"));
        assert_ne!(read(&document, own), Some(ParamValue::Integer(70)));
        let names: Vec<_> = key(&document).parameters.keys().cloned().collect();
        if old {
            let newer = |name: &String| name.starts_with("screen_") || name == "method_token";
            assert!(!names.iter().any(newer), "{names:?}");
        }
        set(other).apply(&mut document).unwrap();
        section(&mut document, Some("motion_reset_effect"));
        assert_eq!(read(&document, other), Some(ParamValue::Integer(70)));
    }
}

#[test]
fn a_picked_colour_is_keyed_where_the_colour_has_keys() {
    let mut document = document(false);
    let effect = key(&document).id;
    let hold = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect,
        name: "key_green".to_owned(),
        curve: AutomationCurve {
            keyframes: vec![hold(0, 10), hold(50, 20)],
            motion: None,
        },
    }
    .apply(&mut document)
    .unwrap();
    for operation in pick_operations(CLIP, key(&document), [46, 190, 72], TimeCode(5)) {
        operation.apply(&mut document).unwrap();
    }
    let read = |name, at| key(&document).integer_parameter_at(name, TimeCode(at));
    assert_eq!(read("key_red", 90), Some(46));
    assert_eq!(read("key_blue", 0), Some(72));
    let green = [0, 4, 5, 50].map(|at| read("key_green", at));
    assert_eq!(green, [Some(10), Some(10), Some(190), Some(20)]);
}

#[test]
fn the_card_opens_the_picker() {
    let mut document = document(false);
    let (_, edits) = section(&mut document, Some("viewer_tool"));
    let tool = ViewerTool {
        target: MatteTarget::new(CLIP, key(&document).id),
        kind: ToolKind::Pick,
    };
    assert_eq!(edits.viewer_tool_choice(), Some(ToolChoice::Open(tool)));
}
