//! Letters on their way to or from their place.
//!
//! A moving letter is drawn from its outline, turned and scaled around the
//! middle of its unit, so it stays sharp at every size. A letter in its place
//! never comes through here.

use ab_glyph::{
    Font, FontArc, Glyph, GlyphId, OutlineCurve, OutlinedGlyph, Point, PxScaleFont, Rect,
    ScaleFont, point,
};
use kinewright_core::{TextPiece, TextPose, TitleAlignment, letter_starts};

use super::{Canvas, blend_pixel, draw_letter};

/// One character where the layout puts it on its line.
pub(super) struct Placed {
    pub character: char,
    pub id: GlyphId,
    pub x: f32,
    pub end: f32,
}

/// Lay out one line from `left`, with `spacing` pixels between its letters.
pub(super) fn place_line(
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

/// How one unit is drawn on its way: turned and scaled around `center`, then
/// moved by `shift`, in pixels.
#[derive(Clone, Copy)]
pub(super) struct Placement {
    center: Point,
    shift: Point,
    scale: f32,
    /// Sine and cosine of the clockwise turn.
    turn: (f32, f32),
    pub opacity: f32,
}

/// Where the units of a line are, by character. `None` is in its place.
pub(super) fn placements(
    pieces: &[TextPiece],
    line: usize,
    placed: &[Placed],
    baseline: f32,
    font: &PxScaleFont<&FontArc>,
    alignment: TitleAlignment,
) -> Vec<Option<Placement>> {
    let mut placements = vec![None; placed.len()];
    let (Some(first), Some(last)) = (placed.first(), placed.last()) else {
        return placements;
    };
    // Letters spread away from the side their line is held at.
    let anchor = match alignment {
        TitleAlignment::Left => first.x,
        TitleAlignment::Center => f32::midpoint(first.x, last.end),
        TitleAlignment::Right => last.end,
    };
    let middle = baseline - f32::midpoint(font.ascent(), font.descent());
    let size = font.scale().y;
    for piece in pieces.iter().filter(|piece| piece.line == line) {
        let Some(pose) = piece.pose else {
            continue;
        };
        let unit = piece.characters.clone();
        let center = point(
            f32::midpoint(placed[unit.start].x, placed[unit.end - 1].end),
            middle,
        );
        let TextPose {
            x,
            y,
            scale,
            rotation,
            opacity,
            spread,
        } = pose;
        placements[unit].fill(Some(Placement {
            center,
            shift: point(x * size + spread * (center.x - anchor), y * size),
            scale,
            turn: rotation.sin_cos(),
            opacity,
        }));
    }
    placements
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

    /// The glyph's outline where this puts it, or `None` with nothing to draw.
    fn outline(self, font: &PxScaleFont<&FontArc>, glyph: &Glyph) -> Option<OutlinedGlyph> {
        if self.scale <= 0.0 || self.opacity <= 0.0 {
            return None;
        }
        let mut outline = font.font.outline(glyph.id)?;
        let factor = font.scale_factor();
        let origin = self.apply(glyph.position);
        // The rasterizer scales font units, so the turn is made in those.
        let turned = |at: Point| {
            let drawn = point(
                glyph.position.x + at.x * factor.horizontal,
                glyph.position.y - at.y * factor.vertical,
            );
            let drawn = self.apply(drawn) - origin;
            point(drawn.x / factor.horizontal, -drawn.y / factor.vertical)
        };
        let mut low = point(f32::MAX, f32::MAX);
        let mut high = point(f32::MIN, f32::MIN);
        let mut moved = |at: &mut Point| {
            *at = turned(*at);
            low = point(low.x.min(at.x), low.y.min(at.y));
            high = point(high.x.max(at.x), high.y.max(at.y));
        };
        for curve in &mut outline.curves {
            match curve {
                OutlineCurve::Line(a, b) => [a, b].into_iter().for_each(&mut moved),
                OutlineCurve::Quad(a, b, c) => [a, b, c].into_iter().for_each(&mut moved),
                OutlineCurve::Cubic(a, b, c, d) => [a, b, c, d].into_iter().for_each(&mut moved),
            }
        }
        if outline.curves.is_empty() {
            return None;
        }
        // Font units count upwards, so the top edge has the larger value.
        outline.bounds = Rect {
            min: point(low.x, high.y),
            max: point(high.x, low.y),
        };
        let glyph = Glyph {
            position: origin,
            ..glyph.clone()
        };
        Some(OutlinedGlyph::new(glyph, outline, factor))
    }
}

/// Draw one glyph on its way. `outline` is the width of a caption's edge.
pub(super) fn draw_moving(
    canvas: &mut Canvas<'_>,
    font: &PxScaleFont<&FontArc>,
    glyph: &Glyph,
    placement: Placement,
    color: [u8; 4],
    outline: Option<i32>,
) {
    let Some(drawn) = placement.outline(font, glyph) else {
        return;
    };
    if placement.opacity >= 1.0 {
        draw_letter(canvas, &drawn, color, outline);
        return;
    }
    // A letter and its edge fade as one, so they are drawn whole first.
    let reach = outline.unwrap_or(0);
    let Some(mut layer) = canvas.part(drawn.px_bounds(), reach) else {
        return;
    };
    draw_letter(&mut layer.canvas(), &drawn, color, outline);
    layer.blend_onto(canvas, placement.opacity);
}

/// A transparent part of the frame, to draw something on by itself.
pub(super) struct Layer {
    rgba: Vec<u8>,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl Layer {
    fn canvas(&mut self) -> Canvas<'_> {
        Canvas {
            rgba: &mut self.rgba,
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn blend_onto(&self, canvas: &mut Canvas<'_>, opacity: f32) {
        let mut pixels = self.rgba.as_chunks::<4>().0.iter();
        for y in self.top..self.top + self.height {
            for x in self.left..self.left + self.width {
                let Some(&[r, g, b, a]) = pixels.next() else {
                    return;
                };
                let alpha = (f32::from(a) * opacity).round() as u8;
                if alpha > 0
                    && let Some(pixel) = canvas.pixel(x, y)
                {
                    blend_pixel(pixel, [r, g, b, alpha]);
                }
            }
        }
    }
}

impl Canvas<'_> {
    /// The part of this canvas within `reach` of `bounds`, if any is on it.
    #[allow(clippy::cast_possible_truncation)]
    fn part(&self, bounds: Rect, reach: i32) -> Option<Layer> {
        let left = (bounds.min.x.floor() as i32 - reach).max(self.left);
        let top = (bounds.min.y.floor() as i32 - reach).max(self.top);
        let right = (bounds.max.x.ceil() as i32 + reach).min(self.left + self.width);
        let bottom = (bounds.max.y.ceil() as i32 + reach).min(self.top + self.height);
        let (width, height) = (right - left, bottom - top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let bytes = usize::try_from(i64::from(width) * i64::from(height) * 4).ok()?;
        Some(Layer {
            rgba: vec![0; bytes],
            left,
            top,
            width,
            height,
        })
    }
}
