//! A shape clip's own controls: what it is, its size, colours and outline.

use eframe::egui;
use kinewright_core::{
    Clip, Effect, LineEnd, Operation, POLYGON_SIDES, SHAPE_CORNER_RADIUS, SHAPE_DRAWN, SHAPE_FILL,
    SHAPE_FILL_OPACITY, SHAPE_HEIGHT, SHAPE_OUTLINE, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH, ShapeKind,
    ShapeLook, SolidColor, TimeCode, effect_descriptor, shape_effect,
};

use super::{
    InspectorEdits, MAX_KEY_FRAME_OFFSET, MOTION_ADD_KEY, MOTION_CLEAR, color_keys::ColorKeys,
    effect_value_matches, frame_in_clip, intent_drag_value, is_live_drag, motion_coalesce_key,
    motion_curve_list, motion_static_operation, relative_value_changed,
};
use crate::{
    mixer_ui::record_strip_rect,
    theme::{self, color, space, type_size},
};

/// The clip and frame every row works on.
struct Row<'a> {
    clip: &'a Clip,
    effect: &'a Effect,
    at: TimeCode,
    duration: TimeCode,
}

pub(super) fn shape_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    kind: ShapeKind,
    playhead_local: i64,
    duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let Some(effect) = shape_effect(clip) else {
        return;
    };
    let row = Row {
        clip,
        effect,
        at: TimeCode(playhead_local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET)),
        duration,
    };
    ui.add_space(space::TWO);
    ui.label(theme::caps_label("SHAPE", color::TEXT_MUTED));
    kind_rows(ui, clip, kind, pending);
    let line = kind.is_line();
    row.value(
        ui,
        if line { "Length" } else { "Width" },
        SHAPE_WIDTH,
        pending,
    );
    if !line {
        row.value(ui, "Height", SHAPE_HEIGHT, pending);
    }
    if kind.has_corners() {
        row.value(ui, "Corner radius", SHAPE_CORNER_RADIUS, pending);
    }
    let look = ShapeLook::at(clip, row.at);
    if !line {
        row.color(ui, "Fill", SHAPE_FILL, look.fill, pending);
        row.value(ui, "Fill opacity", SHAPE_FILL_OPACITY, pending);
    }
    let (stroke, width) = if line {
        ("Colour", "Thickness")
    } else {
        ("Outline", "Outline width")
    };
    row.color(ui, stroke, SHAPE_OUTLINE, look.outline, pending);
    row.value(ui, width, SHAPE_OUTLINE_WIDTH, pending);
    let drawn = if line { "Drawn" } else { "Outline drawn" };
    row.value(ui, drawn, SHAPE_DRAWN, pending);
}

fn kind_rows(ui: &mut egui::Ui, clip: &Clip, kind: ShapeKind, pending: &mut InspectorEdits) {
    let mut chosen = kind;
    let plain = [
        ("Rectangle", ShapeKind::Rectangle),
        ("Ellipse", ShapeKind::Ellipse),
        ("Line", ShapeKind::ARROW),
        ("Polygon", ShapeKind::Polygon { sides: 6 }),
    ];
    let same = |other: ShapeKind| std::mem::discriminant(&other) == std::mem::discriminant(&kind);
    let name = (plain.iter()).find_map(|(name, other)| same(*other).then_some(*name));
    choice(ui, "Shape", clip, name.unwrap_or_default(), |ui| {
        for (name, other) in plain {
            let option = ui.selectable_label(same(other), name);
            record_strip_rect(name, option.rect);
            if option.clicked() && !same(other) {
                chosen = other;
            }
        }
    });
    match &mut chosen {
        ShapeKind::Line { start, end } => {
            for (label, line_end) in [("Start", start), ("End", end)] {
                choice(ui, label, clip, end_name(*line_end), |ui| {
                    for other in LineEnd::ALL {
                        ui.selectable_value(line_end, other, end_name(other));
                    }
                });
            }
        }
        ShapeKind::Polygon { sides } if matches!(kind, ShapeKind::Polygon { .. }) => {
            ui.horizontal(|ui| {
                ui.label("Sides");
                let field = ui.add(intent_drag_value(sides, |field| {
                    field.range(POLYGON_SIDES).speed(0.05)
                }));
                record_strip_rect("shape_sides", field.rect);
                sides_changed(clip, kind, *sides, &field, pending);
            });
            return;
        }
        ShapeKind::Rectangle | ShapeKind::Ellipse | ShapeKind::Polygon { .. } => {}
    }
    if chosen != kind {
        pending.push(Operation::SetShapeKind {
            clip: clip.id,
            shape: chosen,
        });
    }
}

