use std::ops::Range;
use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, FontRef, PxScale, PxScaleFont, ScaleFont, VariableFont};
use serde::{Deserialize, Serialize};

use unicode_segmentation::UnicodeSegmentation;

use crate::text_move::{LETTER_SPACING_MAX, LETTER_SPACING_MIN, Lettering};
use crate::title_drawing::place_line;
use crate::{AutomationCurve, ParamValue, TimeCode};

const INTER_BYTES: &[u8] = include_bytes!("../../kinewright-app/assets/fonts/Inter-Variable.ttf");
const REFERENCE_SHORT_EDGE: u32 = 1_080;
const TITLE_SAFE_MARGIN_PERCENT: u32 = 8;
const CAPTION_MOTION_SCALE_PERCENT: i32 = 110;
const CAPTION_MOTION_Y_PERCENT: i32 = 15;
const MINIMUM_FONT_PIXELS: u32 = 8;
const TITLE_MAX_CHARACTERS: usize = 512;

/// The most words a title can hold, one per two characters. As a
/// `words_revealed` value it means every word.
pub const TITLE_MAX_WORDS: u16 = 256;

/// One half-open pixel rectangle in a rendered title frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitlePixelBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl TitlePixelBounds {
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        other.left >= self.left
            && other.top >= self.top
            && other.right <= self.right
            && other.bottom <= self.bottom
    }

    /// The rectangle with this many pixels more on every side.
    #[must_use]
    pub const fn grown(self, by: i32) -> Self {
        Self {
            left: self.left.saturating_sub(by),
            top: self.top.saturating_sub(by),
            right: self.right.saturating_add(by),
            bottom: self.bottom.saturating_add(by),
        }
    }

    /// What two rectangles share, if they share a pixel.
    #[must_use]
    pub fn shared(self, other: Self) -> Option<Self> {
        let part = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (part.left < part.right && part.top < part.bottom).then_some(part)
    }

    /// The smallest rectangle around both.
    #[must_use]
    pub fn joined(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// Deterministic delivery-aware title composition shared by QA and rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleLayout {
    pub lines: Vec<String>,
    pub font_pixels: u32,
    pub line_height_pixels: u32,
    pub safe_bounds: TitlePixelBounds,
    pub text_bounds: TitlePixelBounds,
    pub visual_bounds: TitlePixelBounds,
}

/// Stable title font-size tokens. Pixel sizes are interpreted by the media
/// renderer relative to a 1080-line frame so preview and export retain the
/// same composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleFontSizeDescriptor {
    pub token: u8,
    pub name: &'static str,
    pub pixels_at_1080p: u16,
    pub bold: bool,
}

