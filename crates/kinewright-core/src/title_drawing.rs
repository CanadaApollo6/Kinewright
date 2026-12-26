//! Where every glyph of a title is drawn, on its way as well as in its place.
//!
//! The renderer draws these glyphs and the version review looks for them, so
//! both agree on where a moving letter is. A moving letter is drawn from its
//! outline, turned and scaled around the middle of its unit, so it stays sharp
//! at every size.

use std::ops::Range;

use ab_glyph::{
    Font, FontArc, Glyph, GlyphId, Outline, OutlineCurve, OutlinedGlyph, Point, PxScale,
    PxScaleFactor, PxScaleFont, Rect, ScaleFont, point,
};

use crate::text_move::TextPose;
use crate::title::title_line_span;
use crate::{
    TextPiece, TimeCode, Title, TitleAlignment, TitleLayout, TitlePixelBounds,
    letter_spacing_pixels, letter_starts, title_font, title_font_size, title_layout,
};

/// One character where the layout puts it on its line.
pub(crate) struct Placed {
    character: char,
    id: GlyphId,
    pub x: f32,
    pub end: f32,
}

/// Lay out one line from `left`, with `spacing` pixels between its letters.
pub(crate) fn place_line(
    font: &PxScaleFont<&FontArc>,
    line: &str,
    left: f32,
    spacing: f32,
) -> Vec<Placed> {
    let mut starts = letter_starts(line).skip(1).peekable();
    let mut cursor = left;
    let mut previous = None;
    line.chars()
        .enumerate()
        .map(|(place, character)| {
            let id = font.glyph_id(character);
            if let Some(previous) = previous {
                cursor += font.kern(previous, id);
            }
            if spacing != 0.0 && starts.next_if_eq(&place).is_some() {
                cursor += spacing;
            }
            let x = cursor;
            cursor += font.h_advance(id);
            previous = Some(id);
            Placed {
                character,
                id,
                x,
                end: cursor,
            }
        })
        .collect()
}

/// Glyphs that show through as one: a moving unit on its line, or a stretch of
/// letters in their place.
pub struct TitlePiece {
    /// 1.0 for letters in their place.
    pub opacity: f32,
    /// Whether the letters are on their way.
    pub moving: bool,
    /// In the order they are drawn. Empty when nothing of the piece shows.
    pub glyphs: Vec<TitleGlyph>,
    /// How many characters the piece has, whitespace not counted.
    letters: usize,
    /// How large it is drawn, 1.0 in its place.
    scale: f32,
}

/// One glyph's outline where it is drawn.
pub struct TitleGlyph {
    glyph: Glyph,
    outline: Outline,
    factor: PxScaleFactor,
}

/// How one unit is drawn on its way: turned and scaled around `center`, then
/// moved by `shift`, in pixels.
#[derive(Clone, Copy)]
struct Placement {
    center: Point,
    shift: Point,
    scale: f32,
    /// Sine and cosine of the clockwise turn.
    turn: (f32, f32),
}

impl Placement {
    fn apply(self, at: Point) -> Point {
        let (sin, cos) = self.turn;
        let (x, y) = (at.x - self.center.x, at.y - self.center.y);
        self.center
            + self.shift
            + point(
                (x * cos - y * sin) * self.scale,
                (x * sin + y * cos) * self.scale,
            )
    }

    /// Move a glyph's outline to where this puts it.
    fn place(self, drawn: &mut TitleGlyph) {
        let factor = drawn.factor;
        let from = drawn.glyph.position;
        let origin = self.apply(from);
        let mut low = point(f32::MAX, f32::MAX);
        let mut high = point(f32::MIN, f32::MIN);
        // The rasterizer scales font units, so the turn is made in those.
        let mut turn = |at: &mut Point| {
            let shown = self.apply(point(
                from.x + at.x * factor.horizontal,
                from.y - at.y * factor.vertical,
            )) - origin;
            *at = point(shown.x / factor.horizontal, -shown.y / factor.vertical);
            low = point(low.x.min(at.x), low.y.min(at.y));
            high = point(high.x.max(at.x), high.y.max(at.y));
        };
        for curve in &mut drawn.outline.curves {
            match curve {
                OutlineCurve::Line(a, b) => [a, b].into_iter().for_each(&mut turn),
                OutlineCurve::Quad(a, b, c) => [a, b, c].into_iter().for_each(&mut turn),
                OutlineCurve::Cubic(a, b, c, d) => [a, b, c, d].into_iter().for_each(&mut turn),
            }
        }
        // Font units count upwards, so the top edge has the larger value.
        drawn.outline.bounds = Rect {
            min: point(low.x, high.y),
            max: point(high.x, low.y),
        };
        drawn.glyph.position = origin;
    }
}

