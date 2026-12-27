//! Keyable controls for generated clips.

use eframe::egui::{self, emath::Numeric};
use kinewright_core::{
    Clip, Effect, LineEnd, MODEL_EFFECT, MODEL_FLOOR_EFFECT, MODEL_SHUTTER_EFFECT, ModelCamera,
    Operation, POLYGON_SIDES, ParticleLook, SHAPE_CORNER_RADIUS, SHAPE_DRAWN, SHAPE_FILL,
    SHAPE_FILL_OPACITY, SHAPE_HEIGHT, SHAPE_OUTLINE, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH, ShapeKind,
    ShapeLook, SolidColor, TimeCode, effect_descriptor, particle_effect, shape_effect,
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

pub(super) fn owns(name: &str) -> bool {
    matches!(
        name,
        kinewright_core::SHAPE_EFFECT
            | kinewright_core::PARTICLE_EFFECT
            | MODEL_EFFECT
            | MODEL_FLOOR_EFFECT
            | MODEL_SHUTTER_EFFECT
    )
}

/// The clip and frame every row works on.
struct Row<'a> {
    clip: &'a Clip,
    effect: &'a Effect,
    at: TimeCode,
    duration: TimeCode,
}

pub(super) fn model_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    playhead_local: i64,
    duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let Some(effect) = kinewright_core::model_effect(clip) else {
        return;
    };
    let row = Row::new(clip, effect, playhead_local, duration);
    for (heading, controls) in [
        (
            "MODEL",
            &[
                ("Position X", "x_basis_points"),
                ("Position Y", "y_basis_points"),
                ("Rotation X", "rotation_x_tenths"),
                ("Rotation Y", "rotation_y_tenths"),
                ("Rotation Z", "rotation_z_tenths"),
                ("Scale", "scale_basis_points"),
                ("Lens", "lens_mm"),
            ][..],
        ),
        (
            "LIGHTING",
            &[
                ("Azimuth", "light_azimuth_tenths"),
                ("Elevation", "light_elevation_tenths"),
                ("Light", "light_basis_points"),
                ("Surround", "surround_basis_points"),
            ][..],
        ),
    ] {
        ui.add_space(space::TWO);
        ui.label(theme::caps_label(heading, color::TEXT_MUTED));
        for &(label, name) in controls {
            if name == "lens_mm" && clip.content.model_camera().is_some() {
                continue;
            }
            ui.push_id((clip.id, effect.id, name), |ui| {
                row.value(ui, label, name, pending);
            });
        }
    }
    for (kind, controls) in [
        (
            MODEL_FLOOR_EFFECT,
            &[
                ("Height", "height_basis_points"),
                ("Tilt", "tilt_tenths"),
                ("Opacity", "opacity_basis_points"),
                ("Softness", "softness_basis_points"),
            ][..],
        ),
        (MODEL_SHUTTER_EFFECT, &[("Angle", "shutter_degrees")][..]),
    ] {
        ui.add_space(space::TWO);
        let Some(effect) = clip.effects.iter().find(|effect| effect.name == kind) else {
            let mut enabled = false;
            let toggle = ui.checkbox(&mut enabled, super::effect_display_name(kind));
            record_strip_rect(kind, toggle.rect);
            if toggle.changed() {
                pending.push(super::add_effect_operation(
                    clip,
                    &effect_descriptor(kind).unwrap(),
                ));
            }
            continue;
        };
        let row = Row::new(clip, effect, playhead_local, duration);
        ui.push_id((clip.id, effect.id), |ui| {
            super::motion_enabled_row(ui, clip.id, effect, row.at, duration, pending);
            for &(label, name) in controls {
                if name == "tilt_tenths"
                    && matches!(clip.content.model_camera(), Some(ModelCamera::Matched(_)))
                {
                    continue;
                }
                ui.push_id(name, |ui| row.value(ui, label, name, pending));
            }
        });
    }
}

pub(super) fn particle_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    playhead_local: i64,
    duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let Some(effect) = particle_effect(clip) else {
        return;
    };
    let row = Row::new(clip, effect, playhead_local, duration);
    ui.add_space(space::TWO);
    ui.label(theme::caps_label("PARTICLES", color::TEXT_MUTED));
    for (label, name) in [
        ("Emitter X", "x_basis_points"),
        ("Emitter Y", "y_basis_points"),
        ("Amount", "amount"),
        ("Size", "size_basis_points"),
        ("Speed", "speed_basis_points"),
        ("Direction", "direction_tenths"),
        ("Spread", "spread_tenths"),
        ("Gravity", "gravity_basis_points"),
        ("Lifetime", "lifetime_ms"),
        ("Line width", "line_basis_points"),
        ("Shutter", "shutter_degrees"),
        ("Seed", "seed"),
    ] {
        row.value(ui, label, name, pending);
    }
    let look = ParticleLook::at(clip, row.at);
    let [r, g, b] = [look.red, look.green, look.blue]
        .map(|channel| u8::try_from(channel).expect("particle colours are in the sRGB byte range"));
    row.color(
        ui,
        "Colour",
        ["red", "green", "blue"],
        SolidColor { r, g, b },
        pending,
    );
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
    let row = Row::new(clip, effect, playhead_local, duration);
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