/// Stable title color tokens resolved from the Cut Room design system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleColorDescriptor {
    pub token: u8,
    pub name: &'static str,
    pub rgba: [u8; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleParameterKind {
    Text { maximum_characters: usize },
    Integer { min: i64, max: i64 },
    Boolean,
    Position,
    Alignment,
    CaptionPreset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleParameterDescriptor {
    pub name: &'static str,
    pub kind: TitleParameterKind,
}

pub const TITLE_FONT_SIZES: &[TitleFontSizeDescriptor] = &[
    TitleFontSizeDescriptor {
        token: 0,
        name: "Small",
        pixels_at_1080p: 40,
        bold: false,
    },
    TitleFontSizeDescriptor {
        token: 1,
        name: "Standard",
        pixels_at_1080p: 64,
        bold: false,
    },
    TitleFontSizeDescriptor {
        token: 2,
        name: "Display",
        pixels_at_1080p: 96,
        bold: false,
    },
    TitleFontSizeDescriptor {
        token: 3,
        name: "Bold",
        pixels_at_1080p: 64,
        bold: true,
    },
    TitleFontSizeDescriptor {
        token: 4,
        name: "Bold display",
        pixels_at_1080p: 96,
        bold: true,
    },
    TitleFontSizeDescriptor {
        token: 5,
        name: "Bold headline",
        pixels_at_1080p: 144,
        bold: true,
    },
    TitleFontSizeDescriptor {
        token: 6,
        name: "Bold statistic",
        pixels_at_1080p: 280,
        bold: true,
    },
];

pub const TITLE_COLORS: &[TitleColorDescriptor] = &[
    TitleColorDescriptor {
        token: 0,
        name: "Primary",
        rgba: [0xE6, 0xEC, 0xF2, 0xFF],
    },
    TitleColorDescriptor {
        token: 1,
        name: "Secondary",
        rgba: [0xA5, 0xAF, 0xBB, 0xFF],
    },
    TitleColorDescriptor {
        token: 2,
        name: "Accent",
        rgba: [0x42, 0xC7, 0xC9, 0xFF],
    },
];

pub const TITLE_PARAMETER_DESCRIPTORS: &[TitleParameterDescriptor] = &[
    TitleParameterDescriptor {
        name: "text",
        kind: TitleParameterKind::Text {
            maximum_characters: TITLE_MAX_CHARACTERS,
        },
    },
    TitleParameterDescriptor {
        name: "font_size_token",
        kind: TitleParameterKind::Integer { min: 0, max: 6 },
    },
    TitleParameterDescriptor {
        name: "color_token",
        kind: TitleParameterKind::Integer { min: 0, max: 2 },
    },
    TitleParameterDescriptor {
        name: "position",
        kind: TitleParameterKind::Position,
    },
    TitleParameterDescriptor {
        name: "alignment",
        kind: TitleParameterKind::Alignment,
    },
    TitleParameterDescriptor {
        name: "caption_preset",
        kind: TitleParameterKind::CaptionPreset,
    },
    TitleParameterDescriptor {
        name: "background_scrim",
        kind: TitleParameterKind::Boolean,
    },
    TitleParameterDescriptor {
        name: "fade_in_frames",
        kind: TitleParameterKind::Integer {
            min: 0,
            max: i64::MAX,
        },
    },
    TitleParameterDescriptor {
        name: "fade_out_frames",
        kind: TitleParameterKind::Integer {
            min: 0,
            max: i64::MAX,
        },
    },
    TitleParameterDescriptor {
        name: "words_revealed",
        kind: TitleParameterKind::Integer {
            min: 0,
            max: TITLE_MAX_WORDS as i64,
        },
    },
    TitleParameterDescriptor {
        name: "letter_spacing",
        kind: TitleParameterKind::Integer {
            min: LETTER_SPACING_MIN,
            max: LETTER_SPACING_MAX,
        },
    },
];

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum TitlePosition {
    LowerThird,
    #[default]
    Center,
    Top,
}

impl TitlePosition {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LowerThird => "lower_third",
            Self::Center => "center",
            Self::Top => "top",
        }
    }
}

impl std::str::FromStr for TitlePosition {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "lower_third" => Ok(Self::LowerThird),
            "center" => Ok(Self::Center),
            "top" => Ok(Self::Top),
            _ => Err(()),
        }
    }
}

/// Where a title's lines sit across the frame. Left and right hold the block,
/// scrim included, against that title-safe margin whatever the text says.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum TitleAlignment {
    Left,
    #[default]
    Center,
    Right,
}

impl TitleAlignment {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    #[allow(clippy::trivially_copy_pass_by_ref)]
    const fn is_center(&self) -> bool {
        matches!(self, Self::Center)
    }
}

impl std::str::FromStr for TitleAlignment {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "left" => Ok(Self::Left),
            "center" => Ok(Self::Center),
            "right" => Ok(Self::Right),
            _ => Err(()),
        }
    }
}

/// Stable, renderer-independent caption compositions. A preset resolves to
/// ordinary title fields, so preview and export share exactly the same result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum CaptionPreset {
    Clean,
    Social,
    Minimal,
}

impl CaptionPreset {
    pub const ALL: [Self; 3] = [Self::Clean, Self::Social, Self::Minimal];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Social => "social",
            Self::Minimal => "minimal",
        }
    }

    #[must_use]
    pub fn title(self, text: impl Into<String>) -> Title {
        let (font_size_token, color_token, position, background_scrim) = match self {
            Self::Clean => (0, 0, TitlePosition::LowerThird, true),
            Self::Social => (2, 0, TitlePosition::LowerThird, false),
            Self::Minimal => (0, 0, TitlePosition::LowerThird, false),
        };
        Title {
            text: text.into().into_boxed_str(),
            font_size_token,
            color_token,
            position,
            alignment: TitleAlignment::Center,
            background_scrim,
            fade_in_frames: TimeCode::ZERO,
            fade_out_frames: TimeCode::ZERO,
            caption_preset: Some(self),
            words_revealed: TITLE_MAX_WORDS,
            words_revealed_curve: None,
            lettering: None,
        }
    }
}