/// The font a title is laid out and drawn with, at its layout's size.
#[allow(clippy::cast_precision_loss)]
fn layout_font(title: &Title, layout: &TitleLayout) -> PxScaleFont<&'static FontArc> {
    let bold = title_font_size(title.font_size_token).is_some_and(|size| size.bold);
    title_font(bold).as_scaled(PxScale::from(layout.font_pixels as f32))
}

/// How far the dark edge of a caption without a scrim reaches out from its
/// letters, in pixels.
#[must_use]
pub fn title_edge_pixels(title: &Title, layout: &TitleLayout) -> Option<i32> {
    (title.caption_preset.is_some() && !title.background_scrim)
        .then(|| i32::try_from((layout.font_pixels / 32).clamp(2, 4)).unwrap_or(2))
}

/// Everything a title draws over its scrim, in the order it is drawn. `layout`
/// is the title's own for a frame `width` pixels wide. Reads the title as one
/// frame, so evaluate it first.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn title_pieces(title: &Title, layout: &TitleLayout, width: u32) -> Vec<TitlePiece> {
    let font = layout_font(title, layout);
    let spacing =
        letter_spacing_pixels(title.letter_spacing_at(TimeCode::ZERO), layout.font_pixels);
    let units = title.text_pieces(&layout.lines).unwrap_or_default();
    let mut to_show = title.revealed_characters().unwrap_or(usize::MAX);
    let mut pieces = Vec::new();
    for (index, line) in layout.lines.iter().enumerate() {
        let (from, to) = title_line_span(&font, line, spacing);
        let left = match title.alignment {
            TitleAlignment::Left => layout.text_bounds.left as f32 - from,
            TitleAlignment::Center => (width as f32 - (to - from)) * 0.5 - from,
            TitleAlignment::Right => layout.text_bounds.right as f32 - to,
        };
        let baseline = layout.text_bounds.top as f32
            + index as f32 * layout.line_height_pixels as f32
            + font.ascent();
        let placed = place_line(&font, line, left, spacing);
        // Letters spread away from the side their line is held at.
        let anchor = match title.alignment {
            TitleAlignment::Left => left + from,
            TitleAlignment::Center => left + f32::midpoint(from, to),
            TitleAlignment::Right => left + to,
        };
        for (range, pose) in stretches(units.iter().filter(|unit| unit.line == index), &placed) {
            let shown = shown_part(&placed[range], &mut to_show);
            let line = (&font, baseline, anchor);
            pieces.push(piece(line, shown, pose));
            if to_show == 0 {
                return pieces;
            }
        }
    }
    pieces
}

/// A line in stretches that are drawn alike, with nothing left out.
fn stretches<'a>(
    units: impl Iterator<Item = &'a TextPiece>,
    placed: &[Placed],
) -> Vec<(Range<usize>, Option<TextPose>)> {
    let mut stretches = Vec::new();
    let mut next = 0;
    for unit in units {
        if next < unit.characters.start {
            stretches.push((next..unit.characters.start, None));
        }
        stretches.push((unit.characters.clone(), unit.pose));
        next = unit.characters.end;
    }
    if next < placed.len() {
        stretches.push((next..placed.len(), None));
    }
    stretches
}

/// The glyphs up to the last character that a reveal has come to.
fn shown_part<'a>(placed: &'a [Placed], to_show: &mut usize) -> &'a [Placed] {
    for (place, glyph) in placed.iter().enumerate() {
        if !glyph.character.is_whitespace() {
            if *to_show == 0 {
                return &placed[..place];
            }
            *to_show -= 1;
        }
    }
    placed
}

