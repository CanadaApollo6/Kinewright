//! Masks that hold up to four windows.
//!
//! A `mask` effect keeps its original single shape while `window_count` is 0.
//! From 1 to 4 it is drawn from `window{j}_*` parameters instead, which are the
//! colour windows' own parameters without their `matte_` prefix: same units,
//! bounds, neutrals and geometry.

use crate::mask_motion::motion_parameter;
use crate::mask_path::{MASK_PATH_PARAMETER_COUNT, path_parameter};
use crate::{
    Effect, EffectParameterDescriptor, EffectUniform, MASK_MOTION_NAMES, MASK_PATH_COUNT_PARAMETER,
    MATTE_WINDOW_LIMIT, MATTE_WINDOW_PARAMETER_COUNT, MatteParams, MatteWindowParams,
};

mod conversion;
pub use conversion::mask_window_conversion;

/// How many windows a mask draws. 0 keeps its original single shape.
pub const MASK_WINDOW_COUNT_PARAMETER: &str = "window_count";
/// 0 joins a mask's windows by union, 1 by intersection.
pub const MASK_COMBINE_PARAMETER: &str = "combine_token";
/// Turns the whole mask round, whether it is one shape or several windows.
pub const MASK_INVERT_PARAMETER: &str = "invert";

/// The parameters a mask had before it could hold windows.
const SINGLE_SHAPE_PARAMETER_COUNT: usize = 7;
const WINDOWED_PARAMETER_COUNT: usize =
    SINGLE_SHAPE_PARAMETER_COUNT + 2 + MATTE_WINDOW_LIMIT * MATTE_WINDOW_PARAMETER_COUNT;
const PATHED_PARAMETER_COUNT: usize = WINDOWED_PARAMETER_COUNT + MASK_PATH_PARAMETER_COUNT;
/// Every parameter of the `mask` descriptor.
pub(crate) const MASK_PARAMETER_COUNT: usize = PATHED_PARAMETER_COUNT + MASK_MOTION_NAMES.len();

const fn mask_window(parameter: EffectParameterDescriptor) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name: parameter.name.split_at("matte_".len()).1,
        uniform: EffectUniform::MaskWindow,
        ..parameter
    }
}

const WINDOWS: [[EffectParameterDescriptor; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT] = {
    let mut windows = *crate::effect::all_matte_window_parameters();
    let mut window = 0;
    while window < MATTE_WINDOW_LIMIT {
        let mut control = 0;
        while control < MATTE_WINDOW_PARAMETER_COUNT {
            windows[window][control] = mask_window(windows[window][control]);
            control += 1;
        }
        window += 1;
    }
    windows
};

const WINDOW_NAMES: [[&str; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT] = {
    let mut names = [[""; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT];
    let mut window = 0;
    while window < MATTE_WINDOW_LIMIT {
        let mut control = 0;
        while control < MATTE_WINDOW_PARAMETER_COUNT {
            names[window][control] = WINDOWS[window][control].name;
            control += 1;
        }
        window += 1;
    }
    names
};

const fn control(name: &'static str, max: i64) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min: 0,
        max,
        neutral: 0,
        uniform: EffectUniform::MaskWindow,
    }
}

pub(crate) const fn mask_parameters(
    single: &[EffectParameterDescriptor; SINGLE_SHAPE_PARAMETER_COUNT],
) -> [EffectParameterDescriptor; MASK_PARAMETER_COUNT] {
    let mut parameters = [single[0]; MASK_PARAMETER_COUNT];
    let mut index = 0;
    while index < SINGLE_SHAPE_PARAMETER_COUNT {
        parameters[index] = single[index];
        index += 1;
    }
    parameters[index] = control(MASK_WINDOW_COUNT_PARAMETER, 4);
    parameters[index + 1] = control(MASK_COMBINE_PARAMETER, 1);
    index += 2;
    while index < WINDOWED_PARAMETER_COUNT {
        let at = index - SINGLE_SHAPE_PARAMETER_COUNT - 2;
        parameters[index] =
            WINDOWS[at / MATTE_WINDOW_PARAMETER_COUNT][at % MATTE_WINDOW_PARAMETER_COUNT];
        index += 1;
    }
    while index < PATHED_PARAMETER_COUNT {
        parameters[index] = path_parameter(index - WINDOWED_PARAMETER_COUNT);
        index += 1;
    }
    while index < MASK_PARAMETER_COUNT {
        parameters[index] = motion_parameter(index - PATHED_PARAMETER_COUNT);
        index += 1;
    }
    parameters
}

/// The eight parameters of one mask window, in [`crate::matte_window_parameter_names`] order.
#[must_use]
pub const fn mask_window_parameter_names(
    window: usize,
) -> Option<&'static [&'static str; MATTE_WINDOW_PARAMETER_COUNT]> {
    if window >= MATTE_WINDOW_LIMIT {
        return None;
    }
    Some(&WINDOW_NAMES[window])
}

/// Whether a mask parameter is a switch, so its keys must hold.
pub(crate) fn is_hold_only_mask_parameter(name: &str) -> bool {
    matches!(
        name,
        MASK_WINDOW_COUNT_PARAMETER | MASK_COMBINE_PARAMETER | MASK_PATH_COUNT_PARAMETER
    ) || WINDOW_NAMES
        .iter()
        .any(|[shape, .., invert]| *shape == name || *invert == name)
}

/// The windows a keyframe-evaluated mask draws, or `None` while it draws its
/// original single shape.
#[must_use]
pub fn mask_windows(effect: &Effect) -> Option<MatteParams> {
    if effect.name != "mask" {
        return None;
    }
    let stored = |name| effect.static_integer_parameter(name).unwrap_or_default();
    let count = usize::try_from(stored(MASK_WINDOW_COUNT_PARAMETER)).unwrap_or_default();
    if count == 0 {
        return None;
    }
    let mut params = MatteParams {
        enabled: 1,
        window_count: count.min(MATTE_WINDOW_LIMIT),
        combine_token: stored(MASK_COMBINE_PARAMETER).clamp(0, 1),
        invert: stored(MASK_INVERT_PARAMETER).clamp(0, 1),
        ..MatteParams::NEUTRAL
    };
    for (window, table) in params.windows.iter_mut().zip(&WINDOWS) {
        *window = MatteWindowParams::resolve_from(effect, table);
    }
    Some(params)
}

/// Which stored windows a mask or a colour node has, whatever its keys show.
#[must_use]
pub fn window_count_parameter(effect_name: &str) -> &'static str {
    if effect_name == "mask" {
        MASK_WINDOW_COUNT_PARAMETER
    } else {
        "matte_window_count"
    }
}

