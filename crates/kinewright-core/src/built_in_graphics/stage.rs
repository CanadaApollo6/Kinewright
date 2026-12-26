//! Placing titles and solids by pixel, and giving them an entrance and an exit.
//!
//! Positions and sizes are worked out as `f64` pixels of the project's frame and
//! rounded once, into the integer parameters the layers store.

use std::collections::BTreeMap;

use ab_glyph::{Font, ScaleFont};

use super::{GraphicField, GraphicValue};
use crate::title::{title_line_height, title_line_width};
use crate::{
    AutomationCurve, Clip, ClipContent, ClipId, Effect, EffectId, Keyframe, KeyframeInterpolation,
    ParamValue, ProtectedFrames, Rational, SolidColor, TITLE_FONT_SIZES, TemplateField, TimeCode,
    Title, TitleAlignment, Track, TrackId, TrackKind, title_font, title_layout,
};

/// Leaves quickly and settles slowly.
const ARRIVE: KeyframeInterpolation = KeyframeInterpolation::Bezier {
    x1: 41,
    y1: 255,
    x2: 77,
    y2: 255,
};
/// Starts gently and goes at full speed.
const DEPART: KeyframeInterpolation = KeyframeInterpolation::Bezier {
    x1: 178,
    y1: 0,
    x2: 214,
    y2: 0,
};
/// How far below its design size text may shrink before a line is broken.
const EASY_SHRINK: f64 = 0.88;
const TOO_SLOW: &str = "This project's frame rate is too low for the moves in this graphic.";
/// The smallest frame a graphic is made for, along its shorter edge. Below it,
/// the smallest text a title draws is too large for the designs.
const SMALLEST_EDGE: u32 = 216;
/// The longer edge of the picture that the viewer draws for a larger frame.
const PREVIEW_EDGE: u32 = 1_280;
/// The smallest `scale_fine_hundredths` a layer takes.
const SMALLEST_SCALE: i64 = 100;

/// The shape a design lays itself out for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Landscape,
    Square,
    Portrait,
}

/// A rectangle in pixels of the frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    pub fn center_x(self) -> f64 {
        self.x + self.w * 0.5
    }

    pub fn center_y(self) -> f64 {
        self.y + self.h * 0.5
    }
}

/// How a line of text may be set. Sizes are for a frame 1080 pixels across its
/// shorter edge.
#[derive(Clone, Copy)]
pub(super) struct Type {
    pub size: f64,
    /// The smallest size that still reads well.
    pub least: f64,
    pub lines: usize,
    pub bold: bool,
    pub color_token: u8,
}

pub(super) const PRIMARY: u8 = 0;
pub(super) const SECONDARY: u8 = 1;

/// Text broken into lines and sized for its place, not yet positioned.
pub(super) struct Fitted {
    field: usize,
    text: String,
    pixels: f64,
    style: Type,
    lines: usize,
    short_edge: f64,
    pub w: f64,
    pub h: f64,
}

impl Fitted {
    pub fn pixels(&self) -> f64 {
        self.pixels
    }

    /// One line's share of the height.
    pub fn line(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let lines = self.lines as f64;
        self.h / lines
    }

    pub fn at_size(self, pixels: f64) -> Self {
        Self {
            pixels,
            w: self.w * pixels / self.pixels,
            h: block_height(self.lines, self.style.bold, pixels, self.short_edge),
            ..self
        }
    }
}

/// When a layer comes and goes, in milliseconds. `out` counts back from the end
/// of the graphic to the moment the layer is gone.
#[derive(Clone, Copy)]
pub(super) struct Cue {
    pub at: i64,
    pub out: i64,
}

/// The edge a solid grows from, and shrinks back to.
#[derive(Clone, Copy)]
pub(super) enum From {
    Left,
    Right,
    Top,
    Bottom,
    Middle,
}

/// How a solid comes and goes.
#[derive(Clone, Copy)]
pub(super) enum Motion {
    Grow(From),
    Fade,
    /// Grow in, and fade away with everything else.
    GrowThenFade(From),
}

pub(super) struct Stage<'a> {
    pub w: f64,
    pub h: f64,
    /// Pixels in one design unit, which is one pixel of a 1080-pixel edge.
    pub unit: f64,
    pub shape: Shape,
    /// Where text may go.
    pub safe: Rect,
    size: (u32, u32),
    fps: Rational,
    length: i64,
    fields: &'a [GraphicField],
    tracks: Vec<Track>,
    template: Vec<(usize, TemplateField)>,
    decorations: u64,
    tight: Vec<usize>,
    failure: Option<String>,
}

