//! The card and the viewer edits of a `mask` with windows.
//!
//! A mask's windows are the colour windows without their `matte_` prefix, so
//! adding, removing and dragging one is the colour window's own edit with the
//! names changed.

use kinewright_core::{
    MASK_COMBINE_PARAMETER, MASK_INVERT_PARAMETER, MASK_WINDOW_COUNT_PARAMETER,
    drop_unused_mask_windows, effect_descriptor, mask_window_conversion,
    mask_window_parameter_names, mask_window_reach, mask_windows,
};

use super::{
    Clip, ClipId, Effect, EffectId, InspectorEdits, KeyframeInterpolation, MATTE_ENABLED_PARAMETER,
    MATTE_WINDOW_LIMIT, MatteHit, MatteParams, MatteTarget, MatteWindowParams, Operation,
    ParamValue, TimeCode, color, effect_param_operation, frame_in_clip,
    matte_add_window_operations, matte_remove_window_operations, matte_window_drag_operations,
    motion_curve_list, motion_param_row, motion_static_operation, parameter_is_keyframed,
};
use crate::viewer_tool::{Shown, ToolKind, toggles};
use eframe::egui;

const MATTE_PREFIX: &str = "matte_";

/// `window2_feather_basis_points` → `feather_basis_points`.
fn window_control(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("window")?;
    let (window, control) = rest.split_once('_')?;
    window.parse::<usize>().ok().map(|_| control)
}

/// What a card calls one parameter of a mask or a key. Those of other effects
/// keep the name they are stored under.
pub(super) fn label(name: &str) -> &str {
    match window_control(name).unwrap_or(name) {
        "center_x_basis_points" | "center_x_percent" => "Centre X",
        "center_y_basis_points" | "center_y_percent" => "Centre Y",
        "half_width_basis_points" => "Half width",
        "half_height_basis_points" => "Half height",
        "width_percent" => "Width",
        "height_percent" => "Height",
        "rotation_centidegrees" if name.starts_with("window") => "Rotation",
        "feather_basis_points" | "feather_percent" => "Feather",
        "shape_token" => "Shape",
        MASK_INVERT_PARAMETER if name == MASK_INVERT_PARAMETER => "Invert",
        MASK_INVERT_PARAMETER => "Invert window",
        _ if name == MASK_WINDOW_COUNT_PARAMETER => "Windows",
        _ if name == MASK_COMBINE_PARAMETER => "Combine",
        _ => super::key_card::label(name),
    }
}

/// The mask with windows, and the edits that turn the stored one into it.
/// There are none when it already has them.
pub(crate) fn windowed(
    clip: ClipId,
    effect: &Effect,
    duration: TimeCode,
) -> (Vec<Operation>, Effect) {
    let operations = mask_window_conversion(clip, effect, duration);
    let mut effect = effect.clone();
    drop_unused_mask_windows(&mut effect);
    for operation in &operations {
        match operation {
            Operation::SetEffectParam { name, value, .. } => {
                effect.parameters.insert(name.clone(), value.clone());
            }
            Operation::SetEffectKeyframes { name, curve, .. } => {
                effect.keyframes.insert(name.clone(), curve.clone());
            }
            Operation::ClearEffectKeyframes { name, .. } => {
                effect.keyframes.remove(name);
            }
            _ => {}
        }
    }
    (operations, effect)
}

/// The windows a mask shows at one of its frames. A single shape is shown as
/// the window it would become.
pub(crate) fn shown_windows(
    clip: ClipId,
    effect: &Effect,
    at: TimeCode,
    duration: TimeCode,
) -> MatteParams {
    let windowed = windowed(clip, effect, duration).1;
    mask_windows(&windowed.evaluated_at(at)).unwrap_or(MatteParams::NEUTRAL)
}

/// The same windows on a colour correction.
fn as_matte(mask: &Effect) -> Effect {
    let mut matte = Effect {
        name: "primary_correction".to_owned(),
        parameters: (mask.parameters.iter())
            .map(|(name, value)| (format!("{MATTE_PREFIX}{name}"), value.clone()))
            .collect(),
        keyframes: (mask.keyframes.iter())
            .map(|(name, curve)| (format!("{MATTE_PREFIX}{name}"), curve.clone()))
            .collect(),
        ..mask.clone()
    };
    (matte.parameters).insert(MATTE_ENABLED_PARAMETER.to_owned(), ParamValue::Integer(1));
    matte
}

