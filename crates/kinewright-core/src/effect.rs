use crate::{Effect, EffectId, LutAssetId, ParamValue};

/// A compositor control populated by an effect parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectUniform {
    Brightness,
    Contrast,
    Saturation,
    Opacity,
    Scale,
    OffsetX,
    OffsetY,
    /// MO1 R1/R2: per-axis scale (`scale_x_percent`, `scale_y_percent`).
    /// Part B folds these into `LayerParams::{scale_x, scale_y}`.
    ScaleX,
    ScaleY,
    /// MO1 R1/R2: rotation (`rotation_centidegrees`).
    /// Part B folds this into `LayerParams::rotation` (radians).
    Rotation,
    /// MO1 R1/R2: anchor (`anchor_{x,y}_basis_points`).
    /// Part B folds these into `LayerParams::{anchor_x, anchor_y}`.
    AnchorX,
    AnchorY,
    /// MO1 R1/R2: fine scale (`scale_fine_hundredths`).
    /// Part B multiplies this with master and axes.
    ScaleFine,
    /// MO1 R1/R2: fine position (`{x,y}_basis_points`).
    /// Part B adds these to the coarse NDC offset.
    OffsetXBasisPoints,
    OffsetYBasisPoints,
    CropLeft,
    CropRight,
    CropTop,
    CropBottom,
    ReframeAspect,
    ReframeFocusX,
    ReframeFocusY,
    ReframeFocusXBasisPoints,
    ReframeFocusYBasisPoints,
    PrimaryExposure,
    PrimaryTemperature,
    PrimaryTint,
    PrimaryContrast,
    PrimaryPivot,
    Blacks,
    Shadows,
    Highlights,
    Whites,
    PrimarySaturation,
    LutPreset,
    LutIntensity,
    ExternalLutIntensity,
    MaskShape,
    MaskCenterX,
    MaskCenterY,
    MaskWidth,
    MaskHeight,
    MaskFeather,
    MaskInvert,
    KeyRed,
    KeyGreen,
    KeyBlue,
    KeyThreshold,
    KeySoftness,
    KeySpill,
    AudioGain,
    EqLowGain,
    EqMidGain,
    EqHighGain,
    CompressorThreshold,
    CompressorRatio,
    CompressorAttack,
    CompressorRelease,
    CompressorMakeup,
    LimiterCeiling,
    DuckThreshold,
    DuckReduction,
    DuckAttack,
    DuckRelease,
    /// The shared bypass control of every audio node (AU2 §2.1).
    ///
    /// One variant serves all eleven `bypass` rows — AU2's eight plus AU5's
    /// three repair nodes — exactly as
    /// [`EffectUniform::ColorNode`] serves every colour node's: nothing
    /// requires a uniform to be unique per descriptor, and every audio
    /// uniform is ignored by the compositor.
    AudioBypass,
    CompressorKnee,
    CompressorDetector,
    CompressorRmsWindow,
    CompressorLookahead,
    ParametricEqHighPassHertz,
    ParametricEqLowShelfHertz,
    ParametricEqLowShelfGain,
    ParametricEqBand1Hertz,
    ParametricEqBand1Gain,
    ParametricEqBand1Q,
    ParametricEqBand2Hertz,
    ParametricEqBand2Gain,
    ParametricEqBand2Q,
    ParametricEqBand3Hertz,
    ParametricEqBand3Gain,
    ParametricEqBand3Q,
    ParametricEqBand4Hertz,
    ParametricEqBand4Gain,
    ParametricEqBand4Q,
    ParametricEqHighShelfHertz,
    ParametricEqHighShelfGain,
    ParametricEqOutputGain,
    GateThreshold,
    GateRatio,
    GateRange,
    GateAttack,
    GateHold,
    GateRelease,
    TruePeakCeiling,
    TruePeakLookahead,
    TruePeakRelease,
    TruePeakDetector,
    /// AU5 §2.1: `audio_denoise`'s maximum attenuation, in tenth dB.
    DenoiseReduction,
    /// AU5 §2.1: `audio_denoise`'s over/under-subtraction of the learned floor.
    DenoiseFloorOffset,
    /// AU5 §2.1: `audio_denoise`'s per-bin gain smoothing time constant.
    DenoiseSmoothing,
    /// AU5 §2.1: `audio_denoise`'s whole algorithmic delay. Static (§2.2).
    DenoiseLookahead,
    /// AU5 §2.1: all 31 of `audio_denoise`'s learned noise-floor bands.
    ///
    /// One variant serves the whole block, exactly as [`EffectUniform::AudioBypass`]
    /// serves eleven `bypass` rows: nothing requires a uniform to be unique per
    /// descriptor, and a 31-row block therefore costs one variant, not 31
    /// (AU5 §2.1 rule 2).
    DenoiseProfileBand,
    /// AU5 §2.1: `audio_hum_removal`'s mains frequency.
    HumFundamental,
    /// AU5 §2.1: how many `h x fundamental_hertz` sections the cascade runs.
    HumHarmonicCount,
    /// AU5 §2.1: each hum section's peaking gain, as a negative figure.
    HumDepth,
    /// AU5 §2.1: each hum section's Q, in hundredths.
    HumNotchQ,
    /// AU5 §2.1: the longest flagged span `audio_declick` repairs.
    DeclickMaxClick,
    /// AU5 §2.1: how far over the trailing reference a sample must sit.
    DeclickThreshold,
    /// AU5 §2.1: `audio_declick`'s whole algorithmic delay. Static (§2.2).
    DeclickLookahead,
    /// Consumed by the ordered colour-node storage buffer, never by the
    /// `LayerParams` uniform block.
    ///
    /// Every CC3 (`color_wheels`, `color_curves`) parameter carries this
    /// uniform. A renderer must route these parameters through the ordered
    /// node stack described in `docs/CC3-CURVES-AND-WHEELS.md` §3.2 and must
    /// never flatten them into the per-layer uniform block.
    ColorNode,
    /// Window, path and motion parameters of a `mask`. Read them by name with
    /// [`crate::mask_windows`], [`crate::mask_path`] and [`crate::mask_motion`].
    MaskWindow,
    CornerPin,
    /// Which way a `chroma_key` keys.
    KeyMethod,
    /// How much of the screen's light a pixel holds before it is all screen.
    KeyScreenRemoval,
    /// How wide the edge of a screen key's matte is.
    KeyScreenSoftness,
    /// How much of the screen's light on the subject is taken out.
    KeyScreenSpill,
    /// Which colour is left where that light was, between the subject's other
    /// two channels.
    KeyScreenBalance,
    /// Every control of a blur, a glow or a drop shadow. The compositor reads
    /// them through [`crate::PictureEffect`] and draws passes of their own.
    PictureEffect,
    /// Read by the shape drawing, never by the `LayerParams` uniform block.
    Shape,
    /// Read by the particle emitter before layer compositing.
    Particles,
    Model,
}

/// The accepted integer domain and neutral value for one effect parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectParameterDescriptor {
    pub name: &'static str,
    pub min: i64,
    pub max: i64,
    pub neutral: i64,
    pub uniform: EffectUniform,
}

/// The complete public contract for one built-in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectDescriptor {
    pub name: &'static str,
    pub parameters: &'static [EffectParameterDescriptor],
}

impl EffectDescriptor {
    #[must_use]
    pub fn parameter(self, name: &str) -> Option<&'static EffectParameterDescriptor> {
        self.parameters
            .iter()
            .find(|parameter| parameter.name == name)
    }
}

/// Inclusive minimum of a `color_wheels` lift control, in basis points of the
/// `grade709` range (CC3 §4.1).
pub const COLOR_WHEEL_LIFT_MIN_BASIS_POINTS: i64 = -2_000;
/// Inclusive maximum of a `color_wheels` lift control (CC3 §4.1).
pub const COLOR_WHEEL_LIFT_MAX_BASIS_POINTS: i64 = 2_000;
/// Inclusive minimum of a `color_wheels` gamma control, in thousandths of an
/// exponent (CC3 §4.1).
pub const COLOR_WHEEL_GAMMA_MIN_THOUSANDTHS: i64 = 100;
/// Inclusive maximum of a `color_wheels` gamma control (CC3 §4.1).
pub const COLOR_WHEEL_GAMMA_MAX_THOUSANDTHS: i64 = 4_000;
/// Inclusive minimum of a `color_wheels` gain control, in thousandths of a
/// slope (CC3 §4.1). Zero slope is a legal boundary state, not an error.
pub const COLOR_WHEEL_GAIN_MIN_THOUSANDTHS: i64 = 0;
/// Inclusive maximum of a `color_wheels` gain control (CC3 §4.1).
pub const COLOR_WHEEL_GAIN_MAX_THOUSANDTHS: i64 = 4_000;
/// Neutral gamma and gain value: `1000` is an exponent/slope of exactly 1.
pub const COLOR_WHEEL_UNITY_THOUSANDTHS: i64 = 1_000;

/// Fewest points a CC3 curve may declare (CC3 §2.3).
pub const COLOR_CURVE_MIN_POINTS: usize = 2;
/// Most points a CC3 curve may declare (CC3 §2.3).
pub const COLOR_CURVE_MAX_POINTS: usize = 16;
/// Inclusive minimum of a curve coordinate, in basis points of the `grade709`
/// range (CC3 §2.3). Points below black keep over-range material shapeable.
pub const COLOR_CURVE_COORDINATE_MIN: i64 = -2_000;
/// Inclusive maximum of a curve coordinate (CC3 §2.3).
pub const COLOR_CURVE_COORDINATE_MAX: i64 = 12_000;
/// Display white in curve coordinates: `10000` basis points of `grade709`.
pub const COLOR_CURVE_WHITE_BASIS_POINTS: i32 = 10_000;
const COLOR_CURVE_MIN_POINTS_I64: i64 = 2;
const COLOR_CURVE_MAX_POINTS_I64: i64 = 16;

/// Parameters owned by one curve: `point_count` plus 16 `(x, y)` pairs.
pub const COLOR_CURVE_PARAMETER_COUNT: usize = 1 + 2 * COLOR_CURVE_MAX_POINTS;
/// Parameters in the `color_curves` descriptor: four curves plus `bypass`.
pub const COLOR_CURVES_PARAMETER_COUNT: usize = 4 * COLOR_CURVE_PARAMETER_COUNT + 1;
/// The most managed colour nodes one layer may carry (CC3 §3.1). Exceeding it
/// is a typed error, never a silent truncation.
pub const COLOR_NODE_LIMIT_PER_LAYER: usize = 16;

/// The most LUT nodes one layer may carry, counting `technical_lut` and
/// `creative_look` together (CC4 §3.1).
///
/// Tighter than [`COLOR_NODE_LIMIT_PER_LAYER`] because each LUT node needs a
/// texture atlas slot. Exceeding it is a typed error, never a silent drop.
pub const LUT_NODE_LIMIT_PER_LAYER: usize = 4;

/// The asset-reference control shared by both CC4 LUT node kinds (CC4 §3.3).
///
/// An ordinary `ParamValue::Integer` whose value is a `LutAssetId`. `0` means
/// *unbound*, which makes the node inactive; a valid document never stores it.
pub const LUT_ASSET_ID_PARAMETER: &str = "lut_asset_id";

/// The strength control shared by both CC4 LUT node kinds (CC4 §5).
pub const LUT_MIX_PARAMETER: &str = "mix_basis_points";

/// The input-encoding control shared by both CC4 LUT node kinds (CC4 §3.4).
pub const LUT_INPUT_ENCODING_PARAMETER: &str = "input_encoding_token";

/// Full look strength in basis points, and the pinned `technical_lut` value.
pub const LUT_MIX_BASIS_POINTS_MAX: i64 = 10_000;

/// The highest `input_encoding_token`: `0` display709, `1` linear, `2`
/// grade709 (CC4 §3.4).
pub const LUT_INPUT_ENCODING_TOKEN_MAX: i64 = 2;

/// [`crate::LUT_ASSET_ID_MAX`] as the descriptor's inclusive integer maximum.
///
/// The two constants are asserted equal by the CC4 descriptor fixture, so the
/// `u64` model bound and the `i64` descriptor bound cannot drift apart.
const LUT_ASSET_ID_DESCRIPTOR_MAX: i64 = 9_007_199_254_740_991;

/// Position of `lut_asset_id` in both LUT parameter tables.
const LUT_ASSET_ID_INDEX: usize = 0;
/// Position of `mix_basis_points` in both LUT parameter tables.
const LUT_MIX_INDEX: usize = 1;
/// Position of `input_encoding_token` in both LUT parameter tables.
const LUT_INPUT_ENCODING_INDEX: usize = 2;
/// Position of `bypass` in both LUT parameter tables.
const LUT_BYPASS_INDEX: usize = 3;

const LUT_ASSET_ID_DESCRIPTOR: EffectParameterDescriptor = EffectParameterDescriptor {
    name: LUT_ASSET_ID_PARAMETER,
    min: 0,
    max: LUT_ASSET_ID_DESCRIPTOR_MAX,
    neutral: 0,
    uniform: EffectUniform::ColorNode,
};

const LUT_INPUT_ENCODING_DESCRIPTOR: EffectParameterDescriptor = EffectParameterDescriptor {
    name: LUT_INPUT_ENCODING_PARAMETER,
    min: 0,
    max: LUT_INPUT_ENCODING_TOKEN_MAX,
    neutral: 0,
    uniform: EffectUniform::ColorNode,
};

/// The four `technical_lut` controls, in CC4 §5.1 table order.
///
/// `mix_basis_points` is pinned by its bounds rather than by a special case: a
/// partially applied technical normalization is not a meaningful state.
const TECHNICAL_LUT_PARAMETERS: [EffectParameterDescriptor; 4] = [
    LUT_ASSET_ID_DESCRIPTOR,
    EffectParameterDescriptor {
        name: LUT_MIX_PARAMETER,
        min: LUT_MIX_BASIS_POINTS_MAX,
        max: LUT_MIX_BASIS_POINTS_MAX,
        neutral: LUT_MIX_BASIS_POINTS_MAX,
        uniform: EffectUniform::ColorNode,
    },
    LUT_INPUT_ENCODING_DESCRIPTOR,
    COLOR_NODE_BYPASS_DESCRIPTOR,
];

/// The four `creative_look` controls, in CC4 §5.2 table order.
///
/// The neutral of `mix_basis_points` is full strength, not zero: a look node
/// created with only `lut_asset_id` set must show the look.
const CREATIVE_LOOK_PARAMETERS: [EffectParameterDescriptor; 4] = [
    LUT_ASSET_ID_DESCRIPTOR,
    EffectParameterDescriptor {
        name: LUT_MIX_PARAMETER,
        min: 0,
        max: LUT_MIX_BASIS_POINTS_MAX,
        neutral: LUT_MIX_BASIS_POINTS_MAX,
        uniform: EffectUniform::ColorNode,
    },
    LUT_INPUT_ENCODING_DESCRIPTOR,
    COLOR_NODE_BYPASS_DESCRIPTOR,
];

/// The canonical per-node bypass control shared by both CC3 nodes (CC3 §5).
///
/// It is an integer token, not a `ParamValue::Boolean`, exactly like
/// `mask.invert`: descriptor validation accepts only `ParamValue::Integer`.
pub const COLOR_NODE_BYPASS_PARAMETER: &str = "bypass";

const COLOR_NODE_BYPASS_DESCRIPTOR: EffectParameterDescriptor = EffectParameterDescriptor {
    name: COLOR_NODE_BYPASS_PARAMETER,
    min: 0,
    max: 1,
    neutral: 0,
    uniform: EffectUniform::ColorNode,
};

/// The twelve `color_wheels` controls plus `bypass`, in CC3 §4.1 table order.
const COLOR_WHEELS_PARAMETERS: [EffectParameterDescriptor; 13] = [
    color_wheel_control("lift_master_basis_points", ColorWheelControl::Lift),
    color_wheel_control("lift_red_basis_points", ColorWheelControl::Lift),
    color_wheel_control("lift_green_basis_points", ColorWheelControl::Lift),
    color_wheel_control("lift_blue_basis_points", ColorWheelControl::Lift),
    color_wheel_control("gamma_master_thousandths", ColorWheelControl::Gamma),
    color_wheel_control("gamma_red_thousandths", ColorWheelControl::Gamma),
    color_wheel_control("gamma_green_thousandths", ColorWheelControl::Gamma),
    color_wheel_control("gamma_blue_thousandths", ColorWheelControl::Gamma),
    color_wheel_control("gain_master_thousandths", ColorWheelControl::Gain),
    color_wheel_control("gain_red_thousandths", ColorWheelControl::Gain),
    color_wheel_control("gain_green_thousandths", ColorWheelControl::Gain),
    color_wheel_control("gain_blue_thousandths", ColorWheelControl::Gain),
    COLOR_NODE_BYPASS_DESCRIPTOR,
];

/// Which of the three ASC CDL control families a wheel parameter belongs to.
///
/// Lift is additive in basis points; gamma and gain are multiplicative in
/// thousandths (CC3 §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorWheelControl {
    /// `lift_*_basis_points`: an offset added before the power step.
    Lift,
    /// `gamma_*_thousandths`: the power exponent.
    Gamma,
    /// `gain_*_thousandths`: the slope.
    Gain,
}

impl ColorWheelControl {
    /// Every control family, in CC3 §4.1 table order.
    pub const ALL: [Self; 3] = [Self::Lift, Self::Gamma, Self::Gain];

    /// Inclusive `(min, max, neutral)` triple for this control family.
    #[must_use]
    pub const fn bounds(self) -> (i64, i64, i64) {
        match self {
            Self::Lift => (
                COLOR_WHEEL_LIFT_MIN_BASIS_POINTS,
                COLOR_WHEEL_LIFT_MAX_BASIS_POINTS,
                0,
            ),
            Self::Gamma => (
                COLOR_WHEEL_GAMMA_MIN_THOUSANDTHS,
                COLOR_WHEEL_GAMMA_MAX_THOUSANDTHS,
                COLOR_WHEEL_UNITY_THOUSANDTHS,
            ),
            Self::Gain => (
                COLOR_WHEEL_GAIN_MIN_THOUSANDTHS,
                COLOR_WHEEL_GAIN_MAX_THOUSANDTHS,
                COLOR_WHEEL_UNITY_THOUSANDTHS,
            ),
        }
    }