fn piece(
    (font, baseline, anchor): (&PxScaleFont<&FontArc>, f32, f32),
    placed: &[Placed],
    pose: Option<TextPose>,
) -> TitlePiece {
    let letters = placed
        .iter()
        .filter(|glyph| !glyph.character.is_whitespace())
        .count();
    let (opacity, scale) = pose.map_or((1.0, 1.0), |pose| (pose.opacity, pose.scale));
    let mut glyphs = Vec::new();
    if opacity > 0.0 && scale > 0.0 {
        let placement = pose.map(|pose| {
            let left = placed.iter().map(|glyph| glyph.x).fold(f32::MAX, f32::min);
            let right = placed
                .iter()
                .map(|glyph| glyph.end)
                .fold(f32::MIN, f32::max);
            let center = point(
                f32::midpoint(left, right),
                baseline - f32::midpoint(font.ascent(), font.descent()),
            );
            let size = font.scale().y;
            Placement {
                center,
                shift: point(
                    pose.x * size + pose.spread * (center.x - anchor),
                    pose.y * size,
                ),
                scale,
                turn: pose.rotation.sin_cos(),
            }
        });
        glyphs.extend(placed.iter().filter_map(|glyph| {
            let mut drawn = TitleGlyph {
                glyph: glyph
                    .id
                    .with_scale_and_position(font.scale(), point(glyph.x, baseline)),
                outline: font.font.outline(glyph.id)?,
                factor: font.scale_factor(),
            };
            if let Some(placement) = placement {
                if drawn.outline.curves.is_empty() {
                    return None;
                }
                placement.place(&mut drawn);
            }
            Some(drawn)
        }));
    }
    TitlePiece {
        opacity,
        moving: pose.is_some(),
        glyphs,
        letters,
        scale,
    }
}

impl TitleGlyph {
    /// The pixels the glyph may touch.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn bounds(&self) -> TitlePixelBounds {
        let Rect { min, max } = self.outline.px_bounds(self.factor, self.glyph.position);
        TitlePixelBounds {
            left: min.x as i32,
            top: min.y as i32,
            right: max.x as i32,
            bottom: max.y as i32,
        }
    }

    /// The whole glyph and the pixels it is drawn on.
    #[must_use]
    pub fn whole(self) -> (OutlinedGlyph, TitlePixelBounds) {
        let bounds = self.bounds();
        let whole = OutlinedGlyph::new(self.glyph, self.outline, self.factor);
        (whole, bounds)
    }

    /// The part of the glyph inside `area` and the pixels that is drawn on, or
    /// `None` when none is. A glyph that sticks out is cut to the area first,
    /// so drawing it never takes more memory than the area.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn within(self, area: TitlePixelBounds) -> Option<(OutlinedGlyph, TitlePixelBounds)> {
        let bounds = self.bounds();
        let part = bounds.shared(area)?;
        if part == bounds {
            return Some(self.whole());
        }
        let origin = point(part.left as f32, part.top as f32);
        let size = point(
            (part.right - part.left) as f32,
            (part.bottom - part.top) as f32,
        );
        let from = self.glyph.position - origin;
        let place = |at: Point| {
            point(
                from.x + at.x * self.factor.horizontal,
                from.y - at.y * self.factor.vertical,
            )
        };
        let mut lines = Vec::new();
        for curve in &self.outline.curves {
            let drawn = match *curve {
                OutlineCurve::Line(a, b) => flattened([a, b].map(place)),
                OutlineCurve::Quad(a, b, c) => flattened([a, b, c].map(place)),
                OutlineCurve::Cubic(a, b, c, d) => flattened([a, b, c, d].map(place)),
            };
            for ends in drawn.windows(2) {
                push_line_within(ends[0], ends[1], size, &mut lines);
            }
        }
        // The outline is in pixels now, which still count upwards.
        let cut = OutlinedGlyph::new(
            Glyph {
                position: origin,
                ..self.glyph
            },
            Outline {
                bounds: Rect {
                    min: point(0.0, 0.0),
                    max: point(size.x, -size.y),
                },
                curves: lines,
            },
            PxScaleFactor {
                horizontal: 1.0,
                vertical: 1.0,
            },
        );
        Some((cut, part))
    }
}