fn on_mask(mut operations: Vec<Operation>) -> Vec<Operation> {
    for operation in &mut operations {
        if let Operation::SetEffectParam { name, .. }
        | Operation::SetEffectKeyframes { name, .. }
        | Operation::ClearEffectKeyframes { name, .. } = operation
            && let Some(own) = name.strip_prefix(MATTE_PREFIX)
        {
            *name = own.to_owned();
        }
    }
    operations
}

/// Add a window. A single shape becomes the first window on the way.
pub(super) fn add_window(clip: ClipId, effect: &Effect, duration: TimeCode) -> Vec<Operation> {
    let (mut operations, effect) = windowed(clip, effect, duration);
    operations.extend(on_mask(matte_add_window_operations(
        clip,
        &as_matte(&effect),
    )));
    operations
}

/// Remove a window. The last one stays: without it the mask would go back to
/// its old single shape.
pub(super) fn remove_window(clip: ClipId, effect: &Effect, window: usize) -> Vec<Operation> {
    if stored_count(effect) < 2 {
        return Vec::new();
    }
    on_mask(matte_remove_window_operations(
        clip,
        &as_matte(effect),
        window,
    ))
}

fn stored_count(effect: &Effect) -> i64 {
    effect
        .static_integer_parameter(MASK_WINDOW_COUNT_PARAMETER)
        .unwrap_or_default()
}

/// What one frame of a drag writes on a mask that has windows: a key at `at`
/// where the value has keys, the value itself elsewhere.
pub(crate) fn drag_operations(
    clip: ClipId,
    effect: &Effect,
    window: usize,
    hit: MatteHit,
    values: &MatteWindowParams,
    at: TimeCode,
) -> Vec<Operation> {
    on_mask(matte_window_drag_operations(
        clip, effect.id, window, hit, values,
    ))
    .into_iter()
    .filter_map(|operation| {
        let Operation::SetEffectParam {
            name,
            value: ParamValue::Integer(value),
            ..
        } = operation
        else {
            return None;
        };
        let parameter = effect_descriptor("mask")?.parameter(&name)?;
        Some(motion_static_operation(
            clip,
            effect.id,
            &name,
            value,
            effect.keyframes.get(&name),
            at,
            parameter.min..=parameter.max,
        ))
    })
    .collect()
}

/// What "Reset effect" writes on a mask with windows: every window it has back
/// to the middle, joined and the right way round. Windows that only keys show
/// count too.
pub(super) fn reset(clip: ClipId, effect: &Effect) -> Option<Vec<Operation>> {
    let count = mask_window_reach(effect);
    if count == 0 {
        return None;
    }
    let descriptor = effect_descriptor("mask")?;
    let mut operations: Vec<_> = (0..count)
        .filter_map(mask_window_parameter_names)
        .flatten()
        .chain(&[MASK_COMBINE_PARAMETER, MASK_INVERT_PARAMETER])
        .filter_map(|name| descriptor.parameter(name))
        .map(|parameter| effect_param_operation(clip, effect.id, parameter.name, parameter.neutral))
        .collect();
    operations.push(Operation::SetEffectEnabled {
        clip,
        effect: effect.id,
        enabled: true,
    });
    Some(operations)
}

/// One card's place in the clip and in time.
#[derive(Clone, Copy)]
pub(super) struct Card<'a> {
    pub(super) clip: &'a Clip,
    pub(super) effect: &'a Effect,
    pub(super) at: TimeCode,
    pub(super) duration: TimeCode,
    pub(super) keyed_only: bool,
}