    /// The `color_wheels` parameter name for one control and channel.
    #[must_use]
    pub const fn parameter_name(self, channel: ColorWheelChannel) -> &'static str {
        match (self, channel) {
            (Self::Lift, ColorWheelChannel::Master) => "lift_master_basis_points",
            (Self::Lift, ColorWheelChannel::Red) => "lift_red_basis_points",
            (Self::Lift, ColorWheelChannel::Green) => "lift_green_basis_points",
            (Self::Lift, ColorWheelChannel::Blue) => "lift_blue_basis_points",
            (Self::Gamma, ColorWheelChannel::Master) => "gamma_master_thousandths",
            (Self::Gamma, ColorWheelChannel::Red) => "gamma_red_thousandths",
            (Self::Gamma, ColorWheelChannel::Green) => "gamma_green_thousandths",
            (Self::Gamma, ColorWheelChannel::Blue) => "gamma_blue_thousandths",
            (Self::Gain, ColorWheelChannel::Master) => "gain_master_thousandths",
            (Self::Gain, ColorWheelChannel::Red) => "gain_red_thousandths",
            (Self::Gain, ColorWheelChannel::Green) => "gain_green_thousandths",
            (Self::Gain, ColorWheelChannel::Blue) => "gain_blue_thousandths",
        }
    }
}

/// The master ring or one colour channel of a `color_wheels` control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorWheelChannel {
    Master,
    Red,
    Green,
    Blue,
}

impl ColorWheelChannel {
    /// Every channel, master first, in CC3 §4.1 table order.
    pub const ALL: [Self; 4] = [Self::Master, Self::Red, Self::Green, Self::Blue];
}

const fn color_wheel_control(
    name: &'static str,
    control: ColorWheelControl,
) -> EffectParameterDescriptor {
    let (min, max, neutral) = control.bounds();
    EffectParameterDescriptor {
        name,
        min,
        max,
        neutral,
        uniform: EffectUniform::ColorNode,
    }
}

/// Expand one curve's 33 integer parameters from the CC3 §4.2 patterns.
///
/// The names are built with `concat!` so the 133-entry `color_curves` table is
/// generated rather than transcribed, while every entry stays a plain
/// `&'static str` in a `const` table that agents and the compositor can read
/// without allocating.
macro_rules! color_curve_parameter_table {
    ($curve:literal) => {
        color_curve_parameter_table!(
            @points $curve,
            (0, 0),
            (1, 10_000),
            (2, 10_000),
            (3, 10_000),
            (4, 10_000),
            (5, 10_000),
            (6, 10_000),
            (7, 10_000),
            (8, 10_000),
            (9, 10_000),
            (10, 10_000),
            (11, 10_000),
            (12, 10_000),
            (13, 10_000),
            (14, 10_000),
            (15, 10_000),
        )
    };
    (@points $curve:literal, $(($index:literal, $neutral:literal)),+ $(,)?) => {
        [
            EffectParameterDescriptor {
                name: concat!($curve, "_point_count"),
                min: COLOR_CURVE_MIN_POINTS_I64,
                max: COLOR_CURVE_MAX_POINTS_I64,
                neutral: COLOR_CURVE_MIN_POINTS_I64,
                uniform: EffectUniform::ColorNode,
            },
            $(
                EffectParameterDescriptor {
                    name: concat!($curve, "_x", $index),
                    min: COLOR_CURVE_COORDINATE_MIN,
                    max: COLOR_CURVE_COORDINATE_MAX,
                    neutral: $neutral,
                    uniform: EffectUniform::ColorNode,
                },
                EffectParameterDescriptor {
                    name: concat!($curve, "_y", $index),
                    min: COLOR_CURVE_COORDINATE_MIN,
                    max: COLOR_CURVE_COORDINATE_MAX,
                    neutral: $neutral,
                    uniform: EffectUniform::ColorNode,
                },
            )+
        ]
    };
}

const MASTER_CURVE_PARAMETERS: [EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT] =
    color_curve_parameter_table!("master");
const RED_CURVE_PARAMETERS: [EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT] =
    color_curve_parameter_table!("red");
const GREEN_CURVE_PARAMETERS: [EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT] =
    color_curve_parameter_table!("green");
const BLUE_CURVE_PARAMETERS: [EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT] =
    color_curve_parameter_table!("blue");

const fn curve_parameter_names(
    parameters: &[EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT],
) -> [&'static str; COLOR_CURVE_PARAMETER_COUNT] {
    let mut names = [""; COLOR_CURVE_PARAMETER_COUNT];
    let mut index = 0;
    while index < COLOR_CURVE_PARAMETER_COUNT {
        names[index] = parameters[index].name;
        index += 1;
    }
    names
}

const MASTER_CURVE_PARAMETER_NAMES: [&str; COLOR_CURVE_PARAMETER_COUNT] =
    curve_parameter_names(&MASTER_CURVE_PARAMETERS);
const RED_CURVE_PARAMETER_NAMES: [&str; COLOR_CURVE_PARAMETER_COUNT] =
    curve_parameter_names(&RED_CURVE_PARAMETERS);
const GREEN_CURVE_PARAMETER_NAMES: [&str; COLOR_CURVE_PARAMETER_COUNT] =
    curve_parameter_names(&GREEN_CURVE_PARAMETERS);
const BLUE_CURVE_PARAMETER_NAMES: [&str; COLOR_CURVE_PARAMETER_COUNT] =
    curve_parameter_names(&BLUE_CURVE_PARAMETERS);

/// The 133 `color_curves` parameters: master, red, green, blue, then `bypass`.
const COLOR_CURVES_PARAMETERS: [EffectParameterDescriptor; COLOR_CURVES_PARAMETER_COUNT] = {
    let mut parameters = [COLOR_NODE_BYPASS_DESCRIPTOR; COLOR_CURVES_PARAMETER_COUNT];
    let mut index = 0;
    while index < COLOR_CURVE_PARAMETER_COUNT {
        parameters[index] = MASTER_CURVE_PARAMETERS[index];
        parameters[COLOR_CURVE_PARAMETER_COUNT + index] = RED_CURVE_PARAMETERS[index];
        parameters[2 * COLOR_CURVE_PARAMETER_COUNT + index] = GREEN_CURVE_PARAMETERS[index];
        parameters[3 * COLOR_CURVE_PARAMETER_COUNT + index] = BLUE_CURVE_PARAMETERS[index];
        index += 1;
    }
    parameters
};

/// One of the four curves inside a `color_curves` node (CC3 §2.3).
///
/// Per-channel curves run first; the `master` curve is then applied identically
/// to all three channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorCurveChannel {
    Master,
    Red,
    Green,
    Blue,
}

impl ColorCurveChannel {
    /// Every curve, in CC3 §4.2 table order.
    pub const ALL: [Self; 4] = [Self::Master, Self::Red, Self::Green, Self::Blue];

    /// The curve's serialized name prefix (`master`, `red`, `green`, `blue`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Red => "red",
            Self::Green => "green",
            Self::Blue => "blue",
        }
    }

    /// Parse a serialized curve prefix.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "master" => Some(Self::Master),
            "red" => Some(Self::Red),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            _ => None,
        }
    }

    /// The curve's `{curve}_point_count` parameter name.
    #[must_use]
    pub const fn point_count_parameter(self) -> &'static str {
        self.parameter_names()[0]
    }

    /// The curve's `{curve}_x{index}` parameter name, or `None` past point 15.
    #[must_use]
    pub const fn x_parameter(self, index: usize) -> Option<&'static str> {
        if index >= COLOR_CURVE_MAX_POINTS {
            return None;
        }
        Some(self.parameter_names()[1 + index * 2])
    }

    /// The curve's `{curve}_y{index}` parameter name, or `None` past point 15.
    #[must_use]
    pub const fn y_parameter(self, index: usize) -> Option<&'static str> {
        if index >= COLOR_CURVE_MAX_POINTS {
            return None;
        }
        Some(self.parameter_names()[2 + index * 2])
    }

    /// Every parameter this curve owns: `point_count`, then `x{j}`/`y{j}`.
    #[must_use]
    pub const fn parameter_names(self) -> &'static [&'static str; COLOR_CURVE_PARAMETER_COUNT] {
        match self {
            Self::Master => &MASTER_CURVE_PARAMETER_NAMES,
            Self::Red => &RED_CURVE_PARAMETER_NAMES,
            Self::Green => &GREEN_CURVE_PARAMETER_NAMES,
            Self::Blue => &BLUE_CURVE_PARAMETER_NAMES,
        }
    }

    /// Every descriptor this curve owns, in parameter-name order.
    #[must_use]
    pub const fn parameters(
        self,
    ) -> &'static [EffectParameterDescriptor; COLOR_CURVE_PARAMETER_COUNT] {
        match self {
            Self::Master => &MASTER_CURVE_PARAMETERS,
            Self::Red => &RED_CURVE_PARAMETERS,
            Self::Green => &GREEN_CURVE_PARAMETERS,
            Self::Blue => &BLUE_CURVE_PARAMETERS,
        }
    }

    /// The curve owning one `color_curves` parameter, if any.
    ///
    /// `bypass` belongs to the node rather than to a curve and returns `None`.
    #[must_use]
    pub fn owning(parameter: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|curve| curve.parameter_names().contains(&parameter))
    }
}

/// The 33 parameter names owned by one curve (CC3 §4.2).
///
/// A curve reset writes exactly these names to their neutrals.
#[must_use]
pub const fn color_curve_parameter_names(
    curve: ColorCurveChannel,
) -> &'static [&'static str; COLOR_CURVE_PARAMETER_COUNT] {
    curve.parameter_names()
}

/// The ten CC1 `primary_correction` controls, before the CC5 matte
/// parameters are appended (CC1 §4).
const PRIMARY_CORRECTION_PARAMETERS: [EffectParameterDescriptor; 10] = [
    EffectParameterDescriptor {
        name: "exposure_milli_stops",
        min: -5_000,
        max: 5_000,
        neutral: 0,
        uniform: EffectUniform::PrimaryExposure,
    },
    EffectParameterDescriptor {
        name: "temperature_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::PrimaryTemperature,
    },
    EffectParameterDescriptor {
        name: "tint_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::PrimaryTint,
    },
    EffectParameterDescriptor {
        name: "contrast_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::PrimaryContrast,
    },
    EffectParameterDescriptor {
        name: "contrast_pivot_basis_points",
        min: 0,
        max: 10_000,
        neutral: 5_000,
        uniform: EffectUniform::PrimaryPivot,
    },
    EffectParameterDescriptor {
        name: "blacks_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::Blacks,
    },
    EffectParameterDescriptor {
        name: "shadows_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::Shadows,
    },
    EffectParameterDescriptor {
        name: "highlights_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::Highlights,
    },
    EffectParameterDescriptor {
        name: "whites_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::Whites,
    },
    EffectParameterDescriptor {
        name: "saturation_percent",
        min: -100,
        max: 100,
        neutral: 0,
        uniform: EffectUniform::PrimarySaturation,
    },
];

/// The most geometric windows one matte may carry (CC5 §2.2).
pub const MATTE_WINDOW_LIMIT: usize = 4;
/// [`MATTE_WINDOW_LIMIT`] as the `matte_window_count` descriptor maximum.
const MATTE_WINDOW_LIMIT_I64: i64 = 4;
const _: () = assert!(MATTE_WINDOW_LIMIT == 4 && MATTE_WINDOW_LIMIT_I64 == 4);

/// Matte controls that belong to the node rather than to one window
/// (CC5 §2.2, first table).
pub const MATTE_CONTROL_PARAMETER_COUNT: usize = 16;

/// Controls one geometric window owns (CC5 §2.2, second table).
pub const MATTE_WINDOW_PARAMETER_COUNT: usize = 8;

/// Every parameter a matte-carrying node gains: 16 node controls plus
/// `4 × 8` window controls (CC5 §2.2).
pub const MATTE_PARAMETER_COUNT: usize =
    MATTE_CONTROL_PARAMETER_COUNT + MATTE_WINDOW_LIMIT * MATTE_WINDOW_PARAMETER_COUNT;

/// The `matte_hue_width_centidegrees` value that disables the hue leg
/// entirely, achromatic pixels included (CC5 §2.4).
///
/// It is simultaneously that control's maximum and its neutral: 180° is a
/// half-width covering the whole wheel, so the boundary of the range is the
/// switch rather than a special-cased flag.
pub const MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES: i64 = 18_000;

/// Full coverage in `matte_mix_basis_points`, and that control's neutral.
pub const MATTE_MIX_BASIS_POINTS_MAX: i64 = 10_000;

/// Inclusive minimum of a window centre, in basis points of the frame extent
/// (CC5 §2.2). Off-frame centres are legal so a tracked window may leave and
/// re-enter the picture.
pub const MATTE_WINDOW_CENTER_MIN_BASIS_POINTS: i64 = -10_000;
/// Inclusive maximum of a window centre (CC5 §2.2).
pub const MATTE_WINDOW_CENTER_MAX_BASIS_POINTS: i64 = 20_000;
/// Inclusive minimum of a window half-extent (CC5 §2.2). A zero half-extent is
/// not authorable, which is why keyframes can never resolve a degenerate
/// window.
pub const MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS: i64 = 1;
/// Inclusive maximum of a window half-extent (CC5 §2.2).
pub const MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS: i64 = 10_000;
/// Inclusive rotation limit in hundredths of a degree (CC5 §2.2). A window is
/// symmetric under 180°, so `±18000` covers every orientation.
pub const MATTE_WINDOW_ROTATION_LIMIT_CENTIDEGREES: i64 = 18_000;

/// The saturation band token reported by [`MatteParams::degenerate_bands`].
pub const MATTE_SATURATION_BAND: &str = "saturation";
/// The luma band token reported by [`MatteParams::degenerate_bands`].
pub const MATTE_LUMA_BAND: &str = "luma";

const fn matte_control(
    name: &'static str,
    min: i64,
    max: i64,
    neutral: i64,
) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min,
        max,
        neutral,
        uniform: EffectUniform::ColorNode,
    }
}

/// Expand the CC5 §2.2 parameter patterns.
///
/// `@controls` emits the sixteen node-owned controls in table order;
/// `@window {j}` emits window `j`'s eight controls with their names built by
/// `concat!`, so the 32 window parameters are generated rather than
/// transcribed while every entry stays a plain `&'static str` in a `const`
/// table that agents and the compositor can read without allocating. This is
/// how CC3 generates its 133 curve parameters.
macro_rules! matte_parameter_table {
    (@controls) => {
        [
            matte_control("matte_enabled", 0, 1, 0),
            matte_control("matte_window_count", 0, MATTE_WINDOW_LIMIT_I64, 0),
            matte_control("matte_combine_token", 0, 1, 0),
            matte_control("matte_invert", 0, 1, 0),
            matte_control(
                "matte_mix_basis_points",
                0,
                MATTE_MIX_BASIS_POINTS_MAX,
                MATTE_MIX_BASIS_POINTS_MAX,
            ),
            matte_control("matte_qualifier_enabled", 0, 1, 0),
            matte_control("matte_hue_center_centidegrees", 0, 35_999, 0),
            matte_control(
                "matte_hue_width_centidegrees",
                0,
                MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES,
                MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES,
            ),
            matte_control("matte_hue_softness_centidegrees", 0, 18_000, 0),
            matte_control("matte_saturation_low_basis_points", 0, 10_000, 0),
            matte_control("matte_saturation_high_basis_points", 0, 10_000, 10_000),
            matte_control("matte_saturation_softness_basis_points", 0, 10_000, 0),
            matte_control("matte_luma_low_basis_points", 0, 10_000, 0),
            matte_control("matte_luma_high_basis_points", 0, 10_000, 10_000),
            matte_control("matte_luma_softness_basis_points", 0, 10_000, 0),
            matte_control("matte_domain_token", 0, 1, 0),
        ]
    };
    (@window $index:literal) => {
        [
            matte_control(concat!("matte_window", $index, "_shape_token"), 1, 2, 1),
            matte_control(
                concat!("matte_window", $index, "_center_x_basis_points"),
                MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
                5_000,
            ),
            matte_control(
                concat!("matte_window", $index, "_center_y_basis_points"),
                MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
                5_000,
            ),
            matte_control(
                concat!("matte_window", $index, "_half_width_basis_points"),
                MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
                MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS,
                2_500,
            ),
            matte_control(
                concat!("matte_window", $index, "_half_height_basis_points"),
                MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
                MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS,
                2_500,
            ),
            matte_control(
                concat!("matte_window", $index, "_rotation_centidegrees"),
                -MATTE_WINDOW_ROTATION_LIMIT_CENTIDEGREES,
                MATTE_WINDOW_ROTATION_LIMIT_CENTIDEGREES,
                0,
            ),
            matte_control(
                concat!("matte_window", $index, "_feather_basis_points"),
                0,
                10_000,
                0,
            ),
            matte_control(concat!("matte_window", $index, "_invert"), 0, 1, 0),
        ]
    };
}

const MATTE_CONTROL_PARAMETERS: [EffectParameterDescriptor; MATTE_CONTROL_PARAMETER_COUNT] =
    matte_parameter_table!(@controls);

const MATTE_WINDOW_PARAMETERS: [[EffectParameterDescriptor; MATTE_WINDOW_PARAMETER_COUNT];
    MATTE_WINDOW_LIMIT] = [
    matte_parameter_table!(@window 0),
    matte_parameter_table!(@window 1),
    matte_parameter_table!(@window 2),
    matte_parameter_table!(@window 3),
];

/// The 48 matte descriptors: the sixteen node controls, then window `0..=3`.
const MATTE_PARAMETERS: [EffectParameterDescriptor; MATTE_PARAMETER_COUNT] = {
    let mut parameters = [MATTE_CONTROL_PARAMETERS[0]; MATTE_PARAMETER_COUNT];
    let mut index = 0;
    while index < MATTE_CONTROL_PARAMETER_COUNT {
        parameters[index] = MATTE_CONTROL_PARAMETERS[index];
        index += 1;
    }
    let mut window = 0;
    while window < MATTE_WINDOW_LIMIT {
        let mut control = 0;
        while control < MATTE_WINDOW_PARAMETER_COUNT {
            parameters
                [MATTE_CONTROL_PARAMETER_COUNT + window * MATTE_WINDOW_PARAMETER_COUNT + control] =
                MATTE_WINDOW_PARAMETERS[window][control];
            control += 1;
        }
        window += 1;
    }
    parameters
};