/// A curve as points along it, as close together as the rasterizer puts them.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn flattened<const N: usize>(curve: [Point; N]) -> Vec<Point> {
    let bend = curve
        .windows(3)
        .map(|at| {
            let (x, y) = (
                at[0].x - 2.0 * at[1].x + at[2].x,
                at[0].y - 2.0 * at[1].y + at[2].y,
            );
            x * x + y * y
        })
        .fold(0.0, f32::max);
    let steps = if bend < 0.333 {
        1
    } else {
        1 + (3.0 * bend).sqrt().sqrt() as usize
    };
    let along = |step: usize| {
        let share = step as f32 / steps as f32;
        let mut points = curve;
        for left in (1..N).rev() {
            for at in 0..left {
                let way = points[at + 1] - points[at];
                points[at] += point(way.x * share, way.y * share);
            }
        }
        points[0]
    };
    let ends = [curve[0], curve[N - 1]];
    std::iter::once(ends[0])
        .chain((1..steps).map(along))
        .chain([ends[1]])
        .collect()
}

/// Add a line of an outline, with what lies outside `0..size` pushed onto the
/// nearest side. The outline stays closed and covers the same pixels inside.
fn push_line_within(from: Point, to: Point, size: Point, lines: &mut Vec<OutlineCurve>) {
    let way = to - from;
    let mut cuts = [0.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let sides = [
        (from.x, way.x, 0.0),
        (from.x, way.x, size.x),
        (from.y, way.y, 0.0),
        (from.y, way.y, size.y),
    ];
    for (cut, (start, way, side)) in cuts[1..].iter_mut().zip(sides) {
        let share = (side - start) / way;
        if share > 0.0 && share < 1.0 {
            *cut = share;
        }
    }
    cuts.sort_unstable_by(f32::total_cmp);
    let inside = |share: f32| {
        let at = if share < 1.0 {
            from + point(way.x * share, way.y * share)
        } else {
            to
        };
        // Outlines count upwards.
        point(at.x.clamp(0.0, size.x), -at.y.clamp(0.0, size.y))
    };
    for part in cuts.windows(2) {
        let (start, end) = (inside(part[0]), inside(part[1]));
        // A level line covers nothing.
        if (start.y - end.y).abs() > f32::EPSILON {
            lines.push(OutlineCurve::Line(start, end));
        }
    }
}

fn area(bounds: TitlePixelBounds) -> i64 {
    i64::from(bounds.right - bounds.left) * i64::from(bounds.bottom - bounds.top)
}

/// What one frame of a title draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleDrawing {
    /// Every pixel of the frame it may touch, or `None` when it draws nothing.
    pub bounds: Option<TitlePixelBounds>,
    /// How much of the text shows, from 0 to 1. Letters that are faint, small
    /// or off the frame count for less.
    pub shown: f32,
    /// Whether a move is under way.
    pub moving: bool,
}