#[cfg(test)]
mod caption_preset_tests {
    use super::*;

    #[test]
    fn social_captions_default_away_from_centered_subjects() {
        let title = CaptionPreset::Social.title("Readable social caption");
        assert_eq!(title.position, TitlePosition::LowerThird);
        assert_eq!(title.color_token, 0);
        assert!(!title.background_scrim);
    }
}

impl std::str::FromStr for CaptionPreset {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "clean" => Ok(Self::Clean),
            "social" => Ok(Self::Social),
            "minimal" => Ok(Self::Minimal),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Title {
    pub text: Box<str>,
    pub font_size_token: u8,
    pub color_token: u8,
    pub position: TitlePosition,
    /// Which side the lines line up on. Left and right sit at the title-safe
    /// margin.
    #[serde(default, skip_serializing_if = "TitleAlignment::is_center")]
    #[schemars(default)]
    pub alignment: TitleAlignment,
    pub background_scrim: bool,
    pub fade_in_frames: TimeCode,
    pub fade_out_frames: TimeCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub caption_preset: Option<CaptionPreset>,
    /// How many words show, from the first. 0 hides them all and 256, the
    /// default, shows every word. Ignored while `words_revealed_curve` is set.
    #[serde(default = "all_words", skip_serializing_if = "is_all_words")]
    #[schemars(range(max = TITLE_MAX_WORDS), extend("default" = TITLE_MAX_WORDS))]
    pub words_revealed: u16,
    /// How many words show at each clip-local frame, 0..=256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub words_revealed_curve: Option<Box<AutomationCurve>>,
    /// Letter spacing, and how the text arrives and leaves one letter, word or
    /// line at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub lettering: Option<Box<Lettering>>,
}

const fn all_words() -> u16 {
    TITLE_MAX_WORDS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_all_words(words: &u16) -> bool {
    *words == TITLE_MAX_WORDS
}

/// What a cut divides between the two parts of a title. All the rest is the
/// same in both, and none of this moves the picture.
pub(crate) struct DividedByACut<'a> {
    pub(crate) lettering: &'a mut Option<Box<Lettering>>,
    pub(crate) fade_in_frames: &'a mut TimeCode,
    pub(crate) fade_out_frames: &'a mut TimeCode,
    pub(crate) words_revealed_curve: &'a mut Option<Box<AutomationCurve>>,
}

impl Title {
    /// The only fields of a title that a cut may change.
    pub(crate) fn divided_by_a_cut(&mut self) -> DividedByACut<'_> {
        DividedByACut {
            lettering: &mut self.lettering,
            fade_in_frames: &mut self.fade_in_frames,
            fade_out_frames: &mut self.fade_out_frames,
            words_revealed_curve: &mut self.words_revealed_curve,
        }
    }

    /// Whether the two could be parts of one title that was cut.
    pub(crate) fn is_alike_but_for_a_cut(&self, other: &Self) -> bool {
        self == other
            || self.text == other.text && {
                let [mut one, mut two] = [self, other].map(Self::clone);
                let (own, others) = (one.divided_by_a_cut(), two.divided_by_a_cut());
                let DividedByACut {
                    lettering,
                    fade_in_frames,
                    fade_out_frames,
                    words_revealed_curve,
                } = own;
                // A split can drop a move and rebase the spacing curve.
                // Any move present in both halves must still match.
                let [a, b] = [lettering.as_deref(), others.lettering.as_deref()];
                if a.map_or(0, |v| v.spacing) != b.map_or(0, |v| v.spacing) {
                    return false;
                }
                if let (Some(a), Some(b)) = (a, b)
                    && [a.entrance.zip(b.entrance), a.exit.zip(b.exit)]
                        .into_iter()
                        .flatten()
                        .any(|(left, right)| left != right)
                {
                    return false;
                }
                lettering.clone_from(others.lettering);
                *fade_in_frames = *others.fade_in_frames;
                *fade_out_frames = *others.fade_out_frames;
                words_revealed_curve.clone_from(others.words_revealed_curve);
                one == two
            }
    }

    /// How many words the text has. Words are separated by whitespace.
    #[must_use]
    pub fn word_count(&self) -> usize {
        self.text.split_whitespace().count()
    }