const MATTE_PARAMETER_NAMES: [&str; MATTE_PARAMETER_COUNT] = {
    let mut names = [""; MATTE_PARAMETER_COUNT];
    let mut index = 0;
    while index < MATTE_PARAMETER_COUNT {
        names[index] = MATTE_PARAMETERS[index].name;
        index += 1;
    }
    names
};

const MATTE_WINDOW_PARAMETER_NAMES: [[&str; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT] = {
    let mut names = [[""; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT];
    let mut window = 0;
    while window < MATTE_WINDOW_LIMIT {
        let mut control = 0;
        while control < MATTE_WINDOW_PARAMETER_COUNT {
            names[window][control] = MATTE_WINDOW_PARAMETERS[window][control].name;
            control += 1;
        }
        window += 1;
    }
    names
};

const MATTE_ENABLED_INDEX: usize = 0;
const MATTE_WINDOW_COUNT_INDEX: usize = 1;
const MATTE_COMBINE_TOKEN_INDEX: usize = 2;
const MATTE_INVERT_INDEX: usize = 3;
const MATTE_MIX_INDEX: usize = 4;
const MATTE_QUALIFIER_ENABLED_INDEX: usize = 5;
const MATTE_HUE_CENTER_INDEX: usize = 6;
const MATTE_HUE_WIDTH_INDEX: usize = 7;
const MATTE_HUE_SOFTNESS_INDEX: usize = 8;
const MATTE_SATURATION_LOW_INDEX: usize = 9;
const MATTE_SATURATION_HIGH_INDEX: usize = 10;
const MATTE_SATURATION_SOFTNESS_INDEX: usize = 11;
const MATTE_LUMA_LOW_INDEX: usize = 12;
const MATTE_LUMA_HIGH_INDEX: usize = 13;
const MATTE_LUMA_SOFTNESS_INDEX: usize = 14;
const MATTE_DOMAIN_TOKEN_INDEX: usize = 15;

const MATTE_WINDOW_SHAPE_INDEX: usize = 0;
const MATTE_WINDOW_CENTER_X_INDEX: usize = 1;
const MATTE_WINDOW_CENTER_Y_INDEX: usize = 2;
const MATTE_WINDOW_HALF_WIDTH_INDEX: usize = 3;
const MATTE_WINDOW_HALF_HEIGHT_INDEX: usize = 4;
const MATTE_WINDOW_ROTATION_INDEX: usize = 5;
const MATTE_WINDOW_FEATHER_INDEX: usize = 6;
const MATTE_WINDOW_INVERT_INDEX: usize = 7;

/// The 48 matte descriptors every matte-capable kind carries (CC5 §2.2).
///
/// Appended verbatim to each of the four matte-capable descriptors, so the
/// bounds and neutrals cannot drift between kinds.
#[must_use]
pub const fn matte_parameters() -> &'static [EffectParameterDescriptor; MATTE_PARAMETER_COUNT] {
    &MATTE_PARAMETERS
}

/// The 48 matte parameter names, node controls first, then window `0..=3`.
///
/// A matte reset writes exactly these names to their neutrals.
#[must_use]
pub const fn matte_parameter_names() -> &'static [&'static str; MATTE_PARAMETER_COUNT] {
    &MATTE_PARAMETER_NAMES
}

/// The eight parameter names window `j` owns, or `None` past window 3.
#[must_use]
pub const fn matte_window_parameter_names(
    window: usize,
) -> Option<&'static [&'static str; MATTE_WINDOW_PARAMETER_COUNT]> {
    if window >= MATTE_WINDOW_LIMIT {
        return None;
    }
    Some(&MATTE_WINDOW_PARAMETER_NAMES[window])
}

/// Every window's descriptors, for the mask that shares them.
pub(crate) const fn all_matte_window_parameters()
-> &'static [[EffectParameterDescriptor; MATTE_WINDOW_PARAMETER_COUNT]; MATTE_WINDOW_LIMIT] {
    &MATTE_WINDOW_PARAMETERS
}

/// The eight descriptors window `j` owns, or `None` past window 3.
#[must_use]
pub const fn matte_window_parameters(
    window: usize,
) -> Option<&'static [EffectParameterDescriptor; MATTE_WINDOW_PARAMETER_COUNT]> {
    if window >= MATTE_WINDOW_LIMIT {
        return None;
    }
    Some(&MATTE_WINDOW_PARAMETERS[window])
}

/// Whether `name` is one of the 48 matte parameters.
///
/// Name-based rather than kind-based: `technical_lut` carries none of them, so
/// naming one there is the ordinary [`crate::OpError::UnknownEffectParam`]
/// rejection (CC5 §2.1).
#[must_use]
pub fn is_matte_parameter(name: &str) -> bool {
    MATTE_PARAMETER_NAMES.contains(&name)
}

/// Whether a node kind may carry a matte (CC5 §2.1).
#[must_use]
pub const fn matte_capable(kind: ColorNodeKind) -> bool {
    kind.supports_matte()
}

/// Whether an effect name is a matte-capable managed colour node (CC5 §2.1).
#[must_use]
pub fn is_matte_capable_color_node(name: &str) -> bool {
    ColorNodeKind::from_effect_name(name).is_some_and(ColorNodeKind::supports_matte)
}

/// Whether a matte parameter accepts `Hold` keyframes only (CC5 §5.1).
///
/// Tokens and counts switch discontinuously: interpolating between union and
/// intersection, or between one window and three, resolves states nobody
/// authored. Every other matte control — the window geometry, the mix, and
/// every qualifier scalar — is fully keyframable with any interpolation.
#[must_use]
pub fn is_hold_only_matte_parameter(name: &str) -> bool {
    if matches!(
        name,
        "matte_enabled"
            | "matte_window_count"
            | "matte_combine_token"
            | "matte_invert"
            | "matte_qualifier_enabled"
            | "matte_domain_token"
    ) {
        return true;
    }
    MATTE_WINDOW_PARAMETER_NAMES.iter().any(|window| {
        window[MATTE_WINDOW_SHAPE_INDEX] == name || window[MATTE_WINDOW_INVERT_INDEX] == name
    })
}

/// Append the 48 matte parameters to one kind's own control table (CC5 §2.2).
///
/// `N` is checked against the base table's length at compile time, so a kind
/// whose control table grows cannot silently drop a matte parameter.
const fn with_matte_parameters<const N: usize>(
    base: &[EffectParameterDescriptor],
) -> [EffectParameterDescriptor; N] {
    assert!(
        N == base.len() + MATTE_PARAMETER_COUNT,
        "a matte-capable descriptor is its own controls plus the 48 matte parameters"
    );
    let mut parameters = [COLOR_NODE_BYPASS_DESCRIPTOR; N];
    let mut index = 0;
    while index < base.len() {
        parameters[index] = base[index];
        index += 1;
    }
    let mut matte = 0;
    while matte < MATTE_PARAMETER_COUNT {
        parameters[base.len() + matte] = MATTE_PARAMETERS[matte];
        matte += 1;
    }
    parameters
}

/// One geometric window resolved to its stored integers (CC5 §2.2, §2.3).
///
/// Callers pass a *keyframe-evaluated* effect ([`Effect::evaluated_at`]); this
/// type performs no automation evaluation of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatteWindowParams {
    /// `1` rect, `2` ellipse — the `mask.shape_token` vocabulary, reused.
    pub shape_token: i64,
    /// Centre `x` in basis points of the frame width.
    pub center_x_bp: i64,
    /// Centre `y` in basis points of the frame height.
    pub center_y_bp: i64,
    /// Half width in basis points of the frame width.
    pub half_width_bp: i64,
    /// Half height in basis points of the frame height.
    pub half_height_bp: i64,
    /// Rotation in hundredths of a degree, clockwise as the viewer sees it.
    pub rotation_cd: i64,
    /// Symmetric feather band in basis points of the normalized field.
    pub feather_bp: i64,
    /// `1` complements this window only, before the combine.
    pub invert: i64,
}

impl MatteWindowParams {
    /// The window every matte-capable node resolves when nothing is stored: a
    /// centred rect covering the middle half of the frame, unfeathered.
    pub const NEUTRAL: Self = Self {
        shape_token: 1,
        center_x_bp: 5_000,
        center_y_bp: 5_000,
        half_width_bp: 2_500,
        half_height_bp: 2_500,
        rotation_cd: 0,
        feather_bp: 0,
        invert: 0,
    };

    fn resolve(effect: &Effect, window: usize) -> Self {
        matte_window_parameters(window)
            .map_or(Self::NEUTRAL, |table| Self::resolve_from(effect, table))
    }

    /// Resolve one window from a table in [`matte_window_parameters`] order.
    pub(crate) fn resolve_from(
        effect: &Effect,
        table: &[EffectParameterDescriptor; MATTE_WINDOW_PARAMETER_COUNT],
    ) -> Self {
        let stored = |index: usize| {
            let descriptor = table[index];
            stored_integer(effect, descriptor.name, descriptor.neutral)
                .clamp(descriptor.min, descriptor.max)
        };
        Self {
            shape_token: stored(MATTE_WINDOW_SHAPE_INDEX),
            center_x_bp: stored(MATTE_WINDOW_CENTER_X_INDEX),
            center_y_bp: stored(MATTE_WINDOW_CENTER_Y_INDEX),
            half_width_bp: stored(MATTE_WINDOW_HALF_WIDTH_INDEX),
            half_height_bp: stored(MATTE_WINDOW_HALF_HEIGHT_INDEX),
            rotation_cd: stored(MATTE_WINDOW_ROTATION_INDEX),
            feather_bp: stored(MATTE_WINDOW_FEATHER_INDEX),
            invert: stored(MATTE_WINDOW_INVERT_INDEX),
        }
    }

    /// Whether the stored shape token selects the ellipse (CC5 §2.3).
    #[must_use]
    pub const fn is_ellipse(self) -> bool {
        self.shape_token == 2
    }

    /// Whether this window's own coverage is complemented before the combine.
    #[must_use]
    pub const fn is_inverted(self) -> bool {
        self.invert >= 1
    }
}

/// The HSL qualifier resolved to its stored integers (CC5 §2.2, §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatteQualifierParams {
    /// `matte_qualifier_enabled`, `0` or `1`.
    pub enabled: i64,
    /// Hue band centre in hundredths of a degree, `0..=35999`.
    pub hue_center_cd: i64,
    /// Hue half-width. [`MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES`] disables the
    /// hue leg entirely, achromatic pixels included (CC5 §2.4).
    pub hue_width_cd: i64,
    /// Hue shoulder width beyond the half-width.
    pub hue_softness_cd: i64,
    /// Saturation band low edge in basis points.
    pub sat_low_bp: i64,
    /// Saturation band high edge in basis points.
    pub sat_high_bp: i64,
    /// Saturation band shoulder width in basis points.
    pub sat_softness_bp: i64,
    /// Luma band low edge in basis points.
    pub luma_low_bp: i64,
    /// Luma band high edge in basis points.
    pub luma_high_bp: i64,
    /// Luma band shoulder width in basis points.
    pub luma_softness_bp: i64,
}

impl MatteQualifierParams {
    /// The all-neutral qualifier: disabled, hue leg off, both bands full.
    pub const NEUTRAL: Self = Self {
        enabled: 0,
        hue_center_cd: 0,
        hue_width_cd: MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES,
        hue_softness_cd: 0,
        sat_low_bp: 0,
        sat_high_bp: 10_000,
        sat_softness_bp: 0,
        luma_low_bp: 0,
        luma_high_bp: 10_000,
        luma_softness_bp: 0,
    };

    /// Whether the qualifier leg participates in the coverage.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.enabled >= 1
    }

    /// Whether the hue leg is disabled by a 180° half-width (CC5 §2.4).
    #[must_use]
    pub const fn hue_leg_disabled(self) -> bool {
        self.hue_width_cd >= MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES
    }

    /// Whether the saturation band's low edge is above its high edge.
    #[must_use]
    pub const fn saturation_band_inverted(self) -> bool {
        self.sat_low_bp > self.sat_high_bp
    }

    /// Whether the luma band's low edge is above its high edge.
    #[must_use]
    pub const fn luma_band_inverted(self) -> bool {
        self.luma_low_bp > self.luma_high_bp
    }
}

/// Every matte control of one node resolved to its stored integer (CC5 §2.2).
///
/// Callers pass a *keyframe-evaluated* effect ([`Effect::evaluated_at`]); this
/// type performs no automation evaluation of its own. Omitted parameters
/// resolve to their descriptor neutrals and out-of-range values are clamped
/// defensively, so a rendered frame can never fail — neither case is reachable
/// through the edit path, which rejects both atomically.
///
/// Every §2.6 question is answered on these integers, never on floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatteParams {
    /// `matte_enabled`, the master switch. `0` makes the node byte-identical
    /// to its CC4 self.
    pub enabled: i64,
    /// Active windows, `0..=4`. Windows at index `>= window_count` are stored
    /// but never rendered.
    pub window_count: usize,
    /// `0` union, `1` intersection.
    pub combine_token: i64,
    /// `1` complements the combined coverage before the mix.
    pub invert: i64,
    /// `matte_mix_basis_points`, `0..=10000`: scales the final coverage.
    pub mix_bp: i64,
    /// Qualifier identity, 0 for a generic range or 1 for the SDR skin preset.
    pub domain_token: i64,
    /// The HSL qualifier leg.
    pub qualifier: MatteQualifierParams,
    /// All four windows, resolved whether or not they are active.
    pub windows: [MatteWindowParams; MATTE_WINDOW_LIMIT],
}

impl MatteParams {
    /// The matte a node carries when it stores no `matte_*` parameter: an
    /// inactive matte, which is what makes a pre-CC5 project render
    /// bit-identically (CC5 §8).
    pub const NEUTRAL: Self = Self {
        enabled: 0,
        window_count: 0,
        combine_token: 0,
        invert: 0,
        mix_bp: MATTE_MIX_BASIS_POINTS_MAX,
        domain_token: 0,
        qualifier: MatteQualifierParams::NEUTRAL,
        windows: [MatteWindowParams::NEUTRAL; MATTE_WINDOW_LIMIT],
    };

    /// Resolve a keyframe-evaluated matte-capable node.
    ///
    /// An effect whose kind carries no matte — `technical_lut`, or any effect
    /// outside the managed stack — resolves to [`Self::NEUTRAL`], so a
    /// hand-edited file cannot make a technical input transform partial.
    #[must_use]
    pub fn from_effect(effect: &Effect) -> Self {
        if !is_matte_capable_color_node(&effect.name) {
            return Self::NEUTRAL;
        }
        let stored = |index: usize| {
            let descriptor = MATTE_CONTROL_PARAMETERS[index];
            stored_integer(effect, descriptor.name, descriptor.neutral)
                .clamp(descriptor.min, descriptor.max)
        };
        let window_count = usize::try_from(stored(MATTE_WINDOW_COUNT_INDEX)).unwrap_or(0);
        Self {
            enabled: stored(MATTE_ENABLED_INDEX),
            window_count: window_count.min(MATTE_WINDOW_LIMIT),
            combine_token: stored(MATTE_COMBINE_TOKEN_INDEX),
            invert: stored(MATTE_INVERT_INDEX),
            mix_bp: stored(MATTE_MIX_INDEX),
            domain_token: stored(MATTE_DOMAIN_TOKEN_INDEX),
            qualifier: MatteQualifierParams {
                enabled: stored(MATTE_QUALIFIER_ENABLED_INDEX),
                hue_center_cd: stored(MATTE_HUE_CENTER_INDEX),
                hue_width_cd: stored(MATTE_HUE_WIDTH_INDEX),
                hue_softness_cd: stored(MATTE_HUE_SOFTNESS_INDEX),
                sat_low_bp: stored(MATTE_SATURATION_LOW_INDEX),
                sat_high_bp: stored(MATTE_SATURATION_HIGH_INDEX),
                sat_softness_bp: stored(MATTE_SATURATION_SOFTNESS_INDEX),
                luma_low_bp: stored(MATTE_LUMA_LOW_INDEX),
                luma_high_bp: stored(MATTE_LUMA_HIGH_INDEX),
                luma_softness_bp: stored(MATTE_LUMA_SOFTNESS_INDEX),
            },
            windows: [
                MatteWindowParams::resolve(effect, 0),
                MatteWindowParams::resolve(effect, 1),
                MatteWindowParams::resolve(effect, 2),
                MatteWindowParams::resolve(effect, 3),
            ],
        }
    }