/// What a title draws on a frame of this size, moves included, or `None` when
/// it cannot be laid out there. Reads the title as one frame, so evaluate it
/// first. At rest it is the block the layout keeps for the text.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn title_drawing(title: &Title, size: (u32, u32)) -> Option<TitleDrawing> {
    let layout = &title_layout(title, size)?;
    if title.text_pieces(&layout.lines).is_none() {
        return Some(TitleDrawing {
            bounds: Some(layout.visual_bounds),
            shown: 1.0,
            moving: false,
        });
    }
    let edge = title_edge_pixels(title, layout).unwrap_or(0);
    let frame = TitlePixelBounds {
        left: 0,
        top: 0,
        right: i32::try_from(size.0).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.1).unwrap_or(i32::MAX),
    };
    let mut bounds = title.background_scrim.then_some(layout.visual_bounds);
    let (mut shown, mut letters) = (0.0, 0);
    for piece in title_pieces(title, layout, size.0) {
        letters += piece.letters;
        let strength = piece.opacity * (piece.scale * piece.scale).min(1.0);
        for glyph in &piece.glyphs {
            let drawn = glyph.bounds();
            let on_frame = drawn.shared(frame).map_or(0, area);
            shown += strength * on_frame as f32 / area(drawn).max(1) as f32;
            if let Some(reach) = drawn.grown(edge).shared(frame) {
                bounds = Some(bounds.map_or(reach, |all| all.joined(reach)));
            }
        }
    }
    // The scrim contributes to the bounds, but a dark scrim over black
    // cannot stand in for the letters when choosing a frame to measure.
    let shown = (shown / letters.max(1) as f32).min(1.0);
    Some(TitleDrawing {
        bounds,
        shown,
        moving: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KeyframeInterpolation, Lettering, TextMove, TextOffsets, TextOrder, TextUnit};

    const SIZE: (u32, u32) = (640, 360);

    fn moving(text: &str, offsets: TextOffsets) -> Title {
        let entrance = TextMove {
            unit: TextUnit::Letter,
            order: TextOrder::Forwards,
            delay_hundredths: 0,
            length_frames: 10,
            offsets,
            easing: KeyframeInterpolation::Linear,
        };
        let title = Title {
            text: text.to_owned(),
            background_scrim: false,
            lettering: Some(Box::new(Lettering {
                entrance: Some(entrance),
                ..Lettering::default()
            })),
            ..Title::default()
        };
        title.evaluated_at(TimeCode(0), TimeCode(60))
    }

    fn glyphs(title: &Title) -> impl Iterator<Item = TitleGlyph> {
        let layout = title_layout(title, SIZE).unwrap();
        let pieces = title_pieces(title, &layout, SIZE.0);
        pieces.into_iter().flat_map(|piece| piece.glyphs)
    }

    /// Coverage by frame pixel.
    fn drawn((glyph, bounds): (OutlinedGlyph, TitlePixelBounds)) -> Vec<((i32, i32), f32)> {
        let mut pixels = Vec::new();
        glyph.draw(|x, y, coverage| {
            let at = |low: i32, by: u32| low + i32::try_from(by).unwrap();
            pixels.push(((at(bounds.left, x), at(bounds.top, y)), coverage.min(1.0)));
        });
        assert_eq!(i64::try_from(pixels.len()).unwrap(), area(bounds));
        pixels
    }

    /// A cut glyph covers the pixels of the area as the whole one does,
    /// wherever the area cuts it.
    #[test]
    fn a_cut_glyph_is_the_same_part_of_the_whole() {
        let offsets = TextOffsets {
            scale_percent: 400,
            rotation_centidegrees: 2_500,
            ..TextOffsets::REST
        };
        let title = moving("R&%8", offsets);
        let mut cuts = 0;
        for place in 0..glyphs(&title).count() {
            let glyph = || glyphs(&title).nth(place).unwrap();
            let whole = glyph().bounds();
            let (wide, high) = (whole.right - whole.left, whole.bottom - whole.top);
            let all: std::collections::BTreeMap<_, _> =
                drawn(glyph().whole()).into_iter().collect();
            for (left, top, right, bottom) in [
                (wide / 3, high / 3, wide * 2 / 3, high * 2 / 3),
                (-5, high / 2, wide / 2, high + 5),
                (wide / 2, -5, wide + 5, high / 2),
                (wide / 2, high / 2, wide / 2 + 1, high / 2 + 1),
                (-5, -5, wide + 5, high + 5),
            ] {
                let part = TitlePixelBounds {
                    left: whole.left + left,
                    top: whole.top + top,
                    right: whole.left + right,
                    bottom: whole.top + bottom,
                };
                for (at, coverage) in drawn(glyph().within(part).unwrap()) {
                    let expected = all[&at];
                    assert!(
                        (coverage - expected).abs() < 0.02,
                        "{at:?} {coverage} {expected}"
                    );
                    cuts += 1;
                }
            }
            let beside = TitlePixelBounds {
                left: whole.right,
                right: whole.right + 9,
                ..whole
            };
            assert!(glyph().within(beside).is_none());
        }
        assert!(cuts > 10_000);
    }

    #[test]
    fn what_shows_counts_for_faint_small_and_absent_letters() {
        let shown = |offsets| title_drawing(&moving("HHHH", offsets), SIZE).unwrap();
        let still = shown(TextOffsets {
            x_hundredths: 1,
            ..TextOffsets::REST
        });
        assert!(still.moving && still.shown > 0.99);
        let faint = shown(TextOffsets {
            opacity_percent: 25,
            ..TextOffsets::REST
        });
        assert!((faint.shown - 0.25).abs() < 0.01, "{faint:?}");
        let small = shown(TextOffsets {
            scale_percent: 50,
            ..TextOffsets::REST
        });
        assert!((small.shown - 0.25).abs() < 0.01, "{small:?}");
        for absent in [
            TextOffsets {
                opacity_percent: 0,
                ..TextOffsets::REST
            },
            TextOffsets {
                scale_percent: 0,
                ..TextOffsets::REST
            },
            TextOffsets {
                x_hundredths: 2_000,
                ..TextOffsets::REST
            },
        ] {
            let absent = shown(absent);
            assert_eq!((absent.bounds, absent.shown), (None, 0.0));
        }
    }
}