impl<'a> Row<'a> {
    fn new(clip: &'a Clip, effect: &'a Effect, local: i64, duration: TimeCode) -> Self {
        Self {
            clip,
            effect,
            at: TimeCode(local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET)),
            duration,
        }
    }

    fn parameter(&self, name: &str) -> &'static kinewright_core::EffectParameterDescriptor {
        effect_descriptor(&self.effect.name)
            .and_then(|descriptor| descriptor.parameter(name))
            .expect("a generated layer parameter")
    }

    /// Keys go in only while the playhead is on the clip.
    fn on_clip(&self) -> bool {
        frame_in_clip(self.at, self.duration)
    }

    fn keyed(&self, name: &str) -> bool {
        self.effect.keyframes.contains_key(name)
    }

    /// What one new value writes: a key at the playhead when it has keys.
    fn write(&self, name: &str, value: i64) -> Operation {
        let parameter = self.parameter(name);
        let mut operation = motion_static_operation(
            self.clip.id,
            self.effect.id,
            name,
            value,
            self.effect.keyframes.get(name),
            self.at,
            parameter.min..=parameter.max,
        );
        if let Operation::UpsertEffectKeyframe { key, .. } = &mut operation {
            *key = super::legal_key(&self.effect.name, name, *key);
        }
        operation
    }

    fn value(
        &self,
        ui: &mut egui::Ui,
        label: &'static str,
        name: &'static str,
        pending: &mut InspectorEdits,
    ) {
        let parameter = self.parameter(name);
        let range = parameter.min..=parameter.max;
        let mut value = (self.effect)
            .integer_parameter_at(name, self.at)
            .unwrap_or(parameter.neutral);
        let field = ui.horizontal(|ui| {
            let model = matches!(
                self.effect.name.as_str(),
                MODEL_EFFECT | MODEL_FLOOR_EFFECT | MODEL_SHUTTER_EFFECT
            );
            if model {
                ui.allocate_ui_with_layout(
                    egui::vec2(78.0, 0.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| ui.label(label),
                );
            } else {
                ui.label(label);
            }
            let editable = self.on_clip() || !self.keyed(name);
            let field = ui.add_enabled(
                editable,
                intent_drag_value(&mut value, |field| {
                    display_units(
                        field.range(range.clone()).update_while_editing(!model),
                        name,
                    )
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

pub(super) fn uses_display_units(effect: &str) -> bool {
    matches!(
        effect,
        kinewright_core::PARTICLE_EFFECT | MODEL_EFFECT | MODEL_FLOOR_EFFECT | MODEL_SHUTTER_EFFECT
    )
}

#[derive(Clone, Copy)]
pub(super) enum DisplayUnit {
    Millimetres,
    Integer,
    Milliseconds,
    Degrees,
    Tenths,
    Percent(&'static str),
}

impl DisplayUnit {
    pub(super) fn for_control(name: &str) -> Self {
        match name {
            "enabled" | "amount" | "seed" | "red" | "green" | "blue" => Self::Integer,
            "lifetime_ms" => Self::Milliseconds,
            "shutter_degrees" => Self::Degrees,
            "lens_mm" => Self::Millimetres,
            name if name.ends_with("_tenths") => Self::Tenths,
            "speed_basis_points" => Self::Percent("/s"),
            "gravity_basis_points" => Self::Percent("/s²"),
            _ => Self::Percent(""),
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Integer | Self::Tenths => "",
            Self::Milliseconds => " ms",
            Self::Millimetres => " mm",
            Self::Degrees => "°",
            Self::Percent(suffix) => suffix,
        }
    }

    pub(super) fn label(self, value: i64) -> String {
        let mut number = match self {
            Self::Tenths => degrees(value.to_f64()),
            Self::Percent(_) => percent(value.to_f64()),
            _ => value.to_string(),
        };
        number.push_str(self.suffix());
        number
    }
}

pub(super) fn display_units<'a>(field: egui::DragValue<'a>, name: &str) -> egui::DragValue<'a> {
    let unit = DisplayUnit::for_control(name);
    let field = field.suffix(unit.suffix());
    match unit {
        DisplayUnit::Integer | DisplayUnit::Degrees => field.speed(1.0),
        DisplayUnit::Milliseconds => field.speed(10.0),
        DisplayUnit::Millimetres => field.speed(1.0).custom_parser(|text| {
            text.trim()
                .trim_end_matches("mm")
                .trim()
                .parse::<i64>()
                .ok()
                .map(Numeric::to_f64)
        }),
        DisplayUnit::Tenths => field
            .speed(5.0)
            .custom_formatter(|value, _| degrees(value))
            .custom_parser(|text| {
                let degrees: f64 = text.trim().trim_end_matches('°').trim().parse().ok()?;
                Some((degrees * 10.0).round())
            }),
        DisplayUnit::Percent(_) => {
            let speed = if name == "size_basis_points" {
                1.0
            } else {
                20.0
            };
            field
                .speed(speed)
                .custom_formatter(|value, _| percent(value))
                .custom_parser(parsed_percent)
        }
    }
}

fn degrees(tenths: f64) -> String {
    format!("{:.1}°", tenths / 10.0)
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
mod shape_section_tests;