    /// Whether the master switch is on.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled >= 1
    }

    /// Whether the combined coverage is complemented before the mix.
    #[must_use]
    pub const fn is_inverted(&self) -> bool {
        self.invert >= 1
    }

    /// Whether the windows combine by intersection rather than union.
    #[must_use]
    pub const fn intersects(&self) -> bool {
        self.combine_token >= 1
    }

    /// The active windows, in index order (CC5 §2.3).
    pub fn active_windows(&self) -> std::slice::Iter<'_, MatteWindowParams> {
        self.windows[..self.window_count].iter()
    }

    /// One stored window, active or not, or `None` past window 3.
    #[must_use]
    pub const fn window(&self, index: usize) -> Option<&MatteWindowParams> {
        if index >= MATTE_WINDOW_LIMIT {
            return None;
        }
        Some(&self.windows[index])
    }

    /// Whether the matte is inactive, so no matte block is written and the
    /// node is byte-identical to its CC4 self (CC5 §2.6, rule 1).
    ///
    /// True when the master switch is off, or when the matte is enabled but
    /// selects everything at full strength: no window, no qualifier, no
    /// invert, and full mix.
    #[must_use]
    pub const fn is_inactive_matte(&self) -> bool {
        if !self.is_enabled() {
            return true;
        }
        self.window_count == 0
            && !self.qualifier.is_enabled()
            && self.invert == 0
            && self.mix_bp == MATTE_MIX_BASIS_POINTS_MAX
    }

    /// Whether the node carries a matte the renderer must evaluate.
    #[must_use]
    pub const fn has_matte(&self) -> bool {
        !self.is_inactive_matte()
    }

    /// Whether the matte makes the whole node the exact identity (CC5 §2.6,
    /// rule 2), reported as [`ColorNodeInactiveReason::MatteExcluded`].
    ///
    /// Either the mix is zero, or an empty matte is inverted, which is `m = 0`
    /// at every pixel.
    #[must_use]
    pub const fn node_excluded_by_matte(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        self.mix_bp == 0
            || (self.window_count == 0 && !self.qualifier.is_enabled() && self.invert >= 1)
    }

    /// The qualifier bands whose low edge resolved above their high edge
    /// (CC5 §2.6).
    ///
    /// Such a band evaluates to `0` — no clamping, no reordering, no error —
    /// and QA reports it as `matte_band_inverted_by_automation`. The test is
    /// arithmetic: whether the qualifier is enabled at all is the reporter's
    /// question, not this accessor's.
    #[must_use]
    pub fn degenerate_bands(&self) -> Vec<&'static str> {
        let mut bands = Vec::new();
        if self.qualifier.saturation_band_inverted() {
            bands.push(MATTE_SATURATION_BAND);
        }
        if self.qualifier.luma_band_inverted() {
            bands.push(MATTE_LUMA_BAND);
        }
        bands
    }

    /// The evaluated mix as a coverage scale in `0.0..=1.0`.
    ///
    /// `0..=10000` is exactly representable in `f32`, so the conversion is
    /// exact and the endpoints are precisely `0.0` and `1.0`.
    #[must_use]
    pub fn mix(&self) -> f32 {
        let clamped = self.mix_bp.clamp(0, MATTE_MIX_BASIS_POINTS_MAX);
        f32::from(u16::try_from(clamped).unwrap_or_default()) / 10_000.0
    }
}

/// Parameters in the `primary_correction` descriptor: ten CC1 controls plus
/// the 48 matte parameters (CC5 §2.2).
pub const PRIMARY_CORRECTION_DESCRIPTOR_PARAMETER_COUNT: usize = 10 + MATTE_PARAMETER_COUNT;
/// Parameters in the `color_wheels` descriptor: twelve CC3 controls, `bypass`,
/// and the 48 matte parameters (CC5 §2.2).
pub const COLOR_WHEELS_DESCRIPTOR_PARAMETER_COUNT: usize = 13 + MATTE_PARAMETER_COUNT;
/// Parameters in the `color_curves` descriptor: the 133 CC3 curve parameters
/// plus the 48 matte parameters (CC5 §2.2).
pub const COLOR_CURVES_DESCRIPTOR_PARAMETER_COUNT: usize =
    COLOR_CURVES_PARAMETER_COUNT + MATTE_PARAMETER_COUNT;
/// Parameters in the `creative_look` descriptor: four CC4 controls plus the 48
/// CC5 matte parameters (CC5 §2.2). `technical_lut` keeps its four: a
/// partially applied source normalization is not a meaningful state.
pub const CREATIVE_LOOK_DESCRIPTOR_PARAMETER_COUNT: usize = 4 + MATTE_PARAMETER_COUNT;

const PRIMARY_CORRECTION_DESCRIPTOR_PARAMETERS: [EffectParameterDescriptor;
    PRIMARY_CORRECTION_DESCRIPTOR_PARAMETER_COUNT] =
    with_matte_parameters(&PRIMARY_CORRECTION_PARAMETERS);
const COLOR_WHEELS_DESCRIPTOR_PARAMETERS: [EffectParameterDescriptor;
    COLOR_WHEELS_DESCRIPTOR_PARAMETER_COUNT] = with_matte_parameters(&COLOR_WHEELS_PARAMETERS);
const COLOR_CURVES_DESCRIPTOR_PARAMETERS: [EffectParameterDescriptor;
    COLOR_CURVES_DESCRIPTOR_PARAMETER_COUNT] = with_matte_parameters(&COLOR_CURVES_PARAMETERS);
const CREATIVE_LOOK_DESCRIPTOR_PARAMETERS: [EffectParameterDescriptor;
    CREATIVE_LOOK_DESCRIPTOR_PARAMETER_COUNT] = with_matte_parameters(&CREATIVE_LOOK_PARAMETERS);

/// The shared bypass control of every audio node (AU2 §2.1).
///
/// One `EffectParameterDescriptor` reused by all eleven audio descriptors —
/// AU2's eight plus AU5 §2.1's three repair nodes —
/// following [`COLOR_NODE_BYPASS_DESCRIPTOR`]. `bypass = 1` turns the node's
/// gain computer off; the node's delay line is still applied, so bypass never
/// changes a chain's declared lookahead. Hold-only (AU2 §2.2).
const AUDIO_BYPASS_DESCRIPTOR: EffectParameterDescriptor = EffectParameterDescriptor {
    name: "bypass",
    min: 0,
    max: 1,
    neutral: 0,
    uniform: EffectUniform::AudioBypass,
};

/// The latency-bearing parameter shared by `audio_compressor`,
/// `audio_true_peak_limiter`, `audio_denoise` and `audio_declick`
/// (AU2 §2.2, widened by AU5 §2.2 rule 10).
///
/// Read once when a chain runtime is built and never keyframed, so it is the
/// one parameter [`chain_lookahead_milliseconds`](crate::chain_lookahead_milliseconds)
/// sums.
pub(crate) const AUDIO_LOOKAHEAD_PARAMETER: &str = "lookahead_milliseconds";

/// The compressor's RMS detector window, in milliseconds (AU2 §0 E16).
///
/// The window's length is fixed when the chain runtime is built, so a curve on
/// it would be silently ignored; it is static like the lookahead parameters,
/// but it is *not* latency and never enters
/// [`chain_lookahead_milliseconds`](crate::chain_lookahead_milliseconds).
pub(crate) const AUDIO_RMS_WINDOW_PARAMETER: &str = "rms_window_milliseconds";

/// AU5 §2.1: how many ISO third-octave bands one learned noise profile carries.
pub const NOISE_PROFILE_BAND_COUNT: usize = 31;

/// AU5 §2.1 rule 5 (R4): the neutral of every one of the 31 profile rows, in
/// tenth dBFS on `band_level_hundredths`' scale (AU5 §3.3 rule 43).
///
/// All 31 at this value means *no profile has been learned*, and the runtime
/// reads that as unity gain. A neutral of 0 would instead make the gain law's
/// numerator negative for every real signal, so an unlearned node would
/// attenuate everything by the whole `reduction_tenth_db` while `export_ready`
/// — which counts errors only — shipped it. A -120 dB floor gates nothing, so
/// the identity survives any combination of `reduction_tenth_db`.
pub const PROFILE_BAND_NEUTRAL_TENTH_DB: i64 = -1_200;

/// AU5 §2.1: the 31 profile row names, low band to high.
///
/// Spelled once here so [`is_noise_profile_parameter`] and the descriptor
/// itself cannot disagree about which rows are the profile.
pub const NOISE_PROFILE_PARAMETER_NAMES: [&str; NOISE_PROFILE_BAND_COUNT] = [
    "profile_band01_tenth_db",
    "profile_band02_tenth_db",
    "profile_band03_tenth_db",
    "profile_band04_tenth_db",
    "profile_band05_tenth_db",
    "profile_band06_tenth_db",
    "profile_band07_tenth_db",
    "profile_band08_tenth_db",
    "profile_band09_tenth_db",
    "profile_band10_tenth_db",
    "profile_band11_tenth_db",
    "profile_band12_tenth_db",
    "profile_band13_tenth_db",
    "profile_band14_tenth_db",
    "profile_band15_tenth_db",
    "profile_band16_tenth_db",
    "profile_band17_tenth_db",
    "profile_band18_tenth_db",
    "profile_band19_tenth_db",
    "profile_band20_tenth_db",
    "profile_band21_tenth_db",
    "profile_band22_tenth_db",
    "profile_band23_tenth_db",
    "profile_band24_tenth_db",
    "profile_band25_tenth_db",
    "profile_band26_tenth_db",
    "profile_band27_tenth_db",
    "profile_band28_tenth_db",
    "profile_band29_tenth_db",
    "profile_band30_tenth_db",
    "profile_band31_tenth_db",
];

/// One profile row: `-1200..=0` tenth dBFS, neutral
/// [`PROFILE_BAND_NEUTRAL_TENTH_DB`], on the one shared uniform.
const fn profile_band_descriptor(name: &'static str) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min: PROFILE_BAND_NEUTRAL_TENTH_DB,
        max: 0,
        neutral: PROFILE_BAND_NEUTRAL_TENTH_DB,
        uniform: EffectUniform::DenoiseProfileBand,
    }
}

/// AU5 §2.1: `audio_denoise`'s 36 rows — five controls and the 31-row profile
/// block — built once so the block cannot drift from
/// [`NOISE_PROFILE_PARAMETER_NAMES`].
const fn denoise_parameters() -> [EffectParameterDescriptor; 5 + NOISE_PROFILE_BAND_COUNT] {
    let mut parameters = [AUDIO_BYPASS_DESCRIPTOR; 5 + NOISE_PROFILE_BAND_COUNT];
    parameters[1] = EffectParameterDescriptor {
        name: "reduction_tenth_db",
        min: 0,
        max: 400,
        neutral: 0,
        uniform: EffectUniform::DenoiseReduction,
    };
    parameters[2] = EffectParameterDescriptor {
        name: "floor_offset_tenth_db",
        min: -200,
        max: 200,
        neutral: 0,
        uniform: EffectUniform::DenoiseFloorOffset,
    };
    parameters[3] = EffectParameterDescriptor {
        name: "smoothing_milliseconds",
        min: 0,
        max: 200,
        neutral: 50,
        uniform: EffectUniform::DenoiseSmoothing,
    };
    parameters[4] = EffectParameterDescriptor {
        name: AUDIO_LOOKAHEAD_PARAMETER,
        min: 12,
        max: 12,
        neutral: 12,
        uniform: EffectUniform::DenoiseLookahead,
    };
    let mut band = 0;
    while band < NOISE_PROFILE_BAND_COUNT {
        parameters[5 + band] = profile_band_descriptor(NOISE_PROFILE_PARAMETER_NAMES[band]);
        band += 1;
    }
    parameters
}

const AUDIO_DENOISE_PARAMETERS: [EffectParameterDescriptor; 5 + NOISE_PROFILE_BAND_COUNT] =
    denoise_parameters();

