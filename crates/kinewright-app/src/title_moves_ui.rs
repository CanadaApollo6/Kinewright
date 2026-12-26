//! The In, Out and Letter spacing rows of the title inspector.

use eframe::egui;
use kinewright_core::{
    AutomationCurve, ClipId, LETTER_SPACING_MAX, LETTER_SPACING_MIN, MAX_KEY_FRAME_OFFSET,
    Operation, ParamValue, Rational, TextMove, TextMovePreset, TextOrder, TextUnit, TimeCode,
    Title, TitleAnimation,
};

use crate::{
    app::plural_s,
    inspector_ui::{
        InspectorEdits, TitleKeys, intent_drag_value, intent_slider, is_live_drag,
        relative_value_changed, title_param_operation,
    },
    mixer_ui::record_strip_rect,
    theme::{color, space},
};

const UNITS: [(TextUnit, &str); 3] = [
    (TextUnit::Letter, "Letters"),
    (TextUnit::Word, "Words"),
    (TextUnit::Line, "Lines"),
];
const ORDERS: [(TextOrder, &str); 3] = [
    (TextOrder::Forwards, "Forwards"),
    (TextOrder::Backwards, "Backwards"),
    (TextOrder::FromCenter, "From center"),
];

/// One end of a title, with the names its controls are found by.
struct End {
    exit: bool,
    label: &'static str,
    preset: &'static str,
    unit: &'static str,
    order: &'static str,
    delay: &'static str,
    length: &'static str,
}

const ENDS: [End; 2] = [
    End {
        exit: false,
        label: "In",
        preset: "title_in_preset",
        unit: "title_in_unit",
        order: "title_in_order",
        delay: "title_in_delay",
        length: "title_in_length",
    },
    End {
        exit: true,
        label: "Out",
        preset: "title_out_preset",
        unit: "title_out_unit",
        order: "title_out_order",
        delay: "title_out_delay",
        length: "title_out_length",
    },
];

pub(crate) fn section(
    ui: &mut egui::Ui,
    clip: ClipId,
    title: &Title,
    fps: Rational,
    playhead_local: i64,
    clip_duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let lettering = title.lettering.as_deref();
    ui.add_space(space::TWO);
    ui.strong("Text move");
    for end in &ENDS {
        let current = lettering.and_then(|held| if end.exit { held.exit } else { held.entrance });
        move_rows(ui, clip, end, current, fps, pending);
    }
    spacing_rows(ui, clip, title, playhead_local, clip_duration, pending);
}

fn set_move(clip: ClipId, exit: bool, text_move: Option<TextMove>) -> Operation {
    Operation::SetTitleAnimation {
        clip,
        animation: if exit {
            TitleAnimation::Exit(text_move)
        } else {
            TitleAnimation::Entrance(text_move)
        },
    }
}

