//! Drawing the letters of a title, in their place or on their way.
//!
//! Each glyph is rasterized once, and its dark edge is stamped from that.
//! Nothing outside the canvas is rasterized for a letter on its way.

use kinewright_core::{TitleGlyph, TitlePiece, TitlePixelBounds};

const EDGE_COLOR: [u8; 4] = [0x05, 0x07, 0x0A, 224];

/// The part of a frame that something is drawn on, in the frame's pixels.
pub(super) struct Canvas<'a> {
    pub rgba: &'a mut [u8],
    pub bounds: TitlePixelBounds,
}

impl Canvas<'_> {
    /// The pixels from `left` to `right` in row `y`, all on the canvas.
    fn row(&mut self, y: i32, left: i32, right: i32) -> &mut [[u8; 4]] {
        let wide = length(self.bounds.left, self.bounds.right);
        let start = length(self.bounds.top, y) * wide + length(self.bounds.left, left);
        &mut self.rgba.as_chunks_mut::<4>().0[start..start + length(left, right)]
    }
}

/// How the letters of one title are drawn, with buffers to draw them in.
pub(super) struct Ink {
    color: [u8; 4],
    /// How far the dark edge of a caption reaches, in pixels.
    edge: Option<i32>,
    /// One glyph's alpha as an edge, then as a letter.
    stamp: Vec<[u8; 2]>,
    layer: Vec<u8>,
}

impl Ink {
    pub(super) const fn new(color: [u8; 4], edge: Option<i32>) -> Self {
        Self {
            color,
            edge,
            stamp: Vec::new(),
            layer: Vec::new(),
        }
    }

    /// The bytes its buffers hold.
    #[cfg(test)]
    pub(super) const fn memory(&self) -> usize {
        self.stamp.capacity() * 2 + self.layer.capacity()
    }

    pub(super) fn draw(&mut self, canvas: &mut Canvas<'_>, piece: TitlePiece) {
        if piece.opacity >= 1.0 {
            for glyph in piece.glyphs {
                self.draw_glyph(canvas, glyph, piece.moving);
            }
            return;
        }
        // Letters and their edges fade as one, so they are drawn whole first.
        let reach = self.edge.unwrap_or(0);
        let Some(bounds) = piece
            .glyphs
            .iter()
            .filter_map(|glyph| glyph.bounds().grown(reach).shared(canvas.bounds))
            .reduce(TitlePixelBounds::joined)
        else {
            return;
        };
        let mut rgba = std::mem::take(&mut self.layer);
        let wide = length(bounds.left, bounds.right);
        empty(&mut rgba, wide * length(bounds.top, bounds.bottom) * 4, 0);
        let mut layer = Canvas {
            rgba: &mut rgba,
            bounds,
        };
        for glyph in piece.glyphs {
            self.draw_glyph(&mut layer, glyph, piece.moving);
        }
        for y in bounds.top..bounds.bottom {
            let under = canvas.row(y, bounds.left, bounds.right);
            for (under, &over) in under
                .iter_mut()
                .zip(&*layer.row(y, bounds.left, bounds.right))
            {
                let [r, g, b, a] = over;
                blend_pixel(under, [r, g, b, alpha(piece.opacity, a)]);
            }
        }
        self.layer = rgba;
    }

    /// Draw a glyph over its dark edge, when it has one.
    fn draw_glyph(&mut self, canvas: &mut Canvas<'_>, glyph: TitleGlyph, moving: bool) {
        let reach = self.edge.unwrap_or(0);
        // The edge brings in pixels from this far outside the canvas.
        let near = canvas.bounds.grown(reach);
        if glyph.bounds().shared(near).is_none() {
            return;
        }
        // Only a letter on its way can be far larger than the canvas.
        let drawn = if moving {
            glyph.within(near)
        } else {
            Some(glyph.whole())
        };
        let Some((drawn, stamp)) = drawn else {
            return;
        };
        let wide = length(stamp.left, stamp.right);
        let size = wide * length(stamp.top, stamp.bottom);
        empty(&mut self.stamp, size, [0; 2]);
        drawn.draw(|x, y, coverage| {
            let place = usize::try_from(y)
                .unwrap_or(usize::MAX)
                .saturating_mul(wide)
                + usize::try_from(x).unwrap_or(usize::MAX);
            if let Some(shown) = self.stamp.get_mut(place) {
                *shown = [EDGE_COLOR[3], self.color[3]].map(|full| alpha(coverage, full));
            }
        });
        let Some(area) = stamp.grown(reach).shared(canvas.bounds) else {
            return;
        };
        let shown = |x: i32, y: i32| {
            if x < stamp.left || x >= stamp.right || y < stamp.top || y >= stamp.bottom {
                return [0; 2];
            }
            self.stamp[length(stamp.top, y) * wide + length(stamp.left, x)]
        };
        let [r, g, b, _] = self.color;
        let [edge_r, edge_g, edge_b, _] = EDGE_COLOR;
        for y in area.top..area.bottom {
            let row = canvas.row(y, area.left, area.right);
            for (x, pixel) in (area.left..).zip(row) {
                let letter = shown(x, y)[1];
                if letter < u8::MAX && reach > 0 {
                    for (across, down) in [
                        (-reach, -reach),
                        (0, -reach),
                        (reach, -reach),
                        (-reach, 0),
                        (reach, 0),
                        (-reach, reach),
                        (0, reach),
                        (reach, reach),
                    ] {
                        let edge = shown(x - across, y - down)[0];
                        blend_pixel(pixel, [edge_r, edge_g, edge_b, edge]);
                    }
                }
                blend_pixel(pixel, [r, g, b, letter]);
            }
        }
    }
}

/// Make a buffer hold `size` values of nothing, and no room beyond the largest
/// size it was asked for.
fn empty<T: Copy>(buffer: &mut Vec<T>, size: usize, nothing: T) {
    buffer.clear();
    buffer.reserve_exact(size);
    buffer.resize(size, nothing);
}

/// The pixels from one place to a later one.
fn length(from: i32, to: i32) -> usize {
    usize::try_from(to - from).unwrap_or(0)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn alpha(share: f32, full: u8) -> u8 {
    (share * f32::from(full)).round() as u8
}

fn blend_pixel(destination: &mut [u8; 4], source: [u8; 4]) {
    let source_alpha = u32::from(source[3]);
    let destination_alpha = u32::from(destination[3]);
    if source_alpha == 0 {
        return;
    }
    if source_alpha == 255 || destination_alpha == 0 {
        *destination = source;
        return;
    }
    let inverse = 255 - source_alpha;
    let output_alpha = source_alpha + (destination_alpha * inverse + 127) / 255;
    for channel in 0..3 {
        let source_premultiplied = u32::from(source[channel]) * source_alpha;
        let destination_premultiplied =
            u32::from(destination[channel]) * destination_alpha * inverse / 255;
        destination[channel] = u8::try_from(
            (source_premultiplied + destination_premultiplied + output_alpha / 2) / output_alpha,
        )
        .unwrap_or(u8::MAX);
    }
    destination[3] = u8::try_from(output_alpha).unwrap_or(u8::MAX);
}