/// Built-in effect metadata used by validation, rendering, and agent documentation.
pub const EFFECT_DESCRIPTORS: &[EffectDescriptor] = &[
    EffectDescriptor {
        name: "brightness",
        parameters: &[EffectParameterDescriptor {
            name: "percent",
            min: -100,
            max: 100,
            neutral: 0,
            uniform: EffectUniform::Brightness,
        }],
    },
    EffectDescriptor {
        name: "contrast",
        parameters: &[EffectParameterDescriptor {
            name: "percent",
            min: -100,
            max: 100,
            neutral: 0,
            uniform: EffectUniform::Contrast,
        }],
    },
    EffectDescriptor {
        name: "saturation",
        parameters: &[EffectParameterDescriptor {
            name: "percent",
            min: -100,
            max: 100,
            neutral: 0,
            uniform: EffectUniform::Saturation,
        }],
    },
    EffectDescriptor {
        name: "opacity",
        parameters: &[EffectParameterDescriptor {
            name: "percent",
            min: 0,
            max: 100,
            neutral: 100,
            uniform: EffectUniform::Opacity,
        }],
    },
    EffectDescriptor {
        name: "transform",
        parameters: &[
            EffectParameterDescriptor {
                name: "scale_percent",
                min: 1,
                max: 400,
                neutral: 100,
                uniform: EffectUniform::Scale,
            },
            EffectParameterDescriptor {
                name: "x_percent",
                min: -100,
                max: 100,
                neutral: 0,
                uniform: EffectUniform::OffsetX,
            },
            EffectParameterDescriptor {
                name: "y_percent",
                min: -100,
                max: 100,
                neutral: 0,
                uniform: EffectUniform::OffsetY,
            },
            // MO1 R1: per-axis scale, each multiplying the uniform master.
            EffectParameterDescriptor {
                name: "scale_x_percent",
                min: 1,
                max: 400,
                neutral: 100,
                uniform: EffectUniform::ScaleX,
            },
            EffectParameterDescriptor {
                name: "scale_y_percent",
                min: 1,
                max: 400,
                neutral: 100,
                uniform: EffectUniform::ScaleY,
            },
            // MO1 R1: rotation, one full turn each way (Premiere: clockwise).
            EffectParameterDescriptor {
                name: "rotation_centidegrees",
                min: -36_000,
                max: 36_000,
                neutral: 0,
                uniform: EffectUniform::Rotation,
            },
            // MO1 R1: anchor, centre-neutral (off-layer pivots deferred).
            EffectParameterDescriptor {
                name: "anchor_x_basis_points",
                min: 0,
                max: 10_000,
                neutral: 5_000,
                uniform: EffectUniform::AnchorX,
            },
            EffectParameterDescriptor {
                name: "anchor_y_basis_points",
                min: 0,
                max: 10_000,
                neutral: 5_000,
                uniform: EffectUniform::AnchorY,
            },
            // MO1 R1: fine triple — fractions live in fine (canonical-writer
            // rule); readers sum position / multiply scale (R2, Part B).
            EffectParameterDescriptor {
                name: "x_basis_points",
                min: -10_000,
                max: 10_000,
                neutral: 0,
                uniform: EffectUniform::OffsetXBasisPoints,
            },
            EffectParameterDescriptor {
                name: "y_basis_points",
                min: -10_000,
                max: 10_000,
                neutral: 0,
                uniform: EffectUniform::OffsetYBasisPoints,
            },
            EffectParameterDescriptor {
                name: "scale_fine_hundredths",
                min: 100,
                max: 40_000,
                neutral: 10_000,
                uniform: EffectUniform::ScaleFine,
            },
        ],
    },
    EffectDescriptor {
        name: "corner_pin",
        parameters: crate::corner_pin::PARAMETERS,
    },
    EffectDescriptor {
        name: "crop",
        parameters: &[
            EffectParameterDescriptor {
                name: "left_percent",
                min: 0,
                max: 45,
                neutral: 0,
                uniform: EffectUniform::CropLeft,
            },
            EffectParameterDescriptor {
                name: "right_percent",
                min: 0,
                max: 45,
                neutral: 0,
                uniform: EffectUniform::CropRight,
            },
            EffectParameterDescriptor {
                name: "top_percent",
                min: 0,
                max: 45,
                neutral: 0,
                uniform: EffectUniform::CropTop,
            },
            EffectParameterDescriptor {
                name: "bottom_percent",
                min: 0,
                max: 45,
                neutral: 0,
                uniform: EffectUniform::CropBottom,
            },
        ],
    },
    EffectDescriptor {
        name: "reframe",
        parameters: &[
            EffectParameterDescriptor {
                name: "target_aspect_basis_points",
                min: 1_000,
                max: 40_000,
                neutral: 17_778,
                uniform: EffectUniform::ReframeAspect,
            },
            EffectParameterDescriptor {
                name: "focus_x_percent",
                min: 0,
                max: 100,
                neutral: 50,
                uniform: EffectUniform::ReframeFocusX,
            },
            EffectParameterDescriptor {
                name: "focus_y_percent",
                min: 0,
                max: 100,
                neutral: 50,
                uniform: EffectUniform::ReframeFocusY,
            },
            EffectParameterDescriptor {
                name: "focus_x_basis_points",
                min: 0,
                max: 10_000,
                neutral: 5_000,
                uniform: EffectUniform::ReframeFocusXBasisPoints,
            },
            EffectParameterDescriptor {
                name: "focus_y_basis_points",
                min: 0,
                max: 10_000,
                neutral: 5_000,
                uniform: EffectUniform::ReframeFocusYBasisPoints,
            },
        ],
    },
    EffectDescriptor {
        name: "primary_correction",
        parameters: &PRIMARY_CORRECTION_DESCRIPTOR_PARAMETERS,
    },
    EffectDescriptor {
        name: "color_wheels",
        parameters: &COLOR_WHEELS_DESCRIPTOR_PARAMETERS,
    },
    EffectDescriptor {
        name: "color_curves",
        parameters: &COLOR_CURVES_DESCRIPTOR_PARAMETERS,
    },
    EffectDescriptor {
        name: "technical_lut",
        parameters: &TECHNICAL_LUT_PARAMETERS,
    },
    EffectDescriptor {
        name: "creative_look",
        parameters: &CREATIVE_LOOK_DESCRIPTOR_PARAMETERS,
    },
    EffectDescriptor {
        name: "look_lut",
        parameters: &[
            EffectParameterDescriptor {
                name: "preset_token",
                min: 0,
                max: 4,
                neutral: 0,
                uniform: EffectUniform::LutPreset,
            },
            EffectParameterDescriptor {
                name: "intensity_percent",
                min: 0,
                max: 100,
                neutral: 100,
                uniform: EffectUniform::LutIntensity,
            },
        ],
    },
    EffectDescriptor {
        name: "cube_lut",
        parameters: &[EffectParameterDescriptor {
            name: "intensity_percent",
            min: 0,
            max: 100,
            neutral: 100,
            uniform: EffectUniform::ExternalLutIntensity,
        }],
    },
    EffectDescriptor {
        name: "mask",
        parameters: &crate::mask_windows::mask_parameters(&[
            EffectParameterDescriptor {
                name: "shape_token",
                min: 1,
                max: crate::MASK_PATH_SHAPE_TOKEN,
                neutral: 1,
                uniform: EffectUniform::MaskShape,
            },
            EffectParameterDescriptor {
                name: "center_x_percent",
                min: 0,
                max: 100,
                neutral: 50,
                uniform: EffectUniform::MaskCenterX,
            },
            EffectParameterDescriptor {
                name: "center_y_percent",
                min: 0,
                max: 100,
                neutral: 50,
                uniform: EffectUniform::MaskCenterY,
            },
            EffectParameterDescriptor {
                name: "width_percent",
                min: 1,
                max: 200,
                neutral: 100,
                uniform: EffectUniform::MaskWidth,
            },
            EffectParameterDescriptor {
                name: "height_percent",
                min: 1,
                max: 200,
                neutral: 100,
                uniform: EffectUniform::MaskHeight,
            },
            EffectParameterDescriptor {
                name: "feather_percent",
                min: 0,
                max: 100,
                neutral: 0,
                uniform: EffectUniform::MaskFeather,
            },
            EffectParameterDescriptor {
                name: "invert",
                min: 0,
                max: 1,
                neutral: 0,
                uniform: EffectUniform::MaskInvert,
            },
        ]),
    },
    EffectDescriptor {
        name: "chroma_key",
        parameters: &crate::screen_key::with_screen_key(&[
            EffectParameterDescriptor {
                name: "key_red",
                min: 0,
                max: 255,
                neutral: 0,
                uniform: EffectUniform::KeyRed,
            },
            EffectParameterDescriptor {
                name: "key_green",
                min: 0,
                max: 255,
                neutral: 255,
                uniform: EffectUniform::KeyGreen,
            },
            EffectParameterDescriptor {
                name: "key_blue",
                min: 0,
                max: 255,
                neutral: 0,
                uniform: EffectUniform::KeyBlue,
            },
            EffectParameterDescriptor {
                name: "threshold_percent",
                min: 0,
                max: 100,
                neutral: 15,
                uniform: EffectUniform::KeyThreshold,
            },
            EffectParameterDescriptor {
                name: "softness_percent",
                min: 0,
                max: 100,
                neutral: 10,
                uniform: EffectUniform::KeySoftness,
            },
            EffectParameterDescriptor {
                name: "spill_percent",
                min: 0,
                max: 100,
                neutral: 50,
                uniform: EffectUniform::KeySpill,
            },
        ]),
    },
    EffectDescriptor {
        name: crate::GAUSSIAN_BLUR_EFFECT_NAME,
        parameters: &crate::picture_effects::GAUSSIAN_BLUR_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::GLOW_EFFECT_NAME,
        parameters: &crate::picture_effects::GLOW_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::DROP_SHADOW_EFFECT_NAME,
        parameters: &crate::picture_effects::DROP_SHADOW_PARAMETERS,
    },
    EffectDescriptor {
        name: "audio_gain",
        parameters: &[
            EffectParameterDescriptor {
                name: "gain_tenth_db",
                min: -600,
                max: 120,
                neutral: 0,
                uniform: EffectUniform::AudioGain,
            },
            AUDIO_BYPASS_DESCRIPTOR,
        ],
    },
    EffectDescriptor {
        name: "audio_eq",
        parameters: &[
            EffectParameterDescriptor {
                name: "low_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::EqLowGain,
            },
            EffectParameterDescriptor {
                name: "mid_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::EqMidGain,
            },
            EffectParameterDescriptor {
                name: "high_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::EqHighGain,
            },
            AUDIO_BYPASS_DESCRIPTOR,
        ],
    },
    EffectDescriptor {
        name: "audio_compressor",
        parameters: &[
            EffectParameterDescriptor {
                name: "threshold_tenth_db",
                min: -600,
                max: 0,
                neutral: 0,
                uniform: EffectUniform::CompressorThreshold,
            },
            EffectParameterDescriptor {
                name: "ratio_hundredths",
                min: 100,
                max: 2_000,
                neutral: 100,
                uniform: EffectUniform::CompressorRatio,
            },
            EffectParameterDescriptor {
                name: "attack_milliseconds",
                min: 1,
                max: 1_000,
                neutral: 10,
                uniform: EffectUniform::CompressorAttack,
            },
            EffectParameterDescriptor {
                name: "release_milliseconds",
                min: 10,
                max: 5_000,
                neutral: 250,
                uniform: EffectUniform::CompressorRelease,
            },
            EffectParameterDescriptor {
                name: "makeup_gain_tenth_db",
                min: -120,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::CompressorMakeup,
            },
            EffectParameterDescriptor {
                name: "knee_tenth_db",
                min: 0,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::CompressorKnee,
            },
            EffectParameterDescriptor {
                name: "detector",
                min: 0,
                max: 1,
                neutral: 0,
                uniform: EffectUniform::CompressorDetector,
            },
            EffectParameterDescriptor {
                name: "rms_window_milliseconds",
                min: 1,
                max: 100,
                neutral: 10,
                uniform: EffectUniform::CompressorRmsWindow,
            },
            EffectParameterDescriptor {
                name: AUDIO_LOOKAHEAD_PARAMETER,
                min: 0,
                max: 10,
                neutral: 0,
                uniform: EffectUniform::CompressorLookahead,
            },
            AUDIO_BYPASS_DESCRIPTOR,
        ],
    },
    EffectDescriptor {
        name: "audio_ducking",
        parameters: &[
            EffectParameterDescriptor {
                name: "threshold_tenth_db",
                min: -600,
                max: 0,
                neutral: -300,
                uniform: EffectUniform::DuckThreshold,
            },
            EffectParameterDescriptor {
                name: "reduction_tenth_db",
                min: 0,
                max: 600,
                neutral: 120,
                uniform: EffectUniform::DuckReduction,
            },
            EffectParameterDescriptor {
                name: "attack_milliseconds",
                min: 1,
                max: 1_000,
                neutral: 20,
                uniform: EffectUniform::DuckAttack,
            },
            EffectParameterDescriptor {
                name: "release_milliseconds",
                min: 10,
                max: 5_000,
                neutral: 300,
                uniform: EffectUniform::DuckRelease,
            },
            AUDIO_BYPASS_DESCRIPTOR,
        ],
    },
    EffectDescriptor {
        name: "audio_limiter",
        parameters: &[
            EffectParameterDescriptor {
                name: "ceiling_tenth_db",
                min: -120,
                max: 0,
                neutral: -10,
                uniform: EffectUniform::LimiterCeiling,
            },
            AUDIO_BYPASS_DESCRIPTOR,
        ],
    },
    EffectDescriptor {
        name: "audio_parametric_eq",
        parameters: &[
            AUDIO_BYPASS_DESCRIPTOR,
            EffectParameterDescriptor {
                name: "high_pass_hertz",
                min: 0,
                max: 1_000,
                neutral: 0,
                uniform: EffectUniform::ParametricEqHighPassHertz,
            },
            EffectParameterDescriptor {
                name: "low_shelf_hertz",
                min: 20,
                max: 1_000,
                neutral: 100,
                uniform: EffectUniform::ParametricEqLowShelfHertz,
            },
            EffectParameterDescriptor {
                name: "low_shelf_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqLowShelfGain,
            },
            EffectParameterDescriptor {
                name: "band1_hertz",
                min: 20,
                max: 20_000,
                neutral: 120,
                uniform: EffectUniform::ParametricEqBand1Hertz,
            },
            EffectParameterDescriptor {
                name: "band1_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqBand1Gain,
            },
            EffectParameterDescriptor {
                name: "band1_q_hundredths",
                min: 10,
                max: 1_800,
                neutral: 71,
                uniform: EffectUniform::ParametricEqBand1Q,
            },
            EffectParameterDescriptor {
                name: "band2_hertz",
                min: 20,
                max: 20_000,
                neutral: 500,
                uniform: EffectUniform::ParametricEqBand2Hertz,
            },
            EffectParameterDescriptor {
                name: "band2_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqBand2Gain,
            },
            EffectParameterDescriptor {
                name: "band2_q_hundredths",
                min: 10,
                max: 1_800,
                neutral: 71,
                uniform: EffectUniform::ParametricEqBand2Q,
            },
            EffectParameterDescriptor {
                name: "band3_hertz",
                min: 20,
                max: 20_000,
                neutral: 2_000,
                uniform: EffectUniform::ParametricEqBand3Hertz,
            },
            EffectParameterDescriptor {
                name: "band3_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqBand3Gain,
            },
            EffectParameterDescriptor {
                name: "band3_q_hundredths",
                min: 10,
                max: 1_800,
                neutral: 71,
                uniform: EffectUniform::ParametricEqBand3Q,
            },
            EffectParameterDescriptor {
                name: "band4_hertz",
                min: 20,
                max: 20_000,
                neutral: 8_000,
                uniform: EffectUniform::ParametricEqBand4Hertz,
            },
            EffectParameterDescriptor {
                name: "band4_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqBand4Gain,
            },
            EffectParameterDescriptor {
                name: "band4_q_hundredths",
                min: 10,
                max: 1_800,
                neutral: 71,
                uniform: EffectUniform::ParametricEqBand4Q,
            },
            EffectParameterDescriptor {
                name: "high_shelf_hertz",
                min: 1_000,
                max: 20_000,
                neutral: 8_000,
                uniform: EffectUniform::ParametricEqHighShelfHertz,
            },
            EffectParameterDescriptor {
                name: "high_shelf_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqHighShelfGain,
            },
            EffectParameterDescriptor {
                name: "output_gain_tenth_db",
                min: -240,
                max: 240,
                neutral: 0,
                uniform: EffectUniform::ParametricEqOutputGain,
            },
        ],
    },
    EffectDescriptor {
        name: "audio_gate",
        parameters: &[
            AUDIO_BYPASS_DESCRIPTOR,
            EffectParameterDescriptor {
                name: "threshold_tenth_db",
                min: -600,
                max: 0,
                neutral: -600,
                uniform: EffectUniform::GateThreshold,
            },
            EffectParameterDescriptor {
                name: "ratio_hundredths",
                min: 100,
                max: 2_000,
                neutral: 100,
                uniform: EffectUniform::GateRatio,
            },
            EffectParameterDescriptor {
                name: "range_tenth_db",
                min: 0,
                max: 800,
                neutral: 0,
                uniform: EffectUniform::GateRange,
            },
            EffectParameterDescriptor {
                name: "attack_milliseconds",
                min: 1,
                max: 1_000,
                neutral: 1,
                uniform: EffectUniform::GateAttack,
            },
            EffectParameterDescriptor {
                name: "hold_milliseconds",
                min: 0,
                max: 1_000,
                neutral: 10,
                uniform: EffectUniform::GateHold,
            },
            EffectParameterDescriptor {
                name: "release_milliseconds",
                min: 10,
                max: 5_000,
                neutral: 100,
                uniform: EffectUniform::GateRelease,
            },
        ],
    },
    // AU2 §2.1: lookahead limiter with an inter-sample peak detector.
    EffectDescriptor {
        name: "audio_true_peak_limiter",
        parameters: &[
            AUDIO_BYPASS_DESCRIPTOR,
            EffectParameterDescriptor {
                name: "ceiling_tenth_db",
                min: -120,
                max: 0,
                neutral: 0,
                uniform: EffectUniform::TruePeakCeiling,
            },
            EffectParameterDescriptor {
                name: AUDIO_LOOKAHEAD_PARAMETER,
                min: 1,
                max: 10,
                neutral: 5,
                uniform: EffectUniform::TruePeakLookahead,
            },
            EffectParameterDescriptor {
                name: "release_milliseconds",
                min: 1,
                max: 1_000,
                neutral: 50,
                uniform: EffectUniform::TruePeakRelease,
            },
            EffectParameterDescriptor {
                name: "true_peak",
                min: 0,
                max: 1,
                neutral: 1,
                uniform: EffectUniform::TruePeakDetector,
            },
        ],
    },
    EffectDescriptor {
        name: "audio_denoise",
        parameters: &AUDIO_DENOISE_PARAMETERS,
    },
    EffectDescriptor {
        name: "audio_hum_removal",
        parameters: &[
            AUDIO_BYPASS_DESCRIPTOR,
            EffectParameterDescriptor {
                name: "fundamental_hertz",
                min: 50,
                max: 60,
                neutral: 50,
                uniform: EffectUniform::HumFundamental,
            },
            EffectParameterDescriptor {
                name: "harmonic_count",
                min: 1,
                max: 10,
                neutral: 1,
                uniform: EffectUniform::HumHarmonicCount,
            },
            EffectParameterDescriptor {
                name: "depth_tenth_db",
                min: -600,
                max: 0,
                neutral: 0,
                uniform: EffectUniform::HumDepth,
            },
            EffectParameterDescriptor {
                name: "notch_q_hundredths",
                min: 100,
                max: 1_800,
                neutral: 1_200,
                uniform: EffectUniform::HumNotchQ,
            },
        ],
    },
    EffectDescriptor {
        name: "audio_declick",
        parameters: &[
            AUDIO_BYPASS_DESCRIPTOR,
            EffectParameterDescriptor {
                name: "max_click_milliseconds",
                min: 0,
                max: 1,
                neutral: 0,
                uniform: EffectUniform::DeclickMaxClick,
            },
            EffectParameterDescriptor {
                name: "detector_threshold_tenth_db",
                min: 60,
                max: 400,
                neutral: 240,
                uniform: EffectUniform::DeclickThreshold,
            },
            EffectParameterDescriptor {
                name: AUDIO_LOOKAHEAD_PARAMETER,
                min: 3,
                max: 3,
                neutral: 3,
                uniform: EffectUniform::DeclickLookahead,
            },
        ],
    },
    EffectDescriptor {
        name: crate::shape::SHAPE_EFFECT,
        parameters: crate::shape::SHAPE_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::PARTICLE_EFFECT,
        parameters: crate::particles::PARTICLE_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::MODEL_EFFECT,
        parameters: crate::model_look::MODEL_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::MODEL_FLOOR_EFFECT,
        parameters: crate::model_look::MODEL_FLOOR_PARAMETERS,
    },
    EffectDescriptor {
        name: crate::MODEL_SHUTTER_EFFECT,
        parameters: crate::model_look::MODEL_SHUTTER_PARAMETERS,
    },
];

/// The managed colour node kinds, in CC4 §3.2 stage order.
///
/// These five effect names form one ordered node stack executed in
/// `clip.effects` vector order. Within a stage there is no fixed inter-kind
/// precedence (CC3 §3.1); *across* stages the vector order must be
/// non-decreasing in stage rank, which [`color_stage_order_violation`]
/// enforces.
///
/// CC4 grew this list from the three CC3 correction kinds to five by adding
/// `technical_lut` at the front and `creative_look` at the back, so the array
/// order is the stage order rather than the historical CC3 order.
pub const MANAGED_COLOR_NODE_NAMES: [&str; 5] = [
    "technical_lut",
    "primary_correction",
    "color_wheels",
    "color_curves",
    "creative_look",
];

/// Whether an effect name is a managed colour-correction node (CC3 §3.1).
///
/// Managed nodes are inside the CC1 conformance claim, so they must never be
/// reported through [`effect_compatibility_stage`] as a legacy or LUT stage.
#[must_use]
pub fn is_managed_color_node(name: &str) -> bool {
    MANAGED_COLOR_NODE_NAMES.contains(&name)
}

/// One kind of managed colour node in the ordered CC1/CC3 stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorNodeKind {
    /// The CC4 technical input transform: a LUT that normalizes the source.
    TechnicalLut,
    /// The CC1 managed SDR primary correction.
    Primary,
    /// The CC3 ASC CDL slope/offset/power wheels.
    Wheels,
    /// The CC3 master/red/green/blue curves.
    Curves,
    /// The CC4 creative look: a LUT applied after every correction.
    CreativeLook,
}

impl ColorNodeKind {
    /// Every node kind, in [`MANAGED_COLOR_NODE_NAMES`] (stage) order.
    pub const ALL: [Self; 5] = [
        Self::TechnicalLut,
        Self::Primary,
        Self::Wheels,
        Self::Curves,
        Self::CreativeLook,
    ];

    /// The canonical effect name for this node kind.
    #[must_use]
    pub const fn effect_name(self) -> &'static str {
        match self {
            Self::TechnicalLut => "technical_lut",
            Self::Primary => "primary_correction",
            Self::Wheels => "color_wheels",
            Self::Curves => "color_curves",
            Self::CreativeLook => "creative_look",
        }
    }

    /// Classify a registered effect name.
    #[must_use]
    pub fn from_effect_name(name: &str) -> Option<Self> {
        match name {
            "technical_lut" => Some(Self::TechnicalLut),
            "primary_correction" => Some(Self::Primary),
            "color_wheels" => Some(Self::Wheels),
            "color_curves" => Some(Self::Curves),
            "creative_look" => Some(Self::CreativeLook),
            _ => None,
        }
    }

    /// The node-kind tag written into the ordered grade storage buffer
    /// (CC3 §3.2, CC4 §4.2): `1` primary, `2` wheels, `3` curves,
    /// `4` technical LUT, `5` creative look.
    #[must_use]
    pub const fn storage_buffer_tag(self) -> u32 {
        match self {
            Self::Primary => 1,
            Self::Wheels => 2,
            Self::Curves => 3,
            Self::TechnicalLut => 4,
            Self::CreativeLook => 5,
        }
    }

    /// The ordering stage this kind occupies (CC4 §3.1, §3.2).
    #[must_use]
    pub const fn stage(self) -> ColorStage {
        match self {
            Self::TechnicalLut => ColorStage::Input,
            Self::Primary | Self::Wheels | Self::Curves => ColorStage::Correction,
            Self::CreativeLook => ColorStage::Look,
        }
    }

    /// The stable manifest/inspector role token for this kind (CC4 §3.1):
    /// `technical`, `correction`, or `creative`.
    #[must_use]
    pub const fn role(self) -> &'static str {
        match self {
            Self::TechnicalLut => "technical",
            Self::Primary | Self::Wheels | Self::Curves => "correction",
            Self::CreativeLook => "creative",
        }
    }

    /// Whether this kind evaluates a project LUT asset.
    #[must_use]
    pub const fn is_lut(self) -> bool {
        matches!(self, Self::TechnicalLut | Self::CreativeLook)
    }

    /// Whether this kind may carry a CC5 matte (CC5 §2.1).
    ///
    /// Every kind but `technical_lut`: a technical input transform normalizes
    /// the *whole* source, and a partially applied source normalization is not
    /// a meaningful state — the same argument that pins its
    /// `mix_basis_points`. Its descriptor therefore carries no `matte_*`
    /// parameter at all, so naming one is the ordinary
    /// [`crate::OpError::UnknownEffectParam`] rejection.
    #[must_use]
    pub const fn supports_matte(self) -> bool {
        !matches!(self, Self::TechnicalLut)
    }

    /// The descriptor parameter table for a LUT node kind (CC4 §5).
    const fn lut_parameters(self) -> Option<&'static [EffectParameterDescriptor; 4]> {
        match self {
            Self::TechnicalLut => Some(&TECHNICAL_LUT_PARAMETERS),
            Self::CreativeLook => Some(&CREATIVE_LOOK_PARAMETERS),
            Self::Primary | Self::Wheels | Self::Curves => None,
        }
    }
}