impl Card<'_> {
    fn id(&self) -> EffectId {
        self.effect.id
    }

    fn keyed(&self, name: &str) -> bool {
        parameter_is_keyframed(self.effect, name)
    }

    fn row(&self, ui: &mut egui::Ui, name: &str, pending: &mut InspectorEdits) {
        let Some(parameter) =
            effect_descriptor(&self.effect.name).and_then(|d| d.parameter(name).copied())
        else {
            return;
        };
        if self.keyed_only && !self.keyed(name) {
            return;
        }
        ui.separator();
        motion_param_row(
            ui,
            self.clip.id,
            self.effect,
            &parameter,
            self.at,
            self.duration,
            false,
            pending,
        );
    }

    /// A switch between two or more named values, with its keys.
    pub(super) fn switch(
        &self,
        ui: &mut egui::Ui,
        name: &str,
        value: i64,
        choices: &[(i64, &'static str)],
        pending: &mut InspectorEdits,
    ) {
        if self.keyed_only && !self.keyed(name) {
            return;
        }
        ui.separator();
        let curve = self.effect.keyframes.get(name);
        let editable = curve.is_none() || frame_in_clip(self.at, self.duration);
        ui.horizontal_wrapped(|ui| {
            ui.label(label(name));
            for (choice, text) in choices {
                let picked =
                    ui.add_enabled(editable, egui::Button::selectable(value == *choice, *text));
                crate::mixer_ui::record_strip_rect(text, picked.rect);
                if picked.clicked() && value != *choice {
                    pending.push(switch_operation(
                        self.clip.id,
                        self.effect,
                        name,
                        *choice,
                        self.at,
                    ));
                }
            }
            if curve.is_some() {
                ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
            }
        });
        let range = choices[0].0..=choices[choices.len() - 1].0;
        motion_curve_list(
            ui,
            self.clip.id,
            self.effect,
            name,
            curve,
            range,
            self.at,
            self.duration,
            value,
            pending,
        );
    }
}

/// Set a switch, or key it where it already has keys. Its keys always hold.
pub(super) fn switch_operation(
    clip: ClipId,
    effect: &Effect,
    name: &str,
    value: i64,
    at: TimeCode,
) -> Operation {
    let curve = effect.keyframes.get(name);
    let mut operation =
        motion_static_operation(clip, effect.id, name, value, curve, at, value..=value);
    if let Operation::UpsertEffectKeyframe { key, .. } = &mut operation {
        key.interpolation = KeyframeInterpolation::Hold;
    }
    operation
}

/// The mask's tools and windows. Returns whether it has windows, which the
/// card then shows in place of the single shape's own values.
pub(super) fn show(ui: &mut egui::Ui, card: Card<'_>, pending: &mut InspectorEdits) -> bool {
    let (clip, effect) = (card.clip.id, card.effect);
    let shown = Shown::read(ui.ctx());
    let windows = mask_windows(&effect.evaluated_at(card.at));
    let count = windows.map_or(0, |windows| windows.window_count);
    let selected = shown.window.min(count.saturating_sub(1));
    // The count itself has keys: they say how many windows there are.
    let counted = card.keyed(MASK_WINDOW_COUNT_PARAMETER);
    let linked = shown.linked.contains(&card.id());
    let tracked = count == 0 && kinewright_core::has_mask_motion(effect);
    let can_add_window = if count == 0 {
        !linked && !tracked
    } else {
        count < MATTE_WINDOW_LIMIT
    };
    ui.horizontal_wrapped(|ui| {
        let tools: &[_] = if tracked {
            &[(ToolKind::Matte, "Matte")]
        } else {
            &[(ToolKind::Handles, "Handles"), (ToolKind::Matte, "Matte")]
        };
        toggles(ui, MatteTarget::new(clip, card.id()), tools, pending);
        ui.separator();
        for window in 0..count {
            let tab = ui.selectable_label(selected == window, format!("W{window}"));
            crate::mixer_ui::record_strip_rect("mask_window", tab.rect);
            if tab.clicked() {
                pending.record_matte_window_selection(window, count);
            }
        }
        let add = ui.add_enabled(
            !counted && can_add_window,
            egui::Button::new("Add window").small(),
        );
        crate::mixer_ui::record_strip_rect("mask_add_window", add.rect);
        if add.clicked() {
            pending.extend(add_window(clip, effect, card.duration));
            let added = count.max(1);
            pending.record_matte_window_selection(added, added + 1);
        }
        if count > 0 {
            let remove = ui.add_enabled(
                !counted && !linked && count > 1,
                egui::Button::new("Remove window").small(),
            );
            crate::mixer_ui::record_strip_rect("mask_remove_window", remove.rect);
            if remove.clicked() {
                pending.extend(remove_window(clip, effect, selected));
            }
        }
    });
    if counted {
        card.row(ui, MASK_WINDOW_COUNT_PARAMETER, pending);
    }
    let Some(windows) = windows else {
        return false;
    };
    if let Some(names) = mask_window_parameter_names(selected) {
        let window = &windows.windows[selected];
        let shapes = [(1, "Rectangle"), (2, "Ellipse")];
        card.switch(ui, names[0], window.shape_token, &shapes, pending);
        for name in &names[1..7] {
            card.row(ui, name, pending);
        }
        let sides = [(0, "Inside"), (1, "Outside")];
        card.switch(ui, names[7], window.invert, &sides, pending);
    }
    if count > 1 || card.keyed(MASK_COMBINE_PARAMETER) {
        let joins = [(0, "Union"), (1, "Intersection")];
        card.switch(
            ui,
            MASK_COMBINE_PARAMETER,
            windows.combine_token,
            &joins,
            pending,
        );
    }
    card.row(ui, MASK_INVERT_PARAMETER, pending);
    true
}

#[cfg(test)]
mod tests;