pub(super) struct Finished {
    pub tracks: Vec<Track>,
    pub template_fields: Vec<TemplateField>,
    pub tight_text: Vec<String>,
    pub length: i64,
}

impl<'a> Stage<'a> {
    pub fn new(
        size: (u32, u32),
        fps: Rational,
        length_ms: i64,
        fields: &'a [GraphicField],
    ) -> Result<Self, String> {
        let edge = size.0.min(size.1);
        if edge < SMALLEST_EDGE {
            return Err(format!(
                "Built-in graphics need a frame of at least {SMALLEST_EDGE} pixels on its shorter side."
            ));
        }
        if !fps.is_valid() {
            return Err("This project has no valid frame rate.".to_owned());
        }
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let shape = if w >= h * 1.2 {
            Shape::Landscape
        } else if h >= w * 1.2 {
            Shape::Portrait
        } else {
            Shape::Square
        };
        let (left, right, top, bottom) = match shape {
            Shape::Landscape | Shape::Square => (0.08, 0.08, 0.08, 0.08),
            Shape::Portrait => (0.08, 0.14, 0.12, 0.20),
        };
        let mut stage = Self {
            w,
            h,
            unit: f64::from(edge) / 1_080.0,
            shape,
            safe: Rect {
                x: w * left,
                y: h * top,
                w: w * (1.0 - left - right),
                h: h * (1.0 - top - bottom),
            },
            size,
            fps,
            length: 0,
            fields,
            tracks: Vec::new(),
            template: Vec::new(),
            decorations: 0,
            tight: Vec::new(),
            failure: None,
        };
        stage.length = stage.frames(length_ms);
        Ok(stage)
    }

    /// The safe area with equal margins, for a design centred on the frame.
    pub fn centered_safe(&self) -> Rect {
        let margin = self.safe.x.max(self.w - self.safe.right());
        Rect {
            x: margin,
            w: self.w - margin * 2.0,
            ..self.safe
        }
    }

    fn short_edge(&self) -> f64 {
        f64::from(self.size.0.min(self.size.1))
    }

    pub fn color(&self, field: usize) -> SolidColor {
        match &self.fields[field].value {
            GraphicValue::Color(color) => *color,
            GraphicValue::Text(_) => unreachable!("field {field} is a colour"),
        }
    }

    pub fn is_blank(&self, field: usize) -> bool {
        self.text(field).trim().is_empty()
    }

    fn text(&self, field: usize) -> &str {
        match &self.fields[field].value {
            GraphicValue::Text(text) => text,
            GraphicValue::Color(_) => unreachable!("field {field} is text"),
        }
    }

    /// At least one frame, however slow the project runs.
    #[allow(clippy::cast_possible_truncation)]
    fn frames(&self, milliseconds: i64) -> i64 {
        let numerator = i128::from(milliseconds) * i128::from(self.fps.numerator()) * 2;
        let denominator = i128::from(self.fps.denominator()) * 2_000;
        ((numerator + denominator / 2) / denominator).max(1) as i64
    }

    /// Break and size a text field for a place `width` by `height` pixels.
    /// Blank text gives `None`.
    pub fn fit(&mut self, field: usize, style: Type, width: f64, height: f64) -> Option<Fitted> {
        if self.is_blank(field) {
            return None;
        }
        let text = self.text(field);
        let line = line_height(style.bold);
        let (design, least) = (style.size * self.unit, style.least * self.unit);
        let mut best: Option<(Vec<String>, f64)> = None;
        for lines in broken(text, style) {
            let widest = lines
                .iter()
                .map(|line| em_width(line, style.bold))
                .fold(0.0, f64::max);
            #[allow(clippy::cast_precision_loss)]
            let tallest = height / (line * lines.len() as f64);
            let pixels = design.min(tallest).min(width / widest.max(0.001));
            if best
                .as_ref()
                .is_none_or(|(_, held)| pixels > held / EASY_SHRINK)
            {
                best = Some((lines, pixels));
            }
        }
        let (lines, mut pixels) = best?;
        let short_edge = self.short_edge();
        let tall = block_height(lines.len(), style.bold, pixels, short_edge);
        if tall > height {
            pixels *= height / tall;
        }
        if pixels < least {
            self.tight.push(field);
        }
        let widest = lines
            .iter()
            .map(|line| em_width(line, style.bold))
            .fold(0.0, f64::max);
        Some(Fitted {
            field,
            text: lines.join("\n"),
            pixels,
            style,
            lines: lines.len(),
            short_edge,
            w: widest * pixels,
            h: block_height(lines.len(), style.bold, pixels, short_edge),
        })
    }