/// Where one managed colour node sits in the CC4 §3.2 stage order.
///
/// The subsequence of managed nodes in `clip.effects` must have non-decreasing
/// stage rank. A vector order that contradicts it is *rejected*, never
/// silently reordered, so the stored order stays the execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ColorStage {
    /// Input transforms: `technical_lut`.
    Input = 0,
    /// Corrections: `primary_correction`, `color_wheels`, `color_curves`.
    Correction = 1,
    /// Creative looks: `creative_look`.
    Look = 2,
}

impl ColorStage {
    /// Every stage, in ascending rank order.
    pub const ALL: [Self; 3] = [Self::Input, Self::Correction, Self::Look];

    /// The stage rank compared by the CC4 §3.2 ordering rule.
    #[must_use]
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// Stable manifest/inspector token: `input`, `correction`, or `look`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Correction => "correction",
            Self::Look => "look",
        }
    }
}

/// Whether an effect name is one of the two CC4 LUT node kinds.
#[must_use]
pub fn is_lut_color_node(name: &str) -> bool {
    ColorNodeKind::from_effect_name(name).is_some_and(ColorNodeKind::is_lut)
}

/// Why a managed colour node is the exact identity for a rendered frame.
///
/// Reported verbatim by manifests and the inspector as `bypassed` or `neutral`
/// (CC3 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorNodeInactiveReason {
    /// The evaluated `bypass` control is `>= 1`.
    Bypassed,
    /// Every stored control equals its descriptor neutral, or every curve is
    /// structurally identity, or a LUT node's evaluated mix is zero.
    Neutral,
    /// A LUT node's evaluated `lut_asset_id` is `0` (CC4 §3.6).
    ///
    /// Unreachable in a valid document: `validate_document` requires every
    /// referenced id to exist. The state exists so a resolved node can never
    /// index a missing asset.
    Unbound,
    /// An enabled matte resolves to `m = 0` at every pixel (CC5 §2.6): its
    /// `matte_mix_basis_points` is `0`, or an empty matte is inverted.
    ///
    /// The node is the exact identity, so it is not written to the grade
    /// buffer and is skipped by the CPU reference: a zero-mix matte is
    /// losslessly identical to removing the node, bit for bit.
    MatteExcluded,
}

impl ColorNodeInactiveReason {
    /// Stable manifest/inspector token for the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bypassed => "bypassed",
            Self::Neutral => "neutral",
            Self::Unbound => "unbound",
            Self::MatteExcluded => "matte_excluded",
        }
    }
}

/// The four values of one `color_wheels` control family (CC3 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorWheelControlSet {
    pub master: i64,
    pub red: i64,
    pub green: i64,
    pub blue: i64,
}

impl ColorWheelControlSet {
    /// Every channel at one value.
    #[must_use]
    pub const fn uniform(value: i64) -> Self {
        Self {
            master: value,
            red: value,
            green: value,
            blue: value,
        }
    }

    /// One channel's stored integer.
    #[must_use]
    pub const fn channel(self, channel: ColorWheelChannel) -> i64 {
        match channel {
            ColorWheelChannel::Master => self.master,
            ColorWheelChannel::Red => self.red,
            ColorWheelChannel::Green => self.green,
            ColorWheelChannel::Blue => self.blue,
        }
    }
}

/// Every `color_wheels` control resolved to its stored integer (CC3 §4.1).
///
/// Callers pass a *keyframe-evaluated* effect ([`Effect::evaluated_at`]); this
/// type performs no automation evaluation of its own. Omitted parameters
/// resolve to their descriptor neutrals, so a node created with only the
/// controls a colourist touched behaves exactly like a fully populated one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorWheelsParams {
    /// `lift_*_basis_points`, added before the power step.
    pub lift_basis_points: ColorWheelControlSet,
    /// `gamma_*_thousandths`, the power exponent.
    pub gamma_thousandths: ColorWheelControlSet,
    /// `gain_*_thousandths`, the slope.
    pub gain_thousandths: ColorWheelControlSet,
    /// The stored `bypass` token, `0` or `1`.
    pub bypass_token: i64,
}

impl ColorWheelsParams {
    /// The all-neutral node, which is the exact identity.
    pub const NEUTRAL: Self = Self {
        lift_basis_points: ColorWheelControlSet::uniform(0),
        gamma_thousandths: ColorWheelControlSet::uniform(COLOR_WHEEL_UNITY_THOUSANDTHS),
        gain_thousandths: ColorWheelControlSet::uniform(COLOR_WHEEL_UNITY_THOUSANDTHS),
        bypass_token: 0,
    };

    /// Resolve a keyframe-evaluated `color_wheels` effect.
    ///
    /// An absent or non-integer parameter resolves to its neutral, and a value
    /// outside the descriptor range is clamped into it, so a rendered frame
    /// can never fail. Neither case can be reached through the edit path,
    /// which rejects both atomically.
    #[must_use]
    pub fn from_effect(effect: &Effect) -> Self {
        let control = |control: ColorWheelControl, channel: ColorWheelChannel| {
            let name = control.parameter_name(channel);
            let (min, max, neutral) = control.bounds();
            stored_integer(effect, name, neutral).clamp(min, max)
        };
        let set = |family: ColorWheelControl| ColorWheelControlSet {
            master: control(family, ColorWheelChannel::Master),
            red: control(family, ColorWheelChannel::Red),
            green: control(family, ColorWheelChannel::Green),
            blue: control(family, ColorWheelChannel::Blue),
        };
        Self {
            lift_basis_points: set(ColorWheelControl::Lift),
            gamma_thousandths: set(ColorWheelControl::Gamma),
            gain_thousandths: set(ColorWheelControl::Gain),
            bypass_token: stored_integer(effect, COLOR_NODE_BYPASS_PARAMETER, 0).clamp(0, 1),
        }
    }

    /// One control's stored integer.
    #[must_use]
    pub const fn control(self, control: ColorWheelControl, channel: ColorWheelChannel) -> i64 {
        match control {
            ColorWheelControl::Lift => self.lift_basis_points.channel(channel),
            ColorWheelControl::Gamma => self.gamma_thousandths.channel(channel),
            ColorWheelControl::Gain => self.gain_thousandths.channel(channel),
        }
    }

    /// Whether all twelve controls equal their descriptor neutrals (CC3 §3.3).
    ///
    /// Neutrality is tested on the stored integers, never on floats, so the
    /// identity gate is bit-identical rather than tolerance-bounded.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.lift_basis_points == Self::NEUTRAL.lift_basis_points
            && self.gamma_thousandths == Self::NEUTRAL.gamma_thousandths
            && self.gain_thousandths == Self::NEUTRAL.gain_thousandths
    }

    /// Whether the evaluated `bypass` control is `>= 1`.
    #[must_use]
    pub const fn bypass(&self) -> bool {
        self.bypass_token >= 1
    }

    /// Why this node is the identity for the evaluated frame, if it is.
    #[must_use]
    pub fn inactive_reason(&self) -> Option<ColorNodeInactiveReason> {
        if self.bypass() {
            Some(ColorNodeInactiveReason::Bypassed)
        } else if self.is_neutral() {
            Some(ColorNodeInactiveReason::Neutral)
        } else {
            None
        }
    }

    /// Whether the renderer must evaluate this node.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.inactive_reason().is_none()
    }
}

/// One curve's resolved point list in curve basis points (CC3 §2.3, §3.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurvePoints {
    /// The active points, always at least two and strictly increasing in `x`.
    pub points: Vec<(i32, i32)>,
    /// The `{curve}_point_count` the node declared before truncation.
    pub declared_point_count: usize,
    /// Whether §3.4 truncation dropped points whose `x` was not strictly
    /// increasing after keyframe evaluation.
    pub truncated: bool,
}

impl CurvePoints {
    /// The structural identity curve, `(0, 0)` and `(10000, 10000)`.
    #[must_use]
    pub fn identity() -> Self {
        Self {
            points: vec![
                (0, 0),
                (
                    COLOR_CURVE_WHITE_BASIS_POINTS,
                    COLOR_CURVE_WHITE_BASIS_POINTS,
                ),
            ],
            declared_point_count: COLOR_CURVE_MIN_POINTS,
            truncated: false,
        }
    }

    /// Resolve one curve of a keyframe-evaluated `color_curves` effect.
    ///
    /// Points at index `>= point_count` are ignored, including their
    /// deliberately colliding neutral `(10000, 10000)`. The active prefix is
    /// then truncated to its longest strictly-increasing-`x` run (CC3 §3.4);
    /// a run shorter than two points resolves to the identity curve. No
    /// clamping, no reordering, and no error: rendering a legal document must
    /// never fail.
    #[must_use]
    pub fn from_effect(effect: &Effect, curve: ColorCurveChannel) -> Self {
        let declared = usize::try_from(
            stored_integer(
                effect,
                curve.point_count_parameter(),
                COLOR_CURVE_MIN_POINTS_I64,
            )
            .clamp(COLOR_CURVE_MIN_POINTS_I64, COLOR_CURVE_MAX_POINTS_I64),
        )
        .unwrap_or(COLOR_CURVE_MIN_POINTS);
        let mut points = Vec::with_capacity(declared);
        for index in 0..declared {
            let (Some(x_name), Some(y_name)) = (curve.x_parameter(index), curve.y_parameter(index))
            else {
                break;
            };
            let neutral = point_coordinate_neutral(index);
            let x = stored_integer(effect, x_name, neutral);
            let y = stored_integer(effect, y_name, neutral);
            points.push((clamp_coordinate(x), clamp_coordinate(y)));
        }
        let prefix = strictly_increasing_prefix(&points);
        if prefix < COLOR_CURVE_MIN_POINTS {
            return Self {
                truncated: true,
                declared_point_count: declared,
                ..Self::identity()
            };
        }
        let truncated = prefix < points.len();
        points.truncate(prefix);
        Self {
            points,
            declared_point_count: declared,
            truncated,
        }
    }

    /// Whether this curve is *structurally* identity: exactly two points,
    /// `(0, 0)` and `(10000, 10000)` (CC3 §2.3).
    ///
    /// Only structural identity triggers the §3.3 bit-identity short-circuit.
    /// A collinear 16-point curve is mathematically identity but is still
    /// evaluated.
    #[must_use]
    pub fn is_structural_identity(&self) -> bool {
        self.points.as_slice()
            == [
                (0, 0),
                (
                    COLOR_CURVE_WHITE_BASIS_POINTS,
                    COLOR_CURVE_WHITE_BASIS_POINTS,
                ),
            ]
    }
}

/// Every curve of a `color_curves` node resolved for one rendered frame.
///
/// Callers pass a *keyframe-evaluated* effect ([`Effect::evaluated_at`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCurves {
    pub master: CurvePoints,
    pub red: CurvePoints,
    pub green: CurvePoints,
    pub blue: CurvePoints,
    /// The stored `bypass` token, `0` or `1`.
    pub bypass_token: i64,
}

impl ResolvedCurves {
    /// Resolve all four curves of a keyframe-evaluated `color_curves` effect.
    #[must_use]
    pub fn from_effect(effect: &Effect) -> Self {
        Self {
            master: CurvePoints::from_effect(effect, ColorCurveChannel::Master),
            red: CurvePoints::from_effect(effect, ColorCurveChannel::Red),
            green: CurvePoints::from_effect(effect, ColorCurveChannel::Green),
            blue: CurvePoints::from_effect(effect, ColorCurveChannel::Blue),
            bypass_token: stored_integer(effect, COLOR_NODE_BYPASS_PARAMETER, 0).clamp(0, 1),
        }
    }

    /// One resolved curve.
    #[must_use]
    pub const fn curve(&self, curve: ColorCurveChannel) -> &CurvePoints {
        match curve {
            ColorCurveChannel::Master => &self.master,
            ColorCurveChannel::Red => &self.red,
            ColorCurveChannel::Green => &self.green,
            ColorCurveChannel::Blue => &self.blue,
        }
    }

    /// Whether all four curves are structurally identity (CC3 §3.3).
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        ColorCurveChannel::ALL
            .into_iter()
            .all(|curve| self.curve(curve).is_structural_identity())
    }

    /// Whether the evaluated `bypass` control is `>= 1`.
    #[must_use]
    pub const fn bypass(&self) -> bool {
        self.bypass_token >= 1
    }

    /// The curves the §3.4 truncation rule shortened, in `ALL` order.
    #[must_use]
    pub fn truncated_curves(&self) -> Vec<ColorCurveChannel> {
        ColorCurveChannel::ALL
            .into_iter()
            .filter(|curve| self.curve(*curve).truncated)
            .collect()
    }

    /// Whether any curve was truncated by automation (CC3 §3.4).
    #[must_use]
    pub fn truncated(&self) -> bool {
        ColorCurveChannel::ALL
            .into_iter()
            .any(|curve| self.curve(curve).truncated)
    }

    /// Why this node is the identity for the evaluated frame, if it is.
    #[must_use]
    pub fn inactive_reason(&self) -> Option<ColorNodeInactiveReason> {
        if self.bypass() {
            Some(ColorNodeInactiveReason::Bypassed)
        } else if self.is_neutral() {
            Some(ColorNodeInactiveReason::Neutral)
        } else {
            None
        }
    }

    /// Whether the renderer must evaluate this node.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.inactive_reason().is_none()
    }
}

/// Classify one effect as a managed colour node.
///
/// Returns `None` for every other effect, including the legacy display-coded
/// controls and the post-primary LUT stages.
#[must_use]
pub fn classify_color_node(effect: &Effect) -> Option<ColorNodeKind> {
    ColorNodeKind::from_effect_name(&effect.name)
}

/// Why a managed colour node is inactive for one rendered frame, if it is.
///
/// The caller passes a *keyframe-evaluated* effect ([`Effect::evaluated_at`]);
/// CC3 §3.3 resolves keyframes first, then tests inactivity on the stored
/// integers. `primary_correction` has neither a `bypass` control nor a CC1
/// neutral short-circuit, so it is reported active unless CC5 §2.6's matte
/// rule excludes it, and its CC1 rendering is unchanged.
#[must_use]
pub fn color_node_inactive_reason(effect: &Effect) -> Option<ColorNodeInactiveReason> {
    let kind = classify_color_node(effect)?;
    let reason = match kind {
        ColorNodeKind::Primary => None,
        ColorNodeKind::Wheels => ColorWheelsParams::from_effect(effect).inactive_reason(),
        ColorNodeKind::Curves => ResolvedCurves::from_effect(effect).inactive_reason(),
        ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => {
            LutNodeParams::from_effect(effect).inactive_reason()
        }
    };
    if reason.is_some() {
        return reason;
    }
    if kind.supports_matte() && MatteParams::from_effect(effect).node_excluded_by_matte() {
        return Some(ColorNodeInactiveReason::MatteExcluded);
    }
    None
}

/// The managed colour nodes a renderer must evaluate, with their positions in
/// `clip.effects`.
///
/// The caller passes *keyframe-evaluated* effects; inactive nodes (CC3 §3.3)
/// are omitted because an inactive node is the exact identity and must not be
/// written to the GPU buffer or evaluated by the CPU reference. The returned
/// indices are positions in the caller's slice, so the ordered stack keeps its
/// serialized order with no reordering, flattening, or merging.
#[must_use]
pub fn active_color_nodes(effects: &[Effect]) -> Vec<(usize, ColorNodeKind)> {
    effects
        .iter()
        .enumerate()
        .filter_map(|(index, effect)| {
            let kind = classify_color_node(effect)?;
            color_node_inactive_reason(effect)
                .is_none()
                .then_some((index, kind))
        })
        .collect()
}

/// How many managed colour nodes one effect stack carries (CC3 §3.1).
///
/// Counts every managed node, active or not: a bypassed node keeps its place
/// in `clip.effects` and still occupies one of the sixteen slots.
#[must_use]
pub fn managed_color_node_count(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| is_managed_color_node(&effect.name))
        .count()
}

/// How many LUT nodes one effect stack carries (CC4 §3.1).
///
/// Counts `technical_lut` and `creative_look` together, active or not: a
/// bypassed LUT node keeps its place in `clip.effects` and still counts
/// against [`LUT_NODE_LIMIT_PER_LAYER`].
#[must_use]
pub fn lut_node_count(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| is_lut_color_node(&effect.name))
        .count()
}

/// Every `technical_lut` / `creative_look` control resolved to its stored
/// integer (CC4 §5).
///
/// Callers pass a *keyframe-evaluated* effect ([`Effect::evaluated_at`]); this
/// type performs no automation evaluation of its own. Omitted parameters
/// resolve to their descriptor neutrals and out-of-range values are clamped
/// defensively, so a rendered frame can never fail — neither case is reachable
/// through the edit path, which rejects both atomically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LutNodeParams {
    /// The referenced project asset. [`LutAssetId`]`(0)` is *unbound*, which
    /// makes the node inactive.
    pub lut_asset_id: LutAssetId,
    /// Look strength in basis points, `0..=10000`. Always `10000` on a
    /// `technical_lut`, whose descriptor pins it.
    pub mix_basis_points: i64,
    /// `0` display709, `1` linear, `2` grade709 (CC4 §3.4).
    pub input_encoding_token: i64,
    /// The stored `bypass` token, `0` or `1`.
    pub bypass_token: i64,
}

impl LutNodeParams {
    /// Resolve a keyframe-evaluated LUT node.
    ///
    /// The bounds come from the node's own descriptor table, so a
    /// `technical_lut` always resolves full strength while a `creative_look`
    /// keeps its authored mix. An effect that is not a LUT node resolves
    /// against the `creative_look` table and is reported unbound.
    #[must_use]
    pub fn from_effect(effect: &Effect) -> Self {
        let parameters = ColorNodeKind::from_effect_name(&effect.name)
            .and_then(ColorNodeKind::lut_parameters)
            .unwrap_or(&CREATIVE_LOOK_PARAMETERS);
        let resolve = |index: usize| {
            let descriptor = parameters[index];
            stored_integer(effect, descriptor.name, descriptor.neutral)
                .clamp(descriptor.min, descriptor.max)
        };
        let asset_id = resolve(LUT_ASSET_ID_INDEX);
        Self {
            lut_asset_id: LutAssetId(u64::try_from(asset_id).unwrap_or_default()),
            mix_basis_points: resolve(LUT_MIX_INDEX),
            input_encoding_token: resolve(LUT_INPUT_ENCODING_INDEX),
            bypass_token: resolve(LUT_BYPASS_INDEX),
        }
    }