    /// How many words show at one clip-local frame, or [`TITLE_MAX_WORDS`]
    /// once every word does.
    #[must_use]
    pub fn words_shown_at(&self, at: TimeCode) -> u16 {
        let words = self
            .words_revealed_curve
            .as_deref()
            .and_then(|curve| curve.value_at(at))
            .map_or(self.words_revealed, |value| {
                u16::try_from(value.max(0)).unwrap_or(TITLE_MAX_WORDS)
            });
        if words < TITLE_MAX_WORDS && usize::from(words) < self.word_count() {
            words
        } else {
            TITLE_MAX_WORDS
        }
    }

    /// The title as it shows at one frame of a clip `duration` frames long.
    ///
    /// The result is a title for a clip of that one frame. Frames that look
    /// the same compare equal, and a frame where nothing is animated any more
    /// is the plain title.
    #[must_use]
    pub fn evaluated_at(&self, at: TimeCode, duration: TimeCode) -> Self {
        Self {
            text: self.text.clone(),
            words_revealed: self.words_shown_at(at),
            words_revealed_curve: None,
            lettering: self.lettering_at(at, duration),
            ..*self
        }
    }

    /// How many characters show, whitespace not counted, or `None` for all of
    /// them. Reads the fixed count, so evaluate a title with a curve first.
    ///
    /// Line wrapping only adds or drops whitespace, so this also counts along
    /// the lines of a [`TitleLayout`].
    #[must_use]
    pub fn revealed_characters(&self) -> Option<usize> {
        (self.words_revealed < TITLE_MAX_WORDS).then(|| {
            self.text
                .split_whitespace()
                .take(usize::from(self.words_revealed))
                .map(|word| word.chars().count())
                .sum()
        })
    }

    /// Replace the text and refit a finished reveal as in `SetTitleParam`.
    /// When a longer title needs more words, the highest keys rise to the new
    /// count. Shorter text needs no change because values past the last word
    /// show the whole title. The caller validates the text length.
    pub fn set_text(&mut self, text: String) {
        let before = i64::try_from(self.word_count().max(1)).unwrap_or(i64::MAX);
        self.text = text.into_boxed_str();
        let after = i64::try_from(self.word_count()).unwrap_or(i64::MAX);
        let Some(curve) = &mut self.words_revealed_curve else {
            return;
        };
        let highest = curve.keyframes.iter().map(|key| key.value).max();
        let Some(highest) = highest.filter(|value| (before..after).contains(value)) else {
            return;
        };
        for key in &mut curve.keyframes {
            if key.value == highest {
                key.value = after;
            }
        }
    }
}

impl Default for Title {
    fn default() -> Self {
        Self {
            text: "Title".into(),
            font_size_token: 1,
            color_token: 0,
            position: TitlePosition::Center,
            alignment: TitleAlignment::Center,
            background_scrim: true,
            fade_in_frames: TimeCode::ZERO,
            fade_out_frames: TimeCode::ZERO,
            caption_preset: None,
            words_revealed: TITLE_MAX_WORDS,
            words_revealed_curve: None,
            lettering: None,
        }
    }
}

#[must_use]
pub fn title_parameter_descriptor(name: &str) -> Option<TitleParameterDescriptor> {
    TITLE_PARAMETER_DESCRIPTORS
        .iter()
        .copied()
        .find(|descriptor| descriptor.name == name)
}

#[must_use]
pub fn title_font_size(token: u8) -> Option<TitleFontSizeDescriptor> {
    TITLE_FONT_SIZES
        .iter()
        .copied()
        .find(|descriptor| descriptor.token == token)
}

#[must_use]
pub fn title_color(token: u8) -> Option<TitleColorDescriptor> {
    TITLE_COLORS
        .iter()
        .copied()
        .find(|descriptor| descriptor.token == token)
}

/// Embedded title font bytes used by every `Kinewright` title renderer.
#[must_use]
pub const fn title_font_bytes() -> &'static [u8] {
    INTER_BYTES
}