    /// Show fitted text with its block centred on `y`. `x` is the left edge,
    /// the centre or the right edge, by `alignment`. It arrives from `slide`
    /// pixels away.
    pub fn show(
        &mut self,
        fitted: &Fitted,
        alignment: TitleAlignment,
        (x, y): (f64, f64),
        slide: (f64, f64),
        cue: Cue,
    ) {
        let (token, _) = drawn_size(fitted.style.bold, fitted.pixels, fitted.short_edge);
        let (start, length) = self.span(cue);
        let title = Title {
            text: fitted.text.as_str().into(),
            font_size_token: token,
            color_token: fitted.style.color_token,
            alignment,
            background_scrim: false,
            fade_in_frames: TimeCode(self.frames(280)),
            fade_out_frames: TimeCode(self.frames(220)),
            ..Title::default()
        };
        // The viewer draws a smaller frame, where the smallest text takes more room.
        let layout = title_layout(&title, preview_size(self.size))
            .and_then(|_| title_layout(&title, self.size));
        let too_much = format!(
            "“{}” has too much text to draw in this frame.",
            self.fields[fitted.field].name
        );
        let Some(layout) = layout else {
            self.failure = Some(too_much);
            return;
        };
        let bounds = layout.text_bounds;
        let scale = (fitted.pixels / f64::from(layout.font_pixels)).min(4.0);
        let scale_fine = rounded(scale * 10_000.0);
        if scale_fine < SMALLEST_SCALE {
            // Text may be this small only to match the text it is compared with,
            // so a failure to lay that one out names the field to shorten.
            self.failure.get_or_insert(too_much);
            return;
        }
        // Text this close to its drawn size stays as it was drawn.
        let scaled = (scale_fine - 10_000).abs() > 50;
        #[allow(clippy::cast_precision_loss)]
        let scale = if scaled {
            scale_fine as f64 / 10_000.0
        } else {
            1.0
        };
        let anchor = match alignment {
            TitleAlignment::Left => f64::from(bounds.left),
            TitleAlignment::Center => self.w * 0.5,
            TitleAlignment::Right => f64::from(bounds.right),
        };
        let middle = f64::from(bounds.top + bounds.bottom) * 0.5;
        // The layer scales about the centre of the frame. A whole-pixel move
        // keeps unscaled text as sharp as it was drawn.
        let offset = |target: f64, from: f64, extent: f64| {
            let center = extent * 0.5;
            rounded((target - center - (from - center) * scale).round() / extent * 10_000.0)
        };
        let rest = [offset(x, anchor, self.w), offset(y, middle, self.h)];
        let from = [
            rest[0] + rounded(slide.0 / self.w * 10_000.0),
            rest[1] + rounded(slide.1 / self.h * 10_000.0),
        ];
        let mut place = Moves::default();
        if scaled {
            place.hold("scale_fine_hundredths", scale_fine);
        }
        let arrive = self.frames(520).min(length - 1);
        for (axis, name) in ["x_basis_points", "y_basis_points"].into_iter().enumerate() {
            if from[axis] == rest[axis] {
                place.hold(name, rest[axis]);
            } else {
                place.arrive(name, from[axis], rest[axis], arrive);
            }
        }
        self.push_field(
            fitted.field,
            ClipContent::Title(title),
            (start, length),
            place
                .into_effect(1, "transform", length)
                .map(|effect| vec![effect]),
        );
    }

    /// A solid whose colour is a field.
    pub fn field_solid(&mut self, field: usize, rect: Rect, motion: Motion, cue: Cue) {
        let content = ClipContent::Solid(self.color(field));
        let (start, length) = self.span(cue);
        let effects = self.solid_effects(rect, motion, length);
        self.push_field(field, content, (start, length), effects);
    }