    /// Whether the evaluated `bypass` control is `>= 1`.
    #[must_use]
    pub const fn bypass(&self) -> bool {
        self.bypass_token >= 1
    }

    /// Whether the node references no asset (CC4 §3.3).
    #[must_use]
    pub const fn is_unbound(&self) -> bool {
        self.lut_asset_id.0 == 0
    }

    /// Why this node is the identity for the evaluated frame, if it is
    /// (CC4 §3.6).
    ///
    /// Tested on the stored integers, never on floats, so bypass, `mix = 0`,
    /// and an unbound reference are losslessly identical to removing the node.
    #[must_use]
    pub const fn inactive_reason(&self) -> Option<ColorNodeInactiveReason> {
        if self.bypass() {
            Some(ColorNodeInactiveReason::Bypassed)
        } else if self.mix_basis_points == 0 {
            Some(ColorNodeInactiveReason::Neutral)
        } else if self.is_unbound() {
            Some(ColorNodeInactiveReason::Unbound)
        } else {
            None
        }
    }

    /// Whether the renderer must evaluate this node.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.inactive_reason().is_none()
    }

    /// The evaluated mix as a linear-light blend factor in `0.0..=1.0`.
    ///
    /// `0..=10000` is exactly representable in `f32`, so the conversion is
    /// exact and the endpoints are precisely `0.0` and `1.0`.
    #[must_use]
    pub fn mix(&self) -> f32 {
        let clamped = self.mix_basis_points.clamp(0, LUT_MIX_BASIS_POINTS_MAX);
        f32::from(u16::try_from(clamped).unwrap_or_default()) / 10_000.0
    }
}

/// Whether a LUT node could be evaluated on *any* frame of its clip
/// (CC4 §3.6, §6).
///
/// [`LutNodeParams::is_active`] answers the question for one already-resolved
/// frame. Export preflight and availability reporting ask a different
/// question: a node whose `bypass` or `mix_basis_points` is keyframed is the
/// identity on some frames and a real look on others, so an asset it
/// references still has to be there.
///
/// The answer is deliberately conservative — it over-approximates activity by
/// testing each control's candidate values independently, including the static
/// fallback even when the control is automated. A node is reported inactive
/// only when *no* stored value of `bypass`, `mix_basis_points`, or
/// `lut_asset_id` could make it evaluate, which is exactly the case where
/// removing the node is provably lossless.
#[must_use]
pub fn lut_node_may_be_active(effect: &Effect) -> bool {
    let Some(parameters) =
        ColorNodeKind::from_effect_name(&effect.name).and_then(ColorNodeKind::lut_parameters)
    else {
        return false;
    };
    let candidates = |index: usize| {
        let descriptor = parameters[index];
        let mut values = vec![stored_integer(effect, descriptor.name, descriptor.neutral)];
        if let Some(curve) = effect.keyframes.get(descriptor.name) {
            values.extend(curve.keyframes.iter().map(|keyframe| keyframe.value));
        }
        values
            .into_iter()
            .map(|value| value.clamp(descriptor.min, descriptor.max))
            .collect::<Vec<_>>()
    };
    candidates(LUT_BYPASS_INDEX)
        .iter()
        .any(|bypass| *bypass < 1)
        && candidates(LUT_MIX_INDEX).iter().any(|mix| *mix != 0)
        && candidates(LUT_ASSET_ID_INDEX)
            .iter()
            .any(|lut_asset_id| *lut_asset_id != 0)
}

/// The first place a managed colour node appears before an earlier stage
/// (CC4 §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorStageOrderViolation {
    /// Position of the offending node in the caller's effect slice.
    pub index: usize,
    /// The offending node.
    pub effect: EffectId,
    /// The offending node's kind.
    pub kind: ColorNodeKind,
    /// The offending node's stage.
    pub color_stage: ColorStage,
    /// Position of the managed node immediately before it.
    pub previous_index: usize,
    /// The managed node immediately before it.
    pub previous_effect: EffectId,
    /// That node's kind.
    pub previous_kind: ColorNodeKind,
    /// That node's stage, whose rank is greater than `color_stage`'s.
    pub previous_color_stage: ColorStage,
}

/// The first CC4 §3.2 stage-order violation in one effect stack, if any.
///
/// Only the managed colour nodes form the constrained subsequence; crops,
/// masks, keys, reframes, and the legacy LUT stages are unconstrained and keep
/// their positions. A `None` result means the stack's managed subsequence has
/// non-decreasing stage rank, which every pre-CC4 project satisfies trivially
/// because all of its nodes are corrections.
#[must_use]
pub fn color_stage_order_violation(effects: &[Effect]) -> Option<ColorStageOrderViolation> {
    color_stage_order_violation_over(effects.iter().enumerate().filter_map(|(index, effect)| {
        classify_color_node(effect).map(|kind| (index, effect.id, kind))
    }))
}

/// The CC4 §3.2 scan over an already-classified managed-node subsequence.
///
/// The edit path uses this to test the vector an insertion or conversion
/// *would* produce without cloning any effect, so both the operation
/// precondition and the document invariant are the same rule.
pub(crate) fn color_stage_order_violation_over<I>(nodes: I) -> Option<ColorStageOrderViolation>
where
    I: IntoIterator<Item = (usize, EffectId, ColorNodeKind)>,
{
    let mut previous: Option<(usize, EffectId, ColorNodeKind)> = None;
    for (index, effect, kind) in nodes {
        if let Some((previous_index, previous_effect, previous_kind)) = previous
            && kind.stage().rank() < previous_kind.stage().rank()
        {
            return Some(ColorStageOrderViolation {
                index,
                effect,
                kind,
                color_stage: kind.stage(),
                previous_index,
                previous_effect,
                previous_kind,
                previous_color_stage: previous_kind.stage(),
            });
        }
        previous = Some((index, effect, kind));
    }
    None
}

/// The first violation of the strictly-increasing `x` rule (CC3 §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorCurveOrderViolation {
    /// The curve that violates the rule.
    pub curve: ColorCurveChannel,
    /// The index of the offending point inside the active prefix.
    pub index: usize,
    /// The previous point's `x`.
    pub previous_x: i64,
    /// The offending point's `x`.
    pub x: i64,
}

/// The first strictly-increasing-`x` violation in a `color_curves` node's
/// *stored static* parameters, if any (CC3 §2.3).
///
/// Keyframes are deliberately ignored: `AddEffect` and `SetEffectParam`
/// validate static values, while resolved curves that still cross after
/// keyframe evaluation are handled by the §3.4 truncation rule instead of
/// failing a render. Points at index `>= point_count` are not examined, so
/// their colliding neutrals are legal.
#[must_use]
pub fn color_curve_order_violation(effect: &Effect) -> Option<ColorCurveOrderViolation> {
    if ColorNodeKind::from_effect_name(&effect.name) != Some(ColorNodeKind::Curves) {
        return None;
    }
    ColorCurveChannel::ALL
        .into_iter()
        .find_map(|curve| curve_order_violation(effect, curve))
}

fn curve_order_violation(
    effect: &Effect,
    curve: ColorCurveChannel,
) -> Option<ColorCurveOrderViolation> {
    let declared = stored_integer(
        effect,
        curve.point_count_parameter(),
        COLOR_CURVE_MIN_POINTS_I64,
    )
    .clamp(COLOR_CURVE_MIN_POINTS_I64, COLOR_CURVE_MAX_POINTS_I64);
    let declared = usize::try_from(declared).unwrap_or(COLOR_CURVE_MIN_POINTS);
    let mut previous_x = None;
    for index in 0..declared {
        let Some(x_name) = curve.x_parameter(index) else {
            break;
        };
        let x = stored_integer(effect, x_name, point_coordinate_neutral(index));
        if let Some(previous_x) = previous_x
            && x <= previous_x
        {
            return Some(ColorCurveOrderViolation {
                curve,
                index,
                previous_x,
                x,
            });
        }
        previous_x = Some(x);
    }
    None
}

/// The descriptor neutral of point `index`: `0` for point 0, else `10000`.
///
/// The deliberate collision at `(10000, 10000)` for every later point is what
/// lets an omitted point resolve to a legal neutral (CC3 §4.2).
const fn point_coordinate_neutral(index: usize) -> i64 {
    if index == 0 {
        0
    } else {
        COLOR_CURVE_WHITE_BASIS_POINTS as i64
    }
}

/// Read one stored integer parameter, falling back to its neutral.
///
/// Automation is *not* consulted: callers pass an already-evaluated effect.
fn stored_integer(effect: &Effect, name: &str, neutral: i64) -> i64 {
    match effect.parameters.get(name) {
        Some(ParamValue::Integer(value)) => *value,
        Some(ParamValue::Boolean(_) | ParamValue::Text(_)) | None => neutral,
    }
}

fn clamp_coordinate(value: i64) -> i32 {
    let clamped = value.clamp(COLOR_CURVE_COORDINATE_MIN, COLOR_CURVE_COORDINATE_MAX);
    i32::try_from(clamped).unwrap_or(COLOR_CURVE_WHITE_BASIS_POINTS)
}

/// Length of the longest prefix whose `x` coordinates strictly increase.
fn strictly_increasing_prefix(points: &[(i32, i32)]) -> usize {
    let mut prefix = 0;
    for (index, point) in points.iter().enumerate() {
        if index > 0 && point.0 <= points[index - 1].0 {
            break;
        }
        prefix = index + 1;
    }
    prefix
}

/// Built-in effects whose historical compositor semantics operate in the
/// display-coded compatibility path rather than the managed CC1 working
/// space. They remain loadable for old projects, but must be surfaced as
/// legacy colour semantics and are not offered for new insertion.
pub const LEGACY_DISPLAY_EFFECT_NAMES: &[&str] = &["brightness", "contrast", "saturation"];

/// Built-in LUT effects that execute after the managed primary correction.
/// They remain supported compatibility stages, but are outside the CC1
/// managed-primary conformance claim and must be reported as such.
pub const POST_PRIMARY_LUT_EFFECT_NAMES: &[&str] = &["look_lut", "cube_lut"];

/// Colour compatibility stage occupied by an effect outside the CC1 managed
/// primary correction.
///
/// Only colour-transform stages are classified here. Alpha/keying operations
/// such as `chroma_key` produce coverage rather than a display-coded colour
/// transform: they are outside colour compatibility staging entirely, are
/// compatible with the managed working space, and therefore return `None`
/// from [`effect_compatibility_stage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectCompatibilityStage {
    /// Historical display-coded controls retained for project compatibility.
    LegacyDisplayCoded,
    /// Built-in looks and imported `.cube` LUTs applied after the primary.
    PostPrimaryLut,
}

impl EffectCompatibilityStage {
    /// Stable QA/delivery issue code for the compatibility stage.
    #[must_use]
    pub const fn issue_code(self) -> &'static str {
        match self {
            Self::LegacyDisplayCoded => "legacy_colour_semantics",
            Self::PostPrimaryLut => "legacy_lut_stage",
        }
    }

    /// Human-facing inspector warning for the compatibility stage.
    #[must_use]
    pub const fn inspector_warning(self) -> &'static str {
        match self {
            Self::LegacyDisplayCoded => {
                "Legacy display semantics · compatibility path; not managed SDR primary"
            }
            Self::PostPrimaryLut => {
                "Post-primary compatibility LUT · outside managed SDR conformance"
            }
        }
    }
}

/// Whether an effect name is one of the eleven bus-only audio nodes.
///
/// AU2 §2.1 grew the list from five to eight with `audio_parametric_eq`,
/// `audio_gate`, and `audio_true_peak_limiter`; AU5 §2.1 grew it to eleven with
/// the three repair nodes. `audio_eq` and `audio_limiter` stay registered,
/// valid, and processed.
#[must_use]
pub fn is_audio_effect(name: &str) -> bool {
    matches!(
        name,
        "audio_gain"
            | "audio_eq"
            | "audio_compressor"
            | "audio_ducking"
            | "audio_limiter"
            | "audio_parametric_eq"
            | "audio_gate"
            | "audio_true_peak_limiter"
            | "audio_denoise"
            | "audio_hum_removal"
            | "audio_declick"
    )
}

/// AU5 §4.4 rule 84: whether an audio node runs a gain computer and therefore
/// publishes a gain-reduction slot.
///
/// Hoisted into core because it existed twice — byte-identically — in
/// `kinewright-media`'s `audio.rs`, driving `gain_reduction_keys`, and in the
/// app's `mixer_pane_ui.rs`, driving `reduction_bar`. Had AU5 changed only the
/// app copy the bar would have had no data, and only the media copy the data
/// would have had no bar. `audio_denoise` joins the four AU2 nodes: its
/// per-block minimum bin gain is a reduction figure of exactly the kind the
/// existing bar draws. Hum removal and de-click are not gain computers and get
/// no bar.
#[must_use]
pub fn has_gain_computer(effect: &str) -> bool {
    matches!(
        effect,
        "audio_compressor"
            | "audio_ducking"
            | "audio_gate"
            | "audio_true_peak_limiter"
            | "audio_denoise"
    )
}

/// AU5 §2.1 rule 7: whether a parameter name is one of `audio_denoise`'s 31
/// learned noise-floor rows.
///
/// The single definition read by [`is_static_audio_parameter`], the agent's
/// `effect_documentation` and `render_effects`, and the app's
/// `insert_audio_effect` and `card_body`, so "which rows are the profile"
/// cannot drift between five files. It answers on the *name* alone; pair it
/// with the effect name where the effect matters, as
/// [`is_static_audio_parameter`] does.
#[must_use]
pub fn is_noise_profile_parameter(name: &str) -> bool {
    name.starts_with("profile_band") && name.ends_with("_tenth_db")
}

/// AU2 §2.2, restated by AU5 §2.2 rule 9: a static parameter takes no
/// keyframe; the runtime reads static parameters at construction and
/// **re-derives** them on every `parameter_epoch` bump, except those in
/// `node_structure`, which force a rebuild instead.
///
/// True for exactly five pairs' worth of names plus one block:
/// `("audio_compressor" | "audio_true_peak_limiter" | "audio_denoise" |
/// "audio_declick", "lookahead_milliseconds")`, which set the node's
/// signal-path delay and so fix the whole graph's latency;
/// `("audio_compressor", "rms_window_milliseconds")`, whose detector window is
/// allocated once at construction (AU2 §0 E16); and every one of
/// `audio_denoise`'s 31 [`is_noise_profile_parameter`] rows, which are
/// re-derived on an epoch bump so a `Learn` is audible without a re-cue
/// (AU5 §3.2 rule 41). `audio_declick`'s `max_click_milliseconds` is
/// deliberately absent (AU5 §2.2 rule 11): it is a threshold, not an
/// allocation.
///
/// `validate_audio_bus` rejects any curve on all of them, with two distinct
/// reasons — only the lookahead rows are latency — and the runtime reads them
/// with [`Effect::static_integer_parameter`].
#[must_use]
pub fn is_static_audio_parameter(effect: &str, parameter: &str) -> bool {
    match parameter {
        AUDIO_LOOKAHEAD_PARAMETER => {
            matches!(
                effect,
                "audio_compressor" | "audio_true_peak_limiter" | "audio_denoise" | "audio_declick"
            )
        }
        AUDIO_RMS_WINDOW_PARAMETER => effect == "audio_compressor",
        p if is_noise_profile_parameter(p) => effect == "audio_denoise",
        _ => false,
    }
}

/// Whether an effect is a legacy display-coded colour effect.
#[must_use]
pub fn is_legacy_display_effect(name: &str) -> bool {
    effect_compatibility_stage(name) == Some(EffectCompatibilityStage::LegacyDisplayCoded)
}

/// Classify colour effects that remain supported outside the CC1 managed
/// primary correction.
///
/// [`LEGACY_DISPLAY_EFFECT_NAMES`] and [`POST_PRIMARY_LUT_EFFECT_NAMES`] are
/// the single source of truth so QA, delivery conformance, the inspector, and
/// the compositor cannot drift apart. Effects that are absent from both lists
/// (including alpha-only operations such as `chroma_key`) are managed-path
/// compatible and are not reported as compatibility stages.
#[must_use]
pub fn effect_compatibility_stage(name: &str) -> Option<EffectCompatibilityStage> {
    if LEGACY_DISPLAY_EFFECT_NAMES.contains(&name) {
        return Some(EffectCompatibilityStage::LegacyDisplayCoded);
    }
    if POST_PRIMARY_LUT_EFFECT_NAMES.contains(&name) {
        return Some(EffectCompatibilityStage::PostPrimaryLut);
    }
    None
}

#[must_use]
pub fn effect_descriptor(name: &str) -> Option<EffectDescriptor> {
    EFFECT_DESCRIPTORS
        .iter()
        .copied()
        .find(|descriptor| descriptor.name == name)
}