/// The embedded font every `Kinewright` title renderer draws with. Bold is the
/// same font file at weight 700, in the wider optical size meant for large text.
///
/// # Panics
/// If the embedded font is damaged.
#[must_use]
pub fn title_font(bold: bool) -> &'static FontArc {
    static REGULAR: OnceLock<FontArc> = OnceLock::new();
    static BOLD: OnceLock<FontArc> = OnceLock::new();
    let font = || {
        FontRef::try_from_slice(INTER_BYTES)
            .expect("the embedded Inter font must remain a valid OpenType font")
    };
    if bold {
        BOLD.get_or_init(|| {
            let mut font = font();
            for (axis, value) in [(b"wght", 700.0), (b"opsz", 32.0)] {
                assert!(font.set_variation(axis, value), "Inter keeps its axes");
            }
            FontArc::from(font)
        })
    } else {
        REGULAR.get_or_init(|| FontArc::from(font()))
    }
}

/// Resolve wrapping, adaptive type size, and safe-area placement for a title.
///
/// Caption layouts reserve enough room for `Kinewright`'s largest built-in pop and
/// slide-up motion. Font tokens scale from the output's short edge, keeping a
/// vertical 1080x1920 delivery visually equivalent to a 1920x1080 delivery.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub fn title_layout(title: &Title, resolution: (u32, u32)) -> Option<TitleLayout> {
    let (width, height) = resolution;
    if width == 0 || height == 0 {
        return None;
    }
    let descriptor = title_font_size(title.font_size_token)?;
    let short_edge = width.min(height);
    let base_font_pixels = u32::from(descriptor.pixels_at_1080p)
        .saturating_mul(short_edge)
        .saturating_add(REFERENCE_SHORT_EDGE / 2)
        / REFERENCE_SHORT_EDGE;
    let base_font_pixels = base_font_pixels.max(MINIMUM_FONT_PIXELS);
    let font = title_font(descriptor.bold);
    let (tightest, widest) = title.letter_spacing_range();
    let safe_bounds = safe_bounds(resolution);
    let mut lines = Vec::new();
    let (layout_bounds, metrics) = if title.caption_preset.is_some() {
        (caption_motion_base_bounds(safe_bounds, resolution), None)
    } else {
        lines = title.text.split('\n').map(str::to_owned).collect();
        let metrics = (tightest >= 0).then(|| LineMetrics::measure(font, &lines, widest != 0));
        (safe_bounds, metrics)
    };

    for font_pixels in (MINIMUM_FONT_PIXELS..=base_font_pixels).rev() {
        let scale = PxScale::from(font_pixels as f32);
        let scaled = font.as_scaled(scale);
        let spacing = letter_spacing_pixels(widest, font_pixels);
        let tight = letter_spacing_pixels(tightest, font_pixels);
        let line_height = title_line_height(&scaled);
        let padding = |fraction: f32| (scale.x * fraction).ceil() as i32;
        let horizontal_padding = padding(if title.background_scrim { 0.55 } else { 0.08 });
        let vertical_padding = padding(if title.background_scrim { 0.28 } else { 0.08 });
        if title.caption_preset.is_some() {
            let maximum_line_width = layout_bounds
                .right
                .saturating_sub(layout_bounds.left)
                .saturating_sub(horizontal_padding.saturating_mul(2))
                .max(1) as f32;
            lines = wrap_title_text(&scaled, spacing, title, maximum_line_width);
        }
        let line_count = u32::try_from(lines.len().max(1)).unwrap_or(u32::MAX);
        let block_height = line_height.saturating_mul(line_count);
        let visual_height = i32::try_from(block_height)
            .unwrap_or(i32::MAX)
            .saturating_add(vertical_padding.saturating_mul(2));
        if visual_height > layout_bounds.bottom.saturating_sub(layout_bounds.top) {
            continue;
        }

        let block_width = if let Some(metrics) = &metrics {
            metrics.widest(scaled.h_scale_factor(), spacing)
        } else {
            lines
                .iter()
                .map(|line| widest_line(&scaled, line, spacing, tight))
                .fold(0.0_f32, f32::max)
        };
        let block_width_i32 = block_width.ceil() as i32;
        let block_height_i32 = i32::try_from(block_height).unwrap_or(i32::MAX);
        let desired_center_y = match title.position {
            TitlePosition::Top => height as f32 * 0.20,
            TitlePosition::Center => height as f32 * 0.50,
            TitlePosition::LowerThird => height as f32 * 0.72,
        };
        let minimum_top = layout_bounds.top.saturating_add(vertical_padding);
        let maximum_top = layout_bounds
            .bottom
            .saturating_sub(vertical_padding)
            .saturating_sub(block_height_i32);
        let text_top = (desired_center_y - block_height as f32 * 0.5)
            .round()
            .clamp(minimum_top as f32, maximum_top as f32) as i32;
        let text_left = text_left(title, width, block_width, layout_bounds, horizontal_padding);
        let text_bounds = TitlePixelBounds {
            left: text_left,
            top: text_top,
            right: text_left.saturating_add(block_width_i32),
            bottom: text_top.saturating_add(block_height_i32),
        };
        let visual_bounds = TitlePixelBounds {
            left: text_bounds.left.saturating_sub(horizontal_padding),
            top: text_bounds.top.saturating_sub(vertical_padding),
            right: text_bounds.right.saturating_add(horizontal_padding),
            bottom: text_bounds.bottom.saturating_add(vertical_padding),
        };
        if layout_bounds.contains(visual_bounds) {
            return Some(TitleLayout {
                lines,
                font_pixels,
                line_height_pixels: line_height,
                safe_bounds,
                text_bounds,
                visual_bounds,
            });
        }
    }
    None
}