    /// A solid that is part of the design.
    pub fn solid(&mut self, name: &str, color: SolidColor, rect: Rect, motion: Motion, cue: Cue) {
        self.decorations += 1;
        let id = self.fields.len() as u64 + self.decorations;
        let (start, length) = self.span(cue);
        let effects = self.solid_effects(rect, motion, length);
        self.push(
            id,
            name,
            ClipContent::Solid(color),
            (start, length),
            effects,
        );
    }

    fn span(&self, cue: Cue) -> (i64, i64) {
        let start = if cue.at == 0 { 0 } else { self.frames(cue.at) };
        let out = if cue.out == 0 {
            0
        } else {
            self.frames(cue.out)
        };
        (start, self.length - out - start)
    }

    fn solid_effects(
        &self,
        rect: Rect,
        motion: Motion,
        length: i64,
    ) -> Result<Vec<Effect>, &'static str> {
        let mut place = Moves::default();
        let mut fade = Moves::default();
        let (grow, fade_in, fade_out) = match motion {
            Motion::Grow(from) => (Some((from, true)), false, false),
            Motion::GrowThenFade(from) => (Some((from, false)), false, true),
            Motion::Fade => (None, true, true),
        };
        let from = grow.map(|(from, _)| from);
        let tall = matches!(from, Some(From::Top | From::Bottom));
        let covers =
            rect.x <= 0.0 && rect.y <= 0.0 && rect.right() >= self.w && rect.bottom() >= self.h;
        if !covers || grow.is_some() {
            let [fine, sx, sy] = scales(rect.w / self.w, rect.h / self.h, tall);
            let anchor = match from {
                Some(From::Right) => [1.0, 0.0],
                Some(From::Bottom) => [0.0, 1.0],
                Some(From::Middle) => [0.5, 0.0],
                _ => [0.0, 0.0],
            };
            place.hold("anchor_x_basis_points", rounded(anchor[0] * 10_000.0));
            place.hold("anchor_y_basis_points", rounded(anchor[1] * 10_000.0));
            let offset = |start: f64, span: f64, anchor: f64, extent: f64| {
                rounded(((start + span * anchor) / extent - anchor) * 10_000.0)
            };
            place.hold("x_basis_points", offset(rect.x, rect.w, anchor[0], self.w));
            place.hold("y_basis_points", offset(rect.y, rect.h, anchor[1], self.h));
            place.hold("scale_fine_hundredths", fine);
            let (still, moving, full) = if tall {
                (("scale_x_percent", sx), "scale_y_percent", sy)
            } else {
                (("scale_y_percent", sy), "scale_x_percent", sx)
            };
            place.hold(still.0, still.1);
            match grow {
                Some((_, shrinks)) => {
                    place.arrive(moving, 1, full, self.frames(520));
                    if shrinks {
                        place.depart(moving, 1, self.frames(300), length);
                    }
                }
                None => place.hold(moving, full),
            }
        }
        if fade_in {
            fade.arrive("percent", 0, 100, self.frames(280));
        }
        if fade_out {
            if !fade_in {
                fade.hold_keyed("percent", 100);
            }
            fade.depart("percent", 0, self.frames(280), length);
        }
        let mut effects = Vec::new();
        if !place.is_empty() {
            effects.push(place.into_effect(1, "transform", length)?);
        }
        if !fade.is_empty() {
            effects.push(fade.into_effect(2, "opacity", length)?);
        }
        Ok(effects)
    }

    fn push_field(
        &mut self,
        field: usize,
        content: ClipContent,
        span: (i64, i64),
        effects: Result<Vec<Effect>, &'static str>,
    ) {
        let id = field as u64 + 1;
        let name = self.fields[field].name.clone();
        self.push(id, &name, content, span, effects);
        self.template.push((
            field,
            TemplateField {
                clip: ClipId(id),
                name,
                outline: false,
            },
        ));
    }

    fn push(
        &mut self,
        id: u64,
        name: &str,
        content: ClipContent,
        (start, length): (i64, i64),
        effects: Result<Vec<Effect>, &'static str>,
    ) {
        let effects = match effects {
            Ok(effects) => effects,
            Err(reason) => {
                self.failure.get_or_insert_with(|| reason.to_owned());
                return;
            }
        };
        self.tracks.push(Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: Some(name.to_owned()),
            sync_lock: true,
            clips: vec![Clip {
                effects,
                ..Clip::showing(
                    ClipId(id),
                    content,
                    TimeCode::ZERO..TimeCode(length),
                    TimeCode(start),
                )
            }],
        });
    }

    pub fn finish(mut self) -> Result<Finished, String> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        self.template.sort_by_key(|(field, _)| *field);
        self.tight.sort_unstable();
        Ok(Finished {
            tracks: self.tracks,
            template_fields: self.template.into_iter().map(|(_, field)| field).collect(),
            tight_text: self
                .tight
                .iter()
                .map(|field| self.fields[*field].name.clone())
                .collect(),
            length: self.length,
        })
    }
}