/// MO1 R10: the canonical scale-to-frame bake for still import.
///
/// Every layer is a full-frame quad with the source stretched to fill, so a
/// still fits by shrinking the non-limiting axis. With `r = (img_w × frame_h)
/// ÷ (img_h × frame_w)` as an exact rational, the fitted totals must stand in
/// ratio `r` (X limiting) or `1/r` (Y limiting) while neither total exceeds
/// the whole frame; the uniform master stays 100 for Ken Burns to ramp.
/// Returns `(scale_x_percent, scale_y_percent, scale_fine_hundredths)`.
///
/// Erratum MR20: the design text's "limiting coarse 100 + fine remainder" is
/// unrepresentable — R2's shared fine multiplies BOTH axes, so limiting-coarse
/// 100 with fine ≠ 10000 overflows the limiting axis by `fine/10000` (up to
/// 2×) and skews the displayed aspect by the same factor. The bake instead
/// reduces the fit ratio to lowest terms `P/Q` and scales it to the smallest
/// limiting coarse ≥ 100 (`P×t`, `Q×t`, both ≤ 400 by construction), with fine
/// `floor(1e6 / limiting)`: the displayed aspect is then EXACT (the fine
/// cancels in the ratio) and the fill is inside by less than a coarse unit.
/// Reduced ratios with `P > 400` — the common case for near-miss photo
/// aspects — fall back to the best rational with the limiting coarse in
/// `100..=400` and the other axis in `1..=400` (N4 G7). The old
/// limiting-400-plus-rounded-other fallback is gone: its error grew as
/// `r/800` (0.185% at 3:1), not the ≤ 0.125% claimed here before. The
/// `floor(400/r)` denominator alone witnesses relative error under
/// `1/(2×floor(400/r)×r)` — under 0.25% for `r ≤ 400`, under 0.13% for
/// ordinary `r ≤ 2` — and the search keeps the best of all 400
/// denominators, so photo ratios land far inside the bound (typically
/// ~0.001 px); past 400:1 the coarse range itself pins the bake at 400:1.
///
/// Integer math throughout (`u128` intermediates — `u32` dimensions cannot
/// overflow it). Degenerate (zero) dimensions bake neutral rather than
/// panicking.
#[must_use]
pub fn scale_to_frame_fit(image: (u32, u32), frame: (u32, u32)) -> (i64, i64, i64) {
    const NEUTRAL: (i64, i64, i64) = (100, 100, 10_000);
    let (img_w, img_h) = image;
    let (frame_w, frame_h) = frame;
    if img_w == 0 || img_h == 0 || frame_w == 0 || frame_h == 0 {
        return NEUTRAL;
    }
    // `r = (img_w × frame_h) / (img_h × frame_w)`; the larger cross product
    // names the limiting axis, and the reduced ratio is the exact fit.
    let wide = u128::from(img_w) * u128::from(frame_h);
    let tall = u128::from(img_h) * u128::from(frame_w);
    if wide == tall {
        return NEUTRAL;
    }
    let x_limiting = wide > tall;
    let (numerator, denominator) = if x_limiting {
        (wide, tall)
    } else {
        (tall, wide)
    };
    let divisor = gcd_u128(numerator, denominator);
    let (p, q) = (numerator / divisor, denominator / divisor);
    // Smallest `t` with the limiting coarse ≥ 100, unless the ratio itself
    // already exceeds the coarse range (past 400:1 — the fallback below).
    let (limiting, other, fine) = if p <= 400 {
        let t = ceil_div_u128(100, p);
        let limiting = p.saturating_mul(t);
        let other = q.saturating_mul(t);
        // Floor keeps the fill inside (`limiting × fine ≤ 1e6`); the margin
        // is under one coarse unit.
        (limiting, other, 1_000_000 / limiting)
    } else {
        // Best rational `h/k ~= P/Q` with `h` in the limiting window and
        // `k` in the coarse range; the fine floors the fill inside exactly
        // as on the reduced-ratio path.
        let (limiting, other) = best_fit_rational(p, q);
        (limiting, other, 1_000_000 / limiting)
    };
    // `limiting ≤ 400`, `other ≤ 400`, `fine ≤ 10000` by construction; the
    // `as` casts are exact.
    #[allow(clippy::cast_possible_truncation)]
    let (limiting, other, fine) = (limiting as i64, other as i64, fine as i64);
    if x_limiting {
        (limiting, other, fine)
    } else {
        (other, limiting, fine)
    }
}

/// Best rational approximation of `P/Q` (which exceeds 1) with the
/// numerator in the limiting window `100..=400` and the denominator in
/// `1..=400`, minimizing relative aspect error with exact integer
/// cross-multiplication. Every denominator contributes its rounded
/// numerator plus neighbours (ties) and both window edges (rounding
/// outside the window), so the search sees each denominator's
/// constrained optimum — the kept minimum is the rectangle's best.
/// Ties prefer the finer limiting coarse, then the smaller denominator.
/// Products stay far below `u128` (`P`, `Q` fit `u64`: `u32` cross
/// products, reduced).
fn best_fit_rational(p: u128, q: u128) -> (u128, u128) {
    let mut best = (100_u128, 1_u128);
    let mut best_error = (best.0.saturating_mul(q)).abs_diff(best.1.saturating_mul(p));
    for denominator in 1..=400_u128 {
        // `round(denominator × P / Q)`, half up.
        let rounded = denominator
            .saturating_mul(p)
            .saturating_mul(2)
            .saturating_add(q)
            / q.saturating_mul(2).max(1);
        for numerator in [
            rounded.saturating_sub(1),
            rounded,
            rounded.saturating_add(1),
            100,
            400,
        ] {
            if !(100..=400).contains(&numerator) {
                continue;
            }
            // Relative error orders as `|hQ - kP| / k` (`P` is fixed):
            // cross-multiply against the incumbent.
            let error = numerator
                .saturating_mul(q)
                .abs_diff(denominator.saturating_mul(p));
            let challenger = error.saturating_mul(best.1);
            let incumbent = best_error.saturating_mul(denominator);
            let takes_over = challenger < incumbent
                || (challenger == incumbent
                    && (numerator > best.0 || (numerator == best.0 && denominator < best.1)));
            if takes_over {
                best = (numerator, denominator);
                best_error = error;
            }
        }
    }
    best
}

/// Greatest common divisor, Euclid — the R10 ratio reduction.
fn gcd_u128(mut left: u128, mut right: u128) -> u128 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left.max(1)
}

/// Ceiling division for positive operands.
fn ceil_div_u128(numerator: u128, denominator: u128) -> u128 {
    numerator.saturating_add(denominator.saturating_sub(1)) / denominator.max(1)
}

#[cfg(test)]
mod tests {
    use super::{EffectUniform, effect_descriptor};

    /// MO1 R1: the completed `transform` descriptor — three legacy rows plus
    /// eight new ones, each with its exact range, neutral, and uniform.
    #[test]
    fn transform_descriptor_carries_eleven_completed_rows() {
        let descriptor = effect_descriptor("transform").expect("transform is registered");
        let rows: Vec<(&str, i64, i64, i64, EffectUniform)> = descriptor
            .parameters
            .iter()
            .map(|row| (row.name, row.min, row.max, row.neutral, row.uniform))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("scale_percent", 1, 400, 100, EffectUniform::Scale),
                ("x_percent", -100, 100, 0, EffectUniform::OffsetX),
                ("y_percent", -100, 100, 0, EffectUniform::OffsetY),
                ("scale_x_percent", 1, 400, 100, EffectUniform::ScaleX),
                ("scale_y_percent", 1, 400, 100, EffectUniform::ScaleY),
                (
                    "rotation_centidegrees",
                    -36_000,
                    36_000,
                    0,
                    EffectUniform::Rotation,
                ),
                (
                    "anchor_x_basis_points",
                    0,
                    10_000,
                    5_000,
                    EffectUniform::AnchorX,
                ),
                (
                    "anchor_y_basis_points",
                    0,
                    10_000,
                    5_000,
                    EffectUniform::AnchorY,
                ),
                (
                    "x_basis_points",
                    -10_000,
                    10_000,
                    0,
                    EffectUniform::OffsetXBasisPoints,
                ),
                (
                    "y_basis_points",
                    -10_000,
                    10_000,
                    0,
                    EffectUniform::OffsetYBasisPoints,
                ),
                (
                    "scale_fine_hundredths",
                    100,
                    40_000,
                    10_000,
                    EffectUniform::ScaleFine,
                ),
            ]
        );
    }

    /// MO1 R1 canonical-writer rule at the descriptor level: whole-percent
    /// params step visibly (1% ≈ 19 px at 1080p), so a move holds the coarse
    /// param constant and ramps the fine one — fractions live in fine. This
    /// pins the rule's preconditions: fine granularity is exactly 100x the
    /// coarse step on every axis, neutrals are identity on both lanes, and a
    /// canonical push-in (master constant, fine ramped) is expressible.
    #[test]
    fn transform_canonical_form_holds_coarse_and_ramps_fine() {
        let descriptor = effect_descriptor("transform").expect("transform is registered");
        let row = |name: &str| descriptor.parameter(name).expect("row exists");
        // Fine is 100x the coarse step: 1 coarse percent spans 100 fine units
        // on position (basis points) and scale (hundredths of a percent).
        for (coarse, fine) in [
            ("x_percent", "x_basis_points"),
            ("y_percent", "y_basis_points"),
        ] {
            let coarse_span = row(coarse).max - row(coarse).min;
            let fine_span = row(fine).max - row(fine).min;
            assert_eq!(fine_span, coarse_span * 100, "{coarse}/{fine} fineness");
        }
        let master_span = row("scale_percent").max - row("scale_percent").min;
        let fine_span = row("scale_fine_hundredths").max - row("scale_fine_hundredths").min;
        assert_eq!(fine_span, master_span * 100, "scale fineness");
        // Neutrals are identity on both lanes: additive lanes neutralise to
        // 0, multiplicative lanes to their unit (100 / 10000).
        assert_eq!(
            (row("x_percent").neutral, row("x_basis_points").neutral),
            (0, 0)
        );
        assert_eq!(
            (row("y_percent").neutral, row("y_basis_points").neutral),
            (0, 0)
        );
        assert_eq!(
            (
                row("scale_percent").neutral,
                row("scale_x_percent").neutral,
                row("scale_y_percent").neutral,
                row("scale_fine_hundredths").neutral,
            ),
            (100, 100, 100, 10_000)
        );
        // A canonical push-in 100.00% → 100.50% holds the master at 100 and
        // ramps fine 10000 → 10050: every value inside its descriptor range.
        for value in [100, 100, 100] {
            assert!((row("scale_percent").min..=row("scale_percent").max).contains(&value));
        }
        for value in [10_000, 10_025, 10_050] {
            assert!(
                (row("scale_fine_hundredths").min..=row("scale_fine_hundredths").max)
                    .contains(&value)
            );
        }
        // A canonical 20% → 20.5% pan holds coarse at 20 and ramps fine 0 → 50.
        assert!((row("x_percent").min..=row("x_percent").max).contains(&20));
        for value in [0, 25, 50] {
            assert!((row("x_basis_points").min..=row("x_basis_points").max).contains(&value));
        }
    }

    /// MO1 R10: reduced-ratio bakes — the fitted totals stand in the exact
    /// fit ratio, the fine cancels out of it, and the fill stays inside.
    #[test]
    fn scale_to_frame_fit_bakes_exact_ratios() {
        use super::scale_to_frame_fit;

        assert_eq!(
            scale_to_frame_fit((100, 100), (100, 100)),
            (100, 100, 10_000)
        );
        assert_eq!(
            scale_to_frame_fit((1920, 1080), (1920, 1080)),
            (100, 100, 10_000)
        );
        // Relatively wider image: X limiting, Y halved exactly.
        assert_eq!(scale_to_frame_fit((100, 50), (100, 100)), (100, 50, 10_000));
        // Relatively taller image: Y limiting, X halved exactly.
        assert_eq!(scale_to_frame_fit((50, 100), (100, 100)), (50, 100, 10_000));
        // 16:9 still in a square frame: 16/9 × 7 = 112/63, fine
        // floor(1e6/112) = 8928; totals (0.999936, 0.562464), ratio exact.
        assert_eq!(
            scale_to_frame_fit((1920, 1080), (100, 100)),
            (112, 63, 8_928)
        );
        // Same ratio, portrait: X takes the fraction.
        assert_eq!(
            scale_to_frame_fit((1080, 1920), (100, 100)),
            (63, 112, 8_928)
        );
        // Tiny 4:3 still in an HD frame: relatively taller, so Y limits.
        assert_eq!(scale_to_frame_fit((4, 3), (1920, 1080)), (75, 100, 10_000));
        // Degenerate dimensions bake neutral instead of panicking.
        assert_eq!(scale_to_frame_fit((0, 10), (100, 100)), (100, 100, 10_000));
        assert_eq!(scale_to_frame_fit((10, 10), (100, 0)), (100, 100, 10_000));
    }

    /// MO1 R10: displayed aspect equals image aspect (exactly on the reduced-
    /// ratio path, within 0.5% on the past-400:1 fallback) and the fitted
    /// quad stays inside the frame — integer cross-multiplication, no float
    /// anywhere near the assertion.
    #[test]
    fn scale_to_frame_fit_preserves_aspect_and_fits_inside() {
        use super::scale_to_frame_fit;

        for (image, frame) in [
            ((1920, 1080), (1080, 1920)),
            ((1080, 1920), (1920, 1080)),
            ((4000, 3000), (1920, 1080)),
            ((3000, 4000), (1920, 1080)),
            ((7, 5), (1920, 1080)),
            ((5, 7), (320, 180)),
            ((8192, 4320), (1280, 720)),
            ((1000, 999), (100, 100)),
        ] {
            let (cx, cy, fine) = scale_to_frame_fit(image, frame);
            // Every baked value inside its descriptor range.
            assert!((1..=400).contains(&cx), "{image:?} in {frame:?}");
            assert!((1..=400).contains(&cy), "{image:?} in {frame:?}");
            assert!((100..=40_000).contains(&fine), "{image:?} in {frame:?}");
            let (cx, cy, fine) = (
                u32::try_from(cx).expect("baked coarse is positive"),
                u32::try_from(cy).expect("baked coarse is positive"),
                u32::try_from(fine).expect("baked fine is positive"),
            );
            // Folded totals as exact rationals over 1e6 (master stays 100).
            let total_x = u128::from(cx) * u128::from(fine);
            let total_y = u128::from(cy) * u128::from(fine);
            // Fit inside: neither total exceeds the whole frame.
            assert!(total_x <= 1_000_000, "{image:?} in {frame:?}");
            assert!(total_y <= 1_000_000, "{image:?} in {frame:?}");
            // Displayed aspect (frame_w × total_x) : (frame_h × total_y)
            // equals image aspect: exactly on the reduced-ratio path (the
            // cross products are integers, no rounding involved), within the
            // 400-coarse rounding on the past-400:1 fallback.
            let displayed = u128::from(frame.0) * total_x * u128::from(image.1);
            let expected = u128::from(image.0) * u128::from(frame.1) * total_y;
            let diff = displayed.abs_diff(expected);
            assert!(
                diff * 200 <= expected,
                "{image:?} in {frame:?}: displayed aspect drifts more than 0.5%"
            );
        }
    }

    /// MO1 R10: ratios past 400:1 fall back to limiting 400 + fine 2500
    /// (exact fill) with the other axis rounded — the ratio clamps at 400:1
    /// rather than leaving the descriptor range.
    #[test]
    fn scale_to_frame_fit_clamps_unrepresentable_panoramas() {
        use super::scale_to_frame_fit;

        assert_eq!(scale_to_frame_fit((10_000, 1), (1, 1)), (400, 1, 2_500));
        assert_eq!(scale_to_frame_fit((20_000, 1), (1, 1)), (400, 1, 2_500));
        assert_eq!(scale_to_frame_fit((1, 20_000), (1, 1)), (1, 400, 2_500));
        // Just past the boundary the rounding still tracks the ratio.
        assert_eq!(scale_to_frame_fit((401, 400), (1, 1)), (400, 399, 2_500));
    }

    /// MO1 N4 G7: the past-400:1 fallback is the best rational with both
    /// terms in the coarse range — not limiting-400-plus-rounded-other,
    /// whose error grows as r/800 (0.185% here, past the documented
    /// 0.125%). 2096/693 resolves to 369/122 (0.002%). This is also the
    /// R2 S4 remedy: S4's `→ 132` targeted the pre-G7 fallback this pin
    /// replaces, and the optimality test kills its extremum mutant.
    #[test]
    fn scale_to_frame_fit_falls_back_to_best_rational() {
        use super::scale_to_frame_fit;

        assert_eq!(scale_to_frame_fit((77, 131), (320, 180)), (122, 369, 2_710));
    }

    /// MO1 N4 G7: the fallback bake attains the minimum relative aspect
    /// error over the whole feasible rectangle (independent f64
    /// brute-force oracle), breaking ties toward the finer limiting
    /// coarse, and stays inside the documented bound.
    #[test]
    fn scale_to_frame_fit_fallback_is_optimal_in_range() {
        use super::scale_to_frame_fit;

        for (image, frame) in [
            ((77, 131), (320, 180)),
            ((6000, 3376), (1920, 1080)),
            ((10_000, 1), (1, 1)),
            ((401, 400), (1, 1)),
            ((1000, 999), (100, 100)),
        ] {
            let (cx, cy, fine) = scale_to_frame_fit(image, frame);
            let ratio = f64::from(image.0 * frame.1) / f64::from(image.1 * frame.0);
            let (limiting, other) = if cx >= cy { (cx, cy) } else { (cy, cx) };
            assert!((100..=400).contains(&limiting), "{image:?} in {frame:?}");
            assert!((1..=400).contains(&other), "{image:?} in {frame:?}");
            assert_eq!(fine, 1_000_000 / limiting, "{image:?} in {frame:?}");
            let limiting = i32::try_from(limiting).expect("coarse fits i32");
            let other = i32::try_from(other).expect("coarse fits i32");
            let baked = f64::from(limiting) / f64::from(other);
            // The fit ratio is >= 1 with the limiting axis on top.
            let target = ratio.max(1.0 / ratio);
            let error = (baked - target).abs() / target;
            let mut best = f64::INFINITY;
            for k in 1..=400_i32 {
                for h in 100..=400_i32 {
                    let candidate = (f64::from(h) / f64::from(k) - target).abs() / target;
                    if candidate < best {
                        best = candidate;
                    }
                }
            }
            assert!(
                error <= best + 1e-12,
                "{image:?} in {frame:?}: bake error {error} above oracle {best}"
            );
            if target <= 400.0 {
                // Documented bound: the floor(400/r) witness alone gives
                // 1/(2*floor(400/r)*r); 0.26% covers r <= 400 with margin.
                assert!(error < 0.002_6, "{image:?} in {frame:?}: {error}");
            } else {
                // Past 400:1 the coarse range pins the bake at 400:1.
                assert_eq!((limiting, other), (400, 1), "{image:?} in {frame:?}");
            }
        }
    }
}