fn move_rows(
    ui: &mut egui::Ui,
    clip: ClipId,
    end: &End,
    current: Option<TextMove>,
    fps: Rational,
    pending: &mut InspectorEdits,
) {
    let preset = current.as_ref().and_then(TextMovePreset::of);
    ui.horizontal(|ui| {
        ui.label(end.label);
        let shown = match (current, preset) {
            (None, _) => "None",
            (Some(_), Some(preset)) => preset.name(),
            (Some(_), None) => "Custom",
        };
        let combo = egui::ComboBox::from_id_salt((end.preset, clip.0))
            .selected_text(shown)
            .height(f32::INFINITY)
            .show_ui(ui, |ui| {
                let none = ui.selectable_label(current.is_none(), "None");
                record_strip_rect("title_move_none", none.rect);
                if none.clicked() && current.is_some() {
                    pending.push(set_move(clip, end.exit, None));
                }
                for option in TextMovePreset::ALL {
                    let item = ui.selectable_label(preset == Some(option), option.name());
                    record_strip_rect(option.name(), item.rect);
                    if item.clicked() && preset != Some(option) {
                        let ready = if end.exit {
                            option.exit(fps)
                        } else {
                            option.entrance(fps)
                        };
                        pending.push(set_move(clip, end.exit, Some(ready)));
                    }
                }
            });
        record_strip_rect(end.preset, combo.response.rect);
    });
    let Some(current) = current else { return };
    let mut next = current;
    ui.horizontal(|ui| {
        choice(ui, (end.unit, clip), &UNITS, &mut next.unit);
        choice(ui, (end.order, clip), &ORDERS, &mut next.order);
    });
    if next != current {
        pending.push(set_move(clip, end.exit, Some(next)));
    }
    ui.horizontal(|ui| {
        ui.label("Delay");
        // Stored in hundredths of a frame.
        let delay = ui.add(intent_drag_value(&mut next.delay_hundredths, |field| {
            field
                .range(0..=10_000)
                .speed(5.0)
                .custom_formatter(|value, _| format!("{}", value / 100.0))
                .custom_parser(|text| {
                    let frames = text.trim().parse::<f64>().ok()?;
                    Some((frames * 100.0).round())
                })
                .suffix(" f")
                .update_while_editing(false)
        }));
        ui.label("Length");
        let length = ui.add(intent_drag_value(&mut next.length_frames, |field| {
            field
                .range(1..=10_000)
                .speed(0.2)
                .suffix(" f")
                .update_while_editing(false)
        }));
        for (name, response) in [(end.delay, delay), (end.length, length)] {
            record_strip_rect(name, response.rect);
            if response.drag_started() {
                pending.begin_gesture();
            }
            if relative_value_changed(&response) {
                let operation = set_move(clip, end.exit, Some(next));
                if is_live_drag(&response) {
                    let key = format!("{name}:{}", clip.0);
                    pending.push_live_value(operation, key, next == current);
                } else {
                    pending.push_value(operation, next == current);
                }
            }
        }
    });
}

fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    (name, clip): (&'static str, ClipId),
    options: &[(T, &'static str)],
    current: &mut T,
) {
    let shown = options.iter().find(|(value, _)| value == current);
    let combo = egui::ComboBox::from_id_salt((name, clip.0))
        .selected_text(shown.map_or("", |(_, label)| label))
        .show_ui(ui, |ui| {
            for (value, label) in options {
                let item = ui.selectable_value(current, *value, *label);
                record_strip_rect(label, item.rect);
            }
        });
    record_strip_rect(name, combo.response.rect);
}

fn spacing_rows(
    ui: &mut egui::Ui,
    clip: ClipId,
    title: &Title,
    playhead_local: i64,
    clip_duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let at = TimeCode(playhead_local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET));
    let curve = (title.lettering.as_deref()).and_then(|held| held.spacing_curve.as_ref());
    let shown = i64::from(title.letter_spacing_at(at));
    let live_key = format!("title_spacing:{}", clip.0);
    if curve.is_some() {
        ui.horizontal(|ui| {
            ui.label(format!("Letter spacing: {shown}"));
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
        });
    } else {
        let mut value = shown;
        let slider = ui.add(intent_slider(
            &mut value,
            LETTER_SPACING_MIN..=LETTER_SPACING_MAX,
            |slider| slider.text("Letter spacing").integer(),
        ));
        record_strip_rect("title_spacing", slider.rect);
        if slider.drag_started() {
            pending.begin_gesture();
        }
        if slider.changed() {
            let operation =
                title_param_operation(clip, "letter_spacing", ParamValue::Integer(value));
            if is_live_drag(&slider) {
                pending.push_live_value(operation, live_key.clone(), value == shown);
            } else {
                pending.push_value(operation, value == shown);
            }
        }
    }
    let keys = TitleKeys {
        clip,
        curve,
        range: LETTER_SPACING_MIN..=LETTER_SPACING_MAX,
        at,
        value: shown,
        clip_duration,
        live_key: &live_key,
        buttons: ["title_spacing_add_key", "title_spacing_clear"],
    };
    if let Some((write, live)) = keys.show(ui, pending) {
        let next = write.into_curve();
        let unchanged = next.as_ref() == curve;
        let operation = Operation::SetTitleAnimation {
            clip,
            animation: TitleAnimation::LetterSpacing(next),
        };
        if live {
            pending.push_live_value(operation, live_key, unchanged);
        } else {
            pending.push_value(operation, unchanged);
        }
    }
}

/// The edits that take a frame's keys out of a title's own curves. A curve
/// left without keys is cleared.
pub(crate) fn without_keys_at(clip: ClipId, title: &Title, frame: TimeCode) -> Vec<Operation> {
    let without = |curve: Option<&AutomationCurve>| {
        let curve = curve?;
        let mut keyframes = curve.keyframes.clone();
        keyframes.retain(|key| key.at != frame);
        (keyframes.len() != curve.keyframes.len()).then(|| {
            (!keyframes.is_empty()).then_some(AutomationCurve {
                motion: None,
                keyframes,
            })
        })
    };
    let words = without(title.words_revealed_curve.as_deref())
        .map(|curve| Operation::SetTitleRevealCurve { clip, curve });
    let spacing = title.lettering.as_ref();
    let spacing = without(spacing.and_then(|held| held.spacing_curve.as_ref())).map(|curve| {
        Operation::SetTitleAnimation {
            clip,
            animation: TitleAnimation::LetterSpacing(curve),
        }
    });
    words.into_iter().chain(spacing).collect()
}

/// What the status line says after an edit.
pub(crate) fn status(clip: ClipId, animation: &TitleAnimation) -> String {
    let (end, text_move) = match animation {
        TitleAnimation::Entrance(text_move) => ("text entrance", text_move),
        TitleAnimation::Exit(text_move) => ("text exit", text_move),
        TitleAnimation::LetterSpacing(None) => {
            return format!("Cleared the letter spacing keys on title clip {clip}");
        }
        TitleAnimation::LetterSpacing(Some(curve)) => {
            let keys = curve.keyframes.len();
            return format!(
                "Set {keys} letter spacing keyframe{} on title clip {clip}",
                plural_s(keys)
            );
        }
    };
    match text_move {
        None => format!("Removed the {end} from title clip {clip}"),
        Some(text_move) => {
            let name = TextMovePreset::of(text_move).map_or("custom", TextMovePreset::name);
            format!("Set the {end} on title clip {clip}: {name}")
        }
    }
}

#[cfg(test)]
mod tests {
    use kinewright_core::{Keyframe, KeyframeInterpolation};

    use super::*;

    const CLIP: ClipId = ClipId(2);

    fn fps() -> Rational {
        Rational::new(30, 1).unwrap()
    }

    type Placed = Vec<(String, egui::Rect)>;

    fn button(pressed: bool, pos: egui::Pos2) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// The rows for one title, as a person sees and presses them.
    struct Rows {
        ctx: egui::Context,
        title: Title,
        time: f64,
    }

    impl Rows {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            Self {
                ctx,
                title: Title {
                    text: "Maya Chen".to_owned(),
                    ..Title::default()
                },
                time: 0.0,
            }
        }

        fn show(&mut self, events: Vec<egui::Event>) -> (egui::FullOutput, InspectorEdits) {
            self.time += 0.1;
            let mut pending = InspectorEdits::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 700.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let output = self.ctx.clone().run_ui(input, |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                section(ui, CLIP, &self.title, fps(), 9, TimeCode(60), &mut pending);
            });
            (output, pending)
        }

        fn edits(&mut self, events: Vec<egui::Event>) -> (Placed, InspectorEdits) {
            let (_, pending) = self.show(events);
            (crate::mixer_ui::take_strip_rects(), pending)
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> (Placed, Vec<Operation>) {
            let (rects, pending) = self.edits(events);
            (rects, pending.operations().to_vec())
        }

        /// Every text on the screen.
        fn words(&mut self, events: Vec<egui::Event>) -> Vec<String> {
            let shapes = self.show(events).0.shapes;
            let text = |shape: egui::epaint::ClippedShape| match shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            };
            shapes.into_iter().filter_map(text).collect()
        }

        /// The middle of a control.
        fn place(&mut self, name: &str) -> egui::Pos2 {
            self.frame(Vec::new());
            let (rects, _) = self.frame(Vec::new());
            let found = rects.iter().find(|(shown, _)| shown == name);
            let found = found.unwrap_or_else(|| panic!("{name} is not on {rects:?}"));
            found.1.center()
        }

        /// Press a control and return the edits it made, after applying them.
        fn press(&mut self, name: &str) -> Vec<Operation> {
            let at = self.place(name);
            let mut edits = self
                .frame(vec![egui::Event::PointerMoved(at), button(true, at)])
                .1;
            edits.extend(self.frame(vec![button(false, at)]).1);
            for edit in &edits {
                self.apply(edit);
            }
            edits
        }

        fn apply(&mut self, edit: &Operation) {
            let mut lettering = self
                .title
                .lettering
                .take()
                .map_or_else(Default::default, |l| *l);
            match edit {
                Operation::SetTitleAnimation { animation, .. } => match animation.clone() {
                    TitleAnimation::Entrance(text_move) => lettering.entrance = text_move,
                    TitleAnimation::Exit(text_move) => lettering.exit = text_move,
                    TitleAnimation::LetterSpacing(curve) => lettering.spacing_curve = curve,
                },
                Operation::SetTitleParam {
                    name,
                    value: ParamValue::Integer(value),
                    ..
                } if name == "letter_spacing" => {
                    lettering.spacing = i16::try_from(*value).unwrap();
                }
                edit => panic!("{edit:?}"),
            }
            self.title.lettering = Some(Box::new(lettering));
        }
    }

    #[test]
    fn a_move_is_picked_changed_and_removed() {
        let mut rows = Rows::new();
        assert!(rows.press("title_in_preset").is_empty());
        let rise = TextMovePreset::Rise.entrance(fps());
        assert_eq!(rows.press("Rise"), [set_move(CLIP, false, Some(rise))]);

        rows.press("title_in_unit");
        let words = TextMove {
            unit: TextUnit::Word,
            ..rise
        };
        assert_eq!(rows.press("Words"), [set_move(CLIP, false, Some(words))]);
        rows.press("title_in_order");
        let from_center = TextMove {
            order: TextOrder::FromCenter,
            ..words
        };
        let edits = rows.press("From center");
        assert_eq!(edits, [set_move(CLIP, false, Some(from_center))]);

        rows.press("title_out_preset");
        let slide = TextMovePreset::Slide.exit(fps());
        assert_eq!(rows.press("Slide"), [set_move(CLIP, true, Some(slide))]);

        rows.press("title_in_preset");
        assert_eq!(rows.press("title_move_none"), [set_move(CLIP, false, None)]);
        assert_eq!(rows.title.lettering.as_ref().unwrap().exit, Some(slide));
    }

    /// Drag a control twice and return the values it asked for. Each drag is
    /// one undo step: it opens a gesture once, and every edit has its key.
    fn dragged(rows: &mut Rows, name: &str, key: &str) -> Vec<i64> {
        let mut values = Vec::new();
        for _ in 0..2 {
            let at = rows.place(name);
            let mut frames = vec![vec![egui::Event::PointerMoved(at), button(true, at)]];
            for step in [20.0, 40.0] {
                frames.push(vec![egui::Event::PointerMoved(at + egui::vec2(step, 0.0))]);
            }
            frames.push(vec![button(false, at + egui::vec2(40.0, 0.0))]);
            let mut gestures = 0;
            for events in frames {
                let (_, pending) = rows.edits(events);
                gestures += usize::from(pending.gesture_started());
                for edit in pending.operations() {
                    assert_eq!(pending.coalesce_key(), Some(key), "{edit:?}");
                    assert_eq!(gestures, 1, "the gesture opens before the first edit");
                    values.push(match edit {
                        Operation::SetTitleAnimation {
                            animation: TitleAnimation::Entrance(Some(text_move)),
                            ..
                        } => text_move.delay_hundredths.into(),
                        Operation::SetTitleParam {
                            value: ParamValue::Integer(value),
                            ..
                        } => *value,
                        edit => panic!("{edit:?}"),
                    });
                    rows.apply(edit);
                }
            }
            assert_eq!(gestures, 1, "each drag opens one gesture");
        }
        values
    }

    #[test]
    fn a_drag_on_the_delay_is_one_live_edit() {
        let mut rows = Rows::new();
        rows.apply(&set_move(
            CLIP,
            false,
            Some(TextMovePreset::Rise.entrance(fps())),
        ));
        let mut last = 96;
        let values = dragged(&mut rows, "title_in_delay", "title_in_delay:2");
        assert!(values.len() >= 4, "{values:?}");
        for value in values {
            assert!(value >= last, "{value} after {last}");
            last = value;
        }
        assert!(last > 96);
    }

    #[test]
    fn a_drag_on_the_letter_spacing_is_one_live_edit() {
        let mut rows = Rows::new();
        let values = dragged(&mut rows, "title_spacing", "title_spacing:2");
        assert!(values.len() >= 4, "{values:?}");
        assert!(values[0] < values[1], "{values:?}");
        let shown = rows.title.letter_spacing_at(TimeCode::ZERO);
        assert_eq!(i64::from(shown), *values.last().unwrap());
    }

    /// Hundredths that no binary fraction holds: 0.29 * 100 is just under 29.
    #[test]
    fn a_typed_delay_keeps_its_hundredths() {
        for (text, hundredths) in [("0.29", 29), ("0.58", 58), ("1.14", 114), ("2.3", 230)] {
            let mut rows = Rows::new();
            let rise = TextMovePreset::Rise.entrance(fps());
            rows.apply(&set_move(CLIP, false, Some(rise)));
            assert!(rows.press("title_in_delay").is_empty());
            rows.frame(Vec::new());
            rows.frame(vec![egui::Event::Text(text.to_owned())]);
            let enter = |pressed| egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let mut edits = rows.frame(vec![enter(true)]).1;
            edits.extend(rows.frame(vec![enter(false)]).1);
            let typed = TextMove {
                delay_hundredths: hundredths,
                ..rise
            };
            assert_eq!(edits, [set_move(CLIP, false, Some(typed))], "{text}");
        }
    }

    /// The buttons say what they do by their labels alone.
    #[test]
    fn the_key_buttons_have_no_hover_text() {
        let mut rows = Rows::new();
        rows.title.lettering = Some(Box::new(kinewright_core::Lettering {
            spacing_curve: Some(AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode(0),
                    value: 80,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            }),
            ..Default::default()
        }));
        for name in ["title_spacing_add_key", "title_spacing_clear"] {
            let at = rows.place(name);
            let before = rows.words(Vec::new());
            assert!(!before.is_empty());
            rows.words(vec![egui::Event::PointerMoved(at)]);
            for _ in 0..30 {
                assert_eq!(rows.words(Vec::new()), before, "{name}");
            }
        }
    }

    #[test]
    fn spacing_keys_start_from_what_shows_and_leave_with_their_frame() {
        let mut rows = Rows::new();
        rows.title.lettering = Some(Box::new(kinewright_core::Lettering {
            spacing: 80,
            ..Default::default()
        }));
        let curve = |keys: &[(i64, i64)]| AutomationCurve {
            motion: None,
            keyframes: keys
                .iter()
                .map(|(at, value)| Keyframe {
                    at: TimeCode(*at),
                    value: *value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        };
        let spacing = |curve| Operation::SetTitleAnimation {
            clip: CLIP,
            animation: TitleAnimation::LetterSpacing(curve),
        };
        let edits = rows.press("title_spacing_add_key");
        assert_eq!(edits, [spacing(Some(curve(&[(9, 80)])))]);
        assert_eq!(rows.press("title_spacing_clear"), [spacing(None)]);

        rows.apply(&spacing(Some(curve(&[(0, 300), (20, 0)]))));
        rows.title.words_revealed_curve = Some(Box::new(curve(&[(20, 1)])));
        assert_eq!(
            without_keys_at(CLIP, &rows.title, TimeCode(20)),
            [
                Operation::SetTitleRevealCurve {
                    clip: CLIP,
                    curve: None
                },
                spacing(Some(curve(&[(0, 300)]))),
            ]
        );
        assert!(without_keys_at(CLIP, &rows.title, TimeCode(5)).is_empty());
    }
}