/// A drag on the number of sides is one step to undo.
fn sides_changed(
    clip: &Clip,
    kind: ShapeKind,
    sides: u8,
    field: &egui::Response,
    pending: &mut InspectorEdits,
) {
    if field.drag_started() {
        pending.begin_gesture();
    }
    if !relative_value_changed(field) {
        return;
    }
    let shape = ShapeKind::Polygon { sides };
    let operation = Operation::SetShapeKind {
        clip: clip.id,
        shape,
    };
    if is_live_drag(field) {
        let key = format!("shape_sides:{}", clip.id.0);
        pending.push_live_value(operation, key, shape == kind);
    } else {
        pending.push_value(operation, shape == kind);
    }
}

const fn end_name(end: LineEnd) -> &'static str {
    match end {
        LineEnd::Flat => "Flat",
        LineEnd::Round => "Round",
        LineEnd::Arrow => "Arrow",
    }
}

fn choice(
    ui: &mut egui::Ui,
    label: &'static str,
    clip: &Clip,
    selected: &str,
    options: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.label(label);
        let combo = egui::ComboBox::from_id_salt(("shape", label, clip.id.0))
            .selected_text(selected)
            .show_ui(ui, options);
        record_strip_rect(label, combo.response.rect);
    });
}

impl Row<'_> {
    /// Keys go in only while the playhead is on the clip.
    fn on_clip(&self) -> bool {
        frame_in_clip(self.at, self.duration)
    }

    fn keyed(&self, name: &str) -> bool {
        self.effect.keyframes.contains_key(name)
    }

    /// What one new value writes: a key at the playhead when it has keys.
    fn write(&self, name: &str, value: i64) -> Operation {
        motion_static_operation(
            self.clip.id,
            self.effect.id,
            name,
            value,
            self.effect.keyframes.get(name),
            self.at,
            limits(name),
        )
    }

    /// One stored share, shown as a percentage, with its keys.
    fn value(
        &self,
        ui: &mut egui::Ui,
        label: &'static str,
        name: &'static str,
        pending: &mut InspectorEdits,
    ) {
        let range = limits(name);
        let neutral = effect_descriptor(&self.effect.name)
            .and_then(|descriptor| descriptor.parameter(name))
            .map_or(0, |parameter| parameter.neutral);
        let mut value = (self.effect)
            .integer_parameter_at(name, self.at)
            .unwrap_or(neutral);
        let field = ui.horizontal(|ui| {
            ui.label(label);
            let editable = self.on_clip() || !self.keyed(name);
            let field = ui.add_enabled(
                editable,
                intent_drag_value(&mut value, |field| {
                    field
                        .range(range.clone())
                        .speed(20.0)
                        .custom_formatter(|value, _| percent(value))
                        .custom_parser(parsed_percent)
                }),
            );
            badge(ui, self.keyed(name));
            field
        });
        let field = field.inner;
        record_strip_rect(name, field.rect);
        if field.drag_started() {
            pending.begin_gesture();
        }
        if field.enabled() && relative_value_changed(&field) {
            let operation = self.write(name, value);
            let unchanged = effect_value_matches(self.effect, &operation, self.at);
            if is_live_drag(&field) {
                let key = motion_coalesce_key(self.clip.id, self.effect.id, name);
                pending.push_live_value(operation, key, unchanged);
            } else {
                pending.push_value(operation, unchanged);
            }
        }
        motion_curve_list(
            ui,
            self.clip.id,
            self.effect,
            name,
            self.effect.keyframes.get(name),
            range,
            self.at,
            self.duration,
            value,
            pending,
        );
    }

    /// A colour and its keys, which its three channels take together.
    fn color(
        &self,
        ui: &mut egui::Ui,
        label: &'static str,
        names: [&'static str; 3],
        stored: SolidColor,
        pending: &mut InspectorEdits,
    ) {
        let keys = ColorKeys {
            clip: self.clip,
            effect: self.effect,
            names,
            duration: self.duration,
        };
        let keyed = keys.keyed();
        let mut rgb = [stored.r, stored.g, stored.b];
        ui.horizontal(|ui| {
            ui.label(label);
            let picker = if keyed {
                ui.add_enabled_ui(self.on_clip(), |ui| keys.picker(ui, self.at, rgb, pending))
                    .inner
            } else {
                let picker = ui.color_edit_button_srgb(&mut rgb);
                if picker.clicked() {
                    pending.begin_gesture();
                }
                if picker.changed() {
                    let (operations, unchanged) = self.plain_color(names, rgb);
                    let key = motion_coalesce_key(self.clip.id, self.effect.id, names[0]);
                    pending.extend_live_value(operations, key, unchanged);
                }
                picker
            };
            record_strip_rect(label, picker.rect);
            badge(ui, keyed);
        });
        keys.rows(ui, pending);
        ui.horizontal(|ui| {
            let add = egui::Button::new(MOTION_ADD_KEY).small();
            let add = ui.add_enabled(self.on_clip(), add);
            record_strip_rect(names[0], add.rect);
            if add.clicked() {
                pending.extend_operations(keys.with_key(self.at, None).0);
            }
            let clear = ui.add_enabled(keyed, egui::Button::new(MOTION_CLEAR).small());
            record_strip_rect(names[1], clear.rect);
            if clear.clicked() {
                let keyed = names.iter().filter(|name| self.keyed(name));
                pending.extend_operations(keyed.map(|name| Operation::ClearEffectKeyframes {
                    clip: self.clip.id,
                    effect: self.effect.id,
                    name: (*name).to_owned(),
                }));
            }
        });
    }

    /// What a new colour writes when it has no keys.
    fn plain_color(&self, names: [&str; 3], rgb: [u8; 3]) -> (Vec<Operation>, bool) {
        let operations: Vec<_> = (names.iter().zip(rgb))
            .map(|(name, channel)| self.write(name, i64::from(channel)))
            .collect();
        let unchanged = (operations.iter())
            .all(|operation| effect_value_matches(self.effect, operation, self.at));
        (operations, unchanged)
    }
}

fn badge(ui: &mut egui::Ui, keyed: bool) {
    if keyed {
        ui.colored_label(
            color::STATUS_WARNING,
            egui::RichText::new("KEYFRAMED").size(type_size::CAPTION),
        );
    }
}

fn limits(name: &str) -> std::ops::RangeInclusive<i64> {
    let parameter = effect_descriptor(kinewright_core::SHAPE_EFFECT)
        .and_then(|descriptor| descriptor.parameter(name))
        .expect("a shape parameter");
    parameter.min..=parameter.max
}

fn percent(basis_points: f64) -> String {
    let percent = basis_points / 100.0;
    if (percent - percent.round()).abs() < 0.005 {
        format!("{percent:.0} %")
    } else {
        format!("{percent:.2} %")
    }
}

fn parsed_percent(text: &str) -> Option<f64> {
    let percent: f64 = text.trim().trim_end_matches('%').trim().parse().ok()?;
    Some((percent * 100.0).round())
}

#[cfg(test)]
#[path = "shape_section_tests.rs"]
mod tests;