/// Where a title's text starts. An aligned title's padded block touches that
/// side of `bounds`.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn text_left(
    title: &Title,
    width: u32,
    block_width: f32,
    bounds: TitlePixelBounds,
    padding: i32,
) -> i32 {
    match title.alignment {
        TitleAlignment::Left => bounds.left.saturating_add(padding),
        TitleAlignment::Center => ((width as f32 - block_width) * 0.5).floor() as i32,
        TitleAlignment::Right => bounds
            .right
            .saturating_sub(padding)
            .saturating_sub(block_width.ceil() as i32),
    }
}

fn safe_bounds(resolution: (u32, u32)) -> TitlePixelBounds {
    let (width, height) = resolution;
    let horizontal = width.saturating_mul(TITLE_SAFE_MARGIN_PERCENT) / 100;
    let vertical = height.saturating_mul(TITLE_SAFE_MARGIN_PERCENT) / 100;
    TitlePixelBounds {
        left: saturating_i32(i64::from(horizontal)),
        top: saturating_i32(i64::from(vertical)),
        right: saturating_i32(i64::from(width.saturating_sub(horizontal))),
        bottom: saturating_i32(i64::from(height.saturating_sub(vertical))),
    }
}

fn caption_motion_base_bounds(safe: TitlePixelBounds, resolution: (u32, u32)) -> TitlePixelBounds {
    let center_x = i64::from(resolution.0) / 2;
    let center_y = i64::from(resolution.1) / 2;
    let minimum_top = i64::from(safe.top).saturating_add(
        i64::from(resolution.1).saturating_mul(i64::from(CAPTION_MOTION_Y_PERCENT)) / 100,
    );
    let inverse = |value: i64, center: i64| {
        center.saturating_add(
            value
                .saturating_sub(center)
                .saturating_mul(100)
                .div_euclid(i64::from(CAPTION_MOTION_SCALE_PERCENT)),
        )
    };
    TitlePixelBounds {
        left: saturating_i32(inverse(i64::from(safe.left), center_x)),
        top: saturating_i32(inverse(minimum_top, center_y)),
        right: saturating_i32(inverse(i64::from(safe.right), center_x)),
        bottom: saturating_i32(inverse(i64::from(safe.bottom), center_y)),
    }
}

fn saturating_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(if value.is_negative() {
        i32::MIN
    } else {
        i32::MAX
    })
}

fn visit_unscaled_glyph_steps(font: &FontArc, text: &str, mut visit: impl FnMut(f32)) {
    let mut previous = None;
    for character in text.chars() {
        let id = font.glyph_id(character);
        if let Some(previous) = previous {
            visit(font.kern_unscaled(previous, id));
        }
        visit(font.h_advance_unscaled(id));
        previous = Some(id);
    }
}

fn grapheme_gap_count(text: &str, spaced: bool) -> usize {
    if spaced {
        letter_starts(text).skip(1).count()
    } else {
        0
    }
}

fn add_grapheme_gaps(mut width: f32, grapheme_gaps: usize, spacing: f32) -> f32 {
    for _ in 0..grapheme_gaps {
        width += spacing;
    }
    width
}

struct LineMetrics {
    unscaled_steps: Vec<f32>,
    lines: Vec<MeasuredLine>,
}

struct MeasuredLine {
    step_indices: Range<usize>,
    grapheme_gaps: usize,
}

