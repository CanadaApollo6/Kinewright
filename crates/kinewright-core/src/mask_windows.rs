//! Masks that hold up to four windows.
//!
//! A `mask` effect keeps its original single shape while `window_count` is 0.
//! From 1 to 4 it is drawn from `window{j}_*` parameters instead, which are the
//! colour windows' own parameters without their `matte_` prefix: same units,
//! bounds, neutrals and geometry.

use crate::{
    AutomationCurve, ClipId, Effect, EffectParameterDescriptor, EffectUniform,
    KeyframeInterpolation, MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS,
    MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS, MATTE_WINDOW_LIMIT, MATTE_WINDOW_PARAMETER_COUNT,
    MatteParams, MatteWindowParams, Operation, ParamValue, TimeCode,
};

/// How many windows a mask draws. 0 keeps its original single shape.
pub const MASK_WINDOW_COUNT_PARAMETER: &str = "window_count";
/// 0 joins a mask's windows by union, 1 by intersection.
pub const MASK_COMBINE_PARAMETER: &str = "combine_token";
/// Turns the whole mask round, whether it is one shape or several windows.
pub const MASK_INVERT_PARAMETER: &str = "invert";

/// The parameters a mask had before it could hold windows.
const SINGLE_SHAPE_PARAMETER_COUNT: usize = 7;
/// The parameters that place the single shape, which windows leave unused.
const SINGLE_SHAPE_KEYS: [&str; 6] = [
    "shape_token",
    "center_x_percent",
    "center_y_percent",
    "width_percent",
    "height_percent",
    "feather_percent",
];
/// Every parameter of the `mask` descriptor.
pub(crate) const MASK_PARAMETER_COUNT: usize =
    SINGLE_SHAPE_PARAMETER_COUNT + 2 + MATTE_WINDOW_LIMIT * MATTE_WINDOW_PARAMETER_COUNT;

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

/// The original seven parameters, the two that join windows, then the windows.
pub(crate) const fn with_mask_windows(
    single: &[EffectParameterDescriptor; SINGLE_SHAPE_PARAMETER_COUNT],
) -> [EffectParameterDescriptor; MASK_PARAMETER_COUNT] {
    let mut parameters = [control(MASK_WINDOW_COUNT_PARAMETER, 4); MASK_PARAMETER_COUNT];
    let mut index = 0;
    while index < SINGLE_SHAPE_PARAMETER_COUNT {
        parameters[index] = single[index];
        index += 1;
    }
    parameters[index + 1] = control(MASK_COMBINE_PARAMETER, 1);
    index += 2;
    while index < MASK_PARAMETER_COUNT {
        let at = index - SINGLE_SHAPE_PARAMETER_COUNT - 2;
        parameters[index] =
            WINDOWS[at / MATTE_WINDOW_PARAMETER_COUNT][at % MATTE_WINDOW_PARAMETER_COUNT];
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
    matches!(name, MASK_WINDOW_COUNT_PARAMETER | MASK_COMBINE_PARAMETER)
        || WINDOW_NAMES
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

/// The half extent and feather of the window that draws a single shape whose
/// extent is `percent` wide and feathered inwards by `feather` percent.
fn half_extent(percent: i64, feather: i64) -> i64 {
    rounded(percent * (400 - feather), 8).clamp(
        MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
        MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS,
    )
}

fn feather_band(feather: i64) -> i64 {
    rounded(feather * 10_000, 400 - feather)
}

const fn rounded(value: i64, by: i64) -> i64 {
    (value + by / 2).div_euclid(by)
}

/// The edits that turn a mask's single shape into window 0 of a mask that
/// looks the same. Empty when it already holds windows.
///
/// Keys move across with their timing. The picture is the same at every key
/// and between them, except between keys that move the size and the feather at
/// once, where the edge can differ while they travel.
#[must_use]
pub fn mask_window_conversion(clip: ClipId, effect: &Effect) -> Vec<Operation> {
    if effect.name != "mask"
        || effect.keyframes.contains_key(MASK_WINDOW_COUNT_PARAMETER)
        || effect
            .static_integer_parameter(MASK_WINDOW_COUNT_PARAMETER)
            .unwrap_or_default()
            > 0
    {
        return Vec::new();
    }
    let at = |name: &str, neutral: i64, frame: TimeCode| {
        effect.integer_parameter_at(name, frame).unwrap_or(neutral)
    };
    let feather_at = |frame| at("feather_percent", 0, frame).clamp(0, 100);
    let clear = |name: &str| Operation::ClearEffectKeyframes {
        clip,
        effect: effect.id,
        name: name.to_owned(),
    };
    let mut operations = Vec::new();
    let mut write = |source: &'static str,
                     timing: &'static str,
                     name: &'static str,
                     neutral: i64,
                     convert: &dyn Fn(i64, TimeCode) -> i64| {
        let fixed = effect.static_integer_parameter(source).unwrap_or(neutral);
        operations.push(Operation::SetEffectParam {
            clip,
            effect: effect.id,
            name: name.to_owned(),
            value: ParamValue::Integer(convert(fixed, TimeCode::ZERO)),
        });
        let Some(curve) = (effect.keyframes.get(source)).or_else(|| effect.keyframes.get(timing))
        else {
            if effect.keyframes.contains_key(name) {
                operations.push(clear(name));
            }
            return;
        };
        let mut curve: AutomationCurve = curve.clone();
        for key in &mut curve.keyframes {
            key.value = convert(at(source, neutral, key.at), key.at);
            if source == "shape_token" {
                key.interpolation = KeyframeInterpolation::Hold;
            }
        }
        operations.push(Operation::SetEffectKeyframes {
            clip,
            effect: effect.id,
            name: name.to_owned(),
            curve,
        });
    };
    let [shape, center_x, center_y, width, height, _, feather, _] = WINDOW_NAMES[0];
    write("shape_token", "shape_token", shape, 1, &|value, _| value);
    let centre = |value: i64, _: TimeCode| value.clamp(0, 100) * 100;
    write(
        "center_x_percent",
        "center_x_percent",
        center_x,
        50,
        &centre,
    );
    write(
        "center_y_percent",
        "center_y_percent",
        center_y,
        50,
        &centre,
    );
    let extent = |value: i64, frame: TimeCode| half_extent(value.clamp(1, 200), feather_at(frame));
    write("width_percent", "feather_percent", width, 100, &extent);
    write("height_percent", "feather_percent", height, 100, &extent);
    let band = |value: i64, _: TimeCode| feather_band(value.clamp(0, 100));
    write("feather_percent", "feather_percent", feather, 0, &band);
    operations.extend(
        SINGLE_SHAPE_KEYS
            .into_iter()
            .filter(|name| effect.keyframes.contains_key(*name))
            .map(clear),
    );
    operations.push(Operation::SetEffectParam {
        clip,
        effect: effect.id,
        name: MASK_WINDOW_COUNT_PARAMETER.to_owned(),
        value: ParamValue::Integer(1),
    });
    operations
}