/// The most windows a mask stores or shows at any frame. 0 when it is a single
/// shape throughout.
#[must_use]
pub fn mask_window_reach(effect: &Effect) -> usize {
    if effect.name != "mask" {
        return 0;
    }
    let stored = effect.static_integer_parameter(MASK_WINDOW_COUNT_PARAMETER);
    let keyed = (effect
        .keyframes
        .get(MASK_WINDOW_COUNT_PARAMETER)
        .into_iter())
    .flat_map(|curve| curve.keyframes.iter().map(|key| key.value));
    let most = stored.into_iter().chain(keyed).max().unwrap_or_default();
    usize::try_from(most)
        .unwrap_or_default()
        .min(MATTE_WINDOW_LIMIT)
}

/// Whether only a mask's windows read this parameter.
fn belongs_to_windows(name: &str) -> bool {
    name == MASK_COMBINE_PARAMETER || WINDOW_NAMES.iter().flatten().any(|own| *own == name)
}

/// Whether writing `name` on this effect would store a window's value on a
/// mask that never shows a window.
pub(crate) fn is_unused_window_value(effect: &Effect, name: &str) -> bool {
    effect.name == "mask" && belongs_to_windows(name) && mask_window_reach(effect) == 0
}

/// The first window value a mask holds that it never shows.
pub(crate) fn unused_window_value(effect: &Effect) -> Option<&str> {
    (effect.parameters.keys())
        .chain(effect.keyframes.keys())
        .find(|name| is_unused_window_value(effect, name))
        .map(String::as_str)
}

/// Settle a mask whose window count was written: its last window takes every
/// window value with it, and a first one starts without any left behind.
pub(crate) fn settle_window_count(before: &Effect, after: &mut Effect) {
    if after.name == "mask" && (mask_window_reach(before) == 0 || mask_window_reach(after) == 0) {
        remove_window_values(after);
    }
}

/// Take the window values off a mask that never shows a window.
pub fn drop_unused_mask_windows(effect: &mut Effect) {
    if effect.name == "mask" && mask_window_reach(effect) == 0 {
        remove_window_values(effect);
    }
}

fn remove_window_values(effect: &mut Effect) {
    effect
        .parameters
        .retain(|name, _| !belongs_to_windows(name));
    effect.keyframes.retain(|name, _| !belongs_to_windows(name));
}