impl LineMetrics {
    fn measure(font: &FontArc, text: &[String], spaced: bool) -> Self {
        let characters = text.iter().map(|line| line.chars().count()).sum::<usize>();
        let mut unscaled_steps = Vec::with_capacity(2 * characters);
        let mut lines = Vec::with_capacity(text.len());
        for line in text {
            let start = unscaled_steps.len();
            visit_unscaled_glyph_steps(font, line, |step| unscaled_steps.push(step));
            lines.push(MeasuredLine {
                step_indices: start..unscaled_steps.len(),
                grapheme_gaps: grapheme_gap_count(line, spaced),
            });
        }
        Self {
            unscaled_steps,
            lines,
        }
    }

    fn widest(&self, factor: f32, spacing: f32) -> f32 {
        let mut widest = 0.0_f32;
        for line in &self.lines {
            let mut width = 0.0;
            for step in &self.unscaled_steps[line.step_indices.clone()] {
                width += factor * step;
            }
            let width = add_grapheme_gaps(width, line.grapheme_gaps, spacing);
            widest = widest.max(width);
        }
        widest
    }
}

fn wrap_title_text(
    font: &PxScaleFont<&FontArc>,
    spacing: f32,
    title: &Title,
    maximum_width: f32,
) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in title.text.split('\n') {
        if paragraph.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if title_line_width(font, &candidate, spacing) <= maximum_width {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            // Existing captions wrapped oversized words one Unicode scalar at a
            // time. Lettering opts into a layout that moves whole graphemes.
            let mut pieces = if title.lettering.is_some() {
                wrap_long_word(font, spacing, word.graphemes(true), maximum_width)
            } else {
                let characters = word.char_indices().map(|(i, c)| &word[i..i + c.len_utf8()]);
                wrap_long_word(font, spacing, characters, maximum_width)
            };
            current = pieces.pop().unwrap_or_default();
            lines.extend(pieces);
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn wrap_long_word<'a>(
    font: &PxScaleFont<&FontArc>,
    spacing: f32,
    letters: impl Iterator<Item = &'a str>,
    maximum_width: f32,
) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    for letter in letters {
        let mut candidate = piece.clone();
        candidate.push_str(letter);
        if !piece.is_empty() && title_line_width(font, &candidate, spacing) > maximum_width {
            pieces.push(std::mem::take(&mut piece));
        }
        piece.push_str(letter);
    }
    pieces.push(piece);
    pieces
}

/// How far apart the lines of a title are, in whole pixels.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn title_line_height(font: &PxScaleFont<&FontArc>) -> u32 {
    (font.ascent() - font.descent() + font.line_gap())
        .ceil()
        .max(1.0) as u32
}

/// Letter spacing in pixels at a font size.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn letter_spacing_pixels(letter_spacing: i16, font_pixels: u32) -> f32 {
    f32::from(letter_spacing) * font_pixels as f32 / 1_000.0
}

/// How wide a line is, with `spacing` pixels between its letters.
#[must_use]
pub fn title_line_width(font: &PxScaleFont<&FontArc>, text: &str, spacing: f32) -> f32 {
    let (left, right) = title_line_span(font, text, spacing);
    right - left
}

/// How wide a line gets while its letters open from `tight` to `spacing`.
fn widest_line(font: &PxScaleFont<&FontArc>, text: &str, spacing: f32, tight: f32) -> f32 {
    let width = title_line_width(font, text, spacing);
    if tight < spacing.min(0.0) {
        width.max(title_line_width(font, text, tight))
    } else {
        width
    }
}

/// How far a line reaches to the left and right of where its first letter
/// starts. Tight spacing sets a narrow letter back before the one it follows,
/// so the first and last letters are not always the outermost.
pub(crate) fn title_line_span(
    font: &PxScaleFont<&FontArc>,
    text: &str,
    spacing: f32,
) -> (f32, f32) {
    let factor = font.h_scale_factor();
    let mut width = 0.0;
    visit_unscaled_glyph_steps(font.font, text, |step| width += factor * step);
    let width = add_grapheme_gaps(width, grapheme_gap_count(text, spacing != 0.0), spacing);
    if spacing < 0.0 {
        let placed = place_line(font, text, 0.0, spacing);
        let left = placed.iter().map(|glyph| glyph.x).fold(0.0, f32::min);
        let end = placed.last().map_or(0.0, |glyph| glyph.end);
        let right = placed.iter().map(|glyph| glyph.end).fold(end, f32::max);
        if left < 0.0 || right > end {
            return (left, right);
        }
    }
    (0.0, width)
}