/// The still and moving parameters of one effect.
#[derive(Default)]
struct Moves {
    still: BTreeMap<String, ParamValue>,
    keyed: BTreeMap<String, Vec<Keyframe>>,
    protected: ProtectedFrames,
}

impl Moves {
    fn is_empty(&self) -> bool {
        self.still.is_empty() && self.keyed.is_empty()
    }

    fn hold(&mut self, name: &str, value: i64) {
        self.still
            .insert(name.to_owned(), ParamValue::Integer(value));
    }

    /// Hold a value that only moves on the way out.
    fn hold_keyed(&mut self, name: &str, value: i64) {
        self.keyed
            .insert(name.to_owned(), vec![key(0, value, ARRIVE)]);
    }

    fn arrive(&mut self, name: &str, from: i64, to: i64, frames: i64) {
        self.protected.intro = frames;
        self.keyed.insert(
            name.to_owned(),
            vec![key(0, from, ARRIVE), key(frames, to, ARRIVE)],
        );
    }

    /// Move a keyed value to `to` over the last `frames` frames.
    fn depart(&mut self, name: &str, to: i64, frames: i64, length: i64) {
        self.protected.outro = frames;
        let keys = self.keyed.get_mut(name).expect("the value has arrived");
        let held = keys.last().expect("an arrival has keys").value;
        keys.push(key(length - 1 - frames, held, DEPART));
        keys.push(key(length - 1, to, DEPART));
    }

    fn into_effect(self, id: u64, name: &str, length: i64) -> Result<Effect, &'static str> {
        let protected = self.protected;
        Ok(Effect {
            id: EffectId(id),
            name: name.to_owned(),
            parameters: self.still,
            keyframes: self
                .keyed
                .into_iter()
                .map(|(name, keyframes)| {
                    let mut curve = AutomationCurve {
                        keyframes,
                        motion: None,
                    };
                    // Trimming the layer later keeps the speed of both ends.
                    curve
                        .fit_motion(protected, TimeCode(length), TimeCode(length))
                        .map_err(|_| TOO_SLOW)?;
                    Ok::<_, &'static str>((name, curve))
                })
                .collect::<Result<_, _>>()?,
            enabled: true,
            enabled_curve: None,
        })
    }
}

const fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

/// Uniform, horizontal and vertical scales that together make a solid this
/// share of the frame. The stored steps are whole per cents, so the uniform
/// scale is chosen to bring both sides within a quarter pixel in a thousand,
/// with as many steps as that allows along the side that moves.
fn scales(width: f64, height: f64, tall: bool) -> [i64; 3] {
    const CLOSE: f64 = 0.000_25;
    let (moving, still) = if tall {
        (height, width)
    } else {
        (width, height)
    };
    let mut best = ([10_000, 100, 100], f64::INFINITY);
    for steps in (1_i64..=400).rev() {
        #[allow(clippy::cast_precision_loss)]
        let fine = rounded(moving * 1_000_000.0 / steps as f64).clamp(100, 40_000);
        #[allow(clippy::cast_precision_loss)]
        let share = fine as f64 / 1_000_000.0;
        let other = rounded(still / share).clamp(1, 400);
        #[allow(clippy::cast_precision_loss)]
        let error = (steps as f64 * share - moving)
            .abs()
            .max((other as f64 * share - still).abs());
        if error < best.1 {
            best = ([fine, steps, other], error);
        }
        if error <= CLOSE {
            break;
        }
    }
    let [fine, moving, still] = best.0;
    if tall {
        [fine, still, moving]
    } else {
        [fine, moving, still]
    }
}

