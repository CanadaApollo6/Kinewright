//! The card of a `chroma_key`: pick its colour from the picture, see its
//! matte, and the controls of the way it keys.

use kinewright_core::{KEY_METHOD_PARAMETER, KEY_METHOD_SCREEN};

use super::{
    ClipId, Effect, EffectId, InspectorEdits, MatteTarget, Operation, ParamValue, TimeCode,
    mask_card::Card, motion_static_operation,
};
use crate::viewer_tool::{ToolKind, toggles};
use eframe::egui;

const COLOUR: [&str; 3] = ["key_red", "key_green", "key_blue"];

pub(crate) fn is_screen(effect: &Effect, at: TimeCode) -> bool {
    effect.integer_parameter_at(KEY_METHOD_PARAMETER, at) == Some(KEY_METHOD_SCREEN)
}

/// Whether a key shows this parameter, for the way it keys at one frame.
pub(super) fn shows(effect: &Effect, name: &str, at: TimeCode) -> bool {
    name != KEY_METHOD_PARAMETER
        && (COLOUR.contains(&name) || name.starts_with("screen_") == is_screen(effect, at))
}

pub(super) fn label(name: &str) -> &str {
    match name {
        "key_red" => "Red",
        "key_green" => "Green",
        "key_blue" => "Blue",
        "threshold_percent" => "Threshold",
        "softness_percent" => "Softness",
        "spill_percent" | "screen_spill_percent" => "Spill removal",
        "screen_removal_percent" => "Screen removal",
        "screen_softness_percent" => "Edge softness",
        "screen_balance_percent" => "Spill balance",
        KEY_METHOD_PARAMETER => "Key by",
        _ => name,
    }
}

/// What a new key starts with: the way that takes a lit screen out.
pub(super) fn new_parameters() -> std::collections::BTreeMap<String, ParamValue> {
    let method = ParamValue::Integer(KEY_METHOD_SCREEN);
    [(KEY_METHOD_PARAMETER.to_owned(), method)].into()
}

/// "Reset effect" keeps the way a key keys, and leaves the values of the other
/// way alone.
pub(super) fn keeps(effect: &Effect, operation: &Operation, at: TimeCode) -> bool {
    effect.name == "chroma_key"
        && matches!(operation, Operation::SetEffectParam { name, .. } if !shows(effect, name, at))
}

/// Key by a colour of the picture. Values with keys are keyed at `at`.
pub(crate) fn pick_operations(
    clip: ClipId,
    effect: &Effect,
    rgb: [u8; 3],
    at: TimeCode,
) -> Vec<Operation> {
    let set = |(name, code): (&&str, u8)| {
        let curve = effect.keyframes.get(*name);
        motion_static_operation(clip, effect.id, name, i64::from(code), curve, at, 0..=255)
    };
    COLOUR.iter().zip(rgb).map(set).collect()
}

/// The key's tools and the way it keys. Its values follow as ordinary rows.
pub(super) fn show(ui: &mut egui::Ui, card: Card<'_>, pending: &mut InspectorEdits) {
    let id: EffectId = card.effect.id;
    ui.horizontal_wrapped(|ui| {
        toggles(
            ui,
            MatteTarget::new(card.clip.id, id),
            &[(ToolKind::Pick, "Pick colour"), (ToolKind::Matte, "Matte")],
            pending,
        );
    });
    card.switch(
        ui,
        KEY_METHOD_PARAMETER,
        i64::from(is_screen(card.effect, card.at)),
        &[(0, "Colour"), (KEY_METHOD_SCREEN, "Screen")],
        pending,
    );
}

#[cfg(test)]
mod tests;