/// Where each letter with its marks begins, counted in characters. Extra
/// room goes before each one but the first.
pub fn letter_starts(text: &str) -> impl Iterator<Item = usize> {
    text.graphemes(true).scan(0, |next, letter| {
        let start = *next;
        *next += letter.chars().count();
        Some(start)
    })
}

#[must_use]
pub fn title_parameter_value(title: &Title, name: &str) -> Option<ParamValue> {
    match name {
        "text" => Some(ParamValue::Text(title.text.to_string())),
        "font_size_token" => Some(ParamValue::Integer(i64::from(title.font_size_token))),
        "color_token" => Some(ParamValue::Integer(i64::from(title.color_token))),
        "position" => Some(ParamValue::Text(title.position.as_str().to_owned())),
        "alignment" => Some(ParamValue::Text(title.alignment.as_str().to_owned())),
        "caption_preset" => Some(ParamValue::Text(
            title
                .caption_preset
                .map_or("none", CaptionPreset::as_str)
                .to_owned(),
        )),
        "background_scrim" => Some(ParamValue::Boolean(title.background_scrim)),
        "fade_in_frames" => Some(ParamValue::Integer(title.fade_in_frames.0)),
        "fade_out_frames" => Some(ParamValue::Integer(title.fade_out_frames.0)),
        "words_revealed" => Some(ParamValue::Integer(i64::from(title.words_revealed))),
        "letter_spacing" => Some(ParamValue::Integer(
            (title.lettering.as_ref()).map_or(0, |lettering| i64::from(lettering.spacing)),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_sizes_set_wider_lines_and_each_token_is_its_place_in_the_list() {
        for (place, size) in (0..).zip(TITLE_FONT_SIZES) {
            assert_eq!(size.token, place);
        }
        let width = |font_size_token| {
            let title = Title {
                text: "Statistic".into(),
                font_size_token,
                ..Title::default()
            };
            let bounds = title_layout(&title, (1_920, 1_080)).unwrap().visual_bounds;
            bounds.right - bounds.left
        };
        assert!(width(3) > width(1));
        assert!(width(4) > width(2));
    }

    #[test]
    fn vertical_social_captions_keep_landscape_type_scale_and_wrap() {
        let title = CaptionPreset::Social
            .title("A finished vertical caption should stay comfortably inside the frame");
        let vertical = title_layout(&title, (1_080, 1_920)).unwrap();
        let landscape = title_layout(&title, (1_920, 1_080)).unwrap();

        assert_eq!(vertical.font_pixels, 96);
        assert_eq!(landscape.font_pixels, 96);
        assert!(vertical.lines.len() > 1);
        assert!(vertical.safe_bounds.contains(vertical.visual_bounds));
    }

    #[test]
    fn long_words_hard_wrap_without_escaping_the_safe_area() {
        let title = CaptionPreset::Social.title("W".repeat(128));
        let layout = title_layout(&title, (1_080, 1_920)).unwrap();

        assert!(layout.lines.len() > 1);
        assert_eq!(layout.lines.concat(), "W".repeat(128));
        assert!(layout.safe_bounds.contains(layout.visual_bounds));
    }

    #[test]
    fn a_spaced_title_keeps_the_last_pixel_at_the_safe_margin() {
        let title = Title {
            text: "x\u{301}y 😁".repeat(7).into(),
            lettering: Some(Box::new(Lettering {
                spacing: 125,
                ..Lettering::default()
            })),
            ..Title::default()
        };

        let layout = title_layout(&title, (468, 1_080)).unwrap();
        assert_eq!(layout.font_pixels, 24);
        assert_eq!(layout.visual_bounds.left, layout.safe_bounds.left);
        assert_eq!(layout.visual_bounds.right, layout.safe_bounds.right);
    }

    #[test]
    fn ordinary_titles_preserve_authored_spacing_and_line_breaks() {
        let title = Title {
            text: "Keep   spacing\nand lines".into(),
            ..Title::default()
        };
        let layout = title_layout(&title, (1_920, 1_080)).unwrap();

        assert_eq!(layout.lines, ["Keep   spacing", "and lines"]);
    }
}