/// The size the viewer draws a frame at. It limits the width first and takes the
/// height from that, so a tall frame can come out a few pixels under the limit.
pub(super) fn preview_size((width, height): (u32, u32)) -> (u32, u32) {
    let share = |of: u32, by: u32, over: u32| {
        u32::try_from(u64::from(of) * u64::from(by) / u64::from(over.max(1))).unwrap_or(u32::MAX)
    };
    let shown = share(PREVIEW_EDGE, width, height)
        .min(PREVIEW_EDGE)
        .min(width)
        .max(1);
    (shown, share(height, shown, width).max(1))
}

#[allow(clippy::cast_possible_truncation)]
fn rounded(value: f64) -> i64 {
    value.round() as i64
}

const MEASURE: f32 = 100.0;

/// The width of a line, as a share of its text size.
fn em_width(text: &str, bold: bool) -> f64 {
    f64::from(title_line_width(
        &title_font(bold).as_scaled(MEASURE),
        text,
        0.0,
    )) / f64::from(MEASURE)
}

fn line_height(bold: bool) -> f64 {
    let font = title_font(bold).as_scaled(MEASURE);
    f64::from(font.ascent() - font.descent() + font.line_gap()) / f64::from(MEASURE)
}

/// The title size to draw text in, and its pixels on this frame. It is the next
/// size up, so text is only ever drawn smaller and stays sharp.
fn drawn_size(bold: bool, pixels: f64, short_edge: f64) -> (u8, f64) {
    let mut sizes = TITLE_FONT_SIZES
        .iter()
        .filter(|size| size.bold == bold)
        .map(|size| {
            let drawn = (f64::from(size.pixels_at_1080p) * short_edge / 1_080.0).round();
            (size.token, drawn)
        });
    sizes
        .clone()
        .find(|(_, drawn)| drawn + 0.5 >= pixels)
        .or(sizes.next_back())
        .expect("titles have sizes")
}

/// How tall lines of text come out. A title's lines are whole pixels apart at
/// the size it is drawn in, before it is scaled.
fn block_height(lines: usize, bold: bool, pixels: f64, short_edge: f64) -> f64 {
    let (_, drawn) = drawn_size(bold, pixels, short_edge);
    #[allow(clippy::cast_possible_truncation)]
    let apart = f64::from(title_line_height(&title_font(bold).as_scaled(drawn as f32)));
    #[allow(clippy::cast_precision_loss)]
    let lines = lines as f64;
    lines * apart / drawn * pixels
}

/// The text on one line, then on two and so on, each broken as evenly as its
/// words allow. Text with line breaks of its own keeps them.
fn broken(text: &str, style: Type) -> Vec<Vec<String>> {
    if text.trim_end().contains('\n') {
        return vec![text.trim_end().lines().map(str::to_owned).collect()];
    }
    let pieces = pieces(text);
    let widths: Vec<f64> = pieces
        .iter()
        .map(|piece| em_width(piece, style.bold))
        .collect();
    let mut choices = vec![vec![text.trim().to_owned()]];
    for lines in 2..=style.lines.min(pieces.len()) {
        // The narrowest lines that still hold every piece in this many lines.
        let (mut low, mut high) = (
            widths.iter().copied().fold(0.0, f64::max),
            widths.iter().sum::<f64>(),
        );
        for _ in 0..24 {
            let middle = f64::midpoint(low, high);
            if packed(&pieces, &widths, middle).len() <= lines {
                high = middle;
            } else {
                low = middle;
            }
        }
        choices.push(packed(&pieces, &widths, high));
    }
    choices
}

/// Words with the space after them, also split after a hyphen between letters.
fn pieces(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    for word in text.split_whitespace() {
        let mut piece = String::new();
        let mut letters = word.chars().peekable();
        let mut before = ' ';
        while let Some(letter) = letters.next() {
            piece.push(letter);
            if letter == '-'
                && before.is_alphabetic()
                && letters.peek().is_some_and(|next| next.is_alphabetic())
            {
                pieces.push(std::mem::take(&mut piece));
            }
            before = letter;
        }
        piece.push(' ');
        pieces.push(piece);
    }
    pieces
}

fn packed(pieces: &[String], widths: &[f64], limit: f64) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0.0;
    for (piece, width) in pieces.iter().zip(widths) {
        if used > 0.0 && used + width > limit + 1e-6 {
            lines.push(String::new());
            used = 0.0;
        }
        lines.last_mut().expect("a line is open").push_str(piece);
        used += width;
    }
    for line in &mut lines {
        line.truncate(line.trim_end().len());
    }
    lines
}
