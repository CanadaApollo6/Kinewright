//! What the compositor needs to draw one shape clip: its geometry in the
//! pixels of the raster it is drawn at, and the way back from a screen pixel
//! to a place on the shape. `shape.wgsl` does the rest.

use kinewright_core::{
    ARROW_HEAD_LENGTH, ARROW_HEAD_WIDTH, Effect, LineEnd, MediaError, ShapeKind, ShapeLook,
    SolidColor, length_in,
};

use crate::{
    color_pipeline::{GradeDomain, decode_srgb},
    compositor::LayerParams,
};

const MAX_CORNERS: usize = *kinewright_core::POLYGON_SIDES.end() as usize;
/// Room around the shape for its smoothed edge, in screen pixels.
const EDGE_MARGIN: f64 = 1.5;

const CORNERS: f64 = 0.0;
const ELLIPSE: f64 = 1.0;
const LINE: f64 = 2.0;
const NOTHING: f64 = 3.0;

type Vec4 = [f32; 4];

/// A rectangle's corners, clockwise from the top left.
const SQUARE: [[f64; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];

/// `ShapeParams` of `shape.wgsl`, field for field.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ShapeParams {
    pub row_x: Vec4,
    pub row_y: Vec4,
    pub kind: Vec4,
    pub measure: Vec4,
    pub outline: Vec4,
    pub fill: Vec4,
    pub outline_color: Vec4,
    pub corners: [Vec4; MAX_CORNERS],
    pub sides: [Vec4; MAX_CORNERS],
}

impl ShapeParams {
    /// The shape was laid out at the original raster size. The vertex
    /// transform includes the padding for blur or halos, so the inverse
    /// expects pixel positions in that raster, scaled to the same canvas.
    pub(crate) fn on_canvas(mut self, frame: (u32, u32), target: (u32, u32)) -> Self {
        if frame != target {
            let x = single(f64::from(frame.0) / f64::from(target.0));
            let y = single(f64::from(frame.1) / f64::from(target.1));
            for row in [&mut self.row_x, &mut self.row_y] {
                row[0] *= x;
                row[1] *= y;
            }
        }
        self
    }

    pub(crate) fn in_domain(mut self, domain: GradeDomain) -> Result<Self, MediaError> {
        for color in [&mut self.fill, &mut self.outline_color] {
            let [r, g, b, alpha] = *color;
            let [r, g, b] = domain.insert_graphic([r, g, b])?;
            *color = [r, g, b, alpha];
        }
        Ok(self)
    }

    pub(crate) const BYTES: usize = (7 + 2 * MAX_CORNERS) * size_of::<Vec4>();

    /// A shape in a raster of this size, looking as `effects` say and placed as
    /// `layer` does.
    pub(crate) fn new(
        kind: ShapeKind,
        effects: &[Effect],
        layer: &LayerParams,
        frame: (u32, u32),
    ) -> Self {
        let look = &ShapeLook::of(effects);
        let size = [frame.0, frame.1].map(f64::from);
        let mut rows = Inverse::of(layer, size);
        if let Some(crop) = layer.reframe(frame) {
            // The inverse lands in centred layer pixels. Map those pixels
            // and their footprints back into the selected source interval.
            let visible = f64::from(crop.visible);
            let centre = f64::from(crop.start) + visible * 0.5;
            let row = &mut rows.0[crop.axis];
            *row = row.map(|value| value * visible);
            row[2] += (centre - 0.5) * size[crop.axis];

            // The crop fills exactly the layer quad, even when a transform
            // would bring discarded parts of the shape back into view.
            let mut shape = Self::placed(kind, look, &rows, frame, 0.0);
            shape.row_x[3] = 1.0;
            shape.row_y[3] = 1.0;
            return shape;
        }
        // A dip to a colour covers the frame, as it does for a title.
        let least = if layer.fade_mix > 0.0 { 1.0 } else { 0.0 };
        Self::placed(kind, look, &rows, frame, least)
    }

    /// The same with the way back from the screen given, and a quad that covers
    /// at least this much of the frame.
    fn placed(
        kind: ShapeKind,
        look: &ShapeLook,
        rows: &Inverse,
        frame: (u32, u32),
        least: f64,
    ) -> Self {
        let mut geometry = Geometry::of(kind, look, frame);
        let size = [frame.0, frame.1].map(f64::from);
        let extent = [0, 1].map(|axis| rows.quad(&geometry, size, axis).max(least));
        let row = |axis: usize| {
            let [x, y, shift] = rows.0[axis];
            vec4([x, y, shift, extent[axis]])
        };
        geometry.params.row_x = row(0);
        geometry.params.row_y = row(1);
        let opaque = |color: SolidColor| [color.r, color.g, color.b].map(linear);
        let [r, g, b] = opaque(look.fill);
        geometry.params.fill = [r, g, b, single(share(look.fill_opacity))];
        let [r, g, b] = opaque(look.outline);
        geometry.params.outline_color = [r, g, b, 1.0];
        geometry.params
    }

    pub(crate) fn as_bytes(&self) -> [u8; Self::BYTES] {
        let head = [
            self.row_x,
            self.row_y,
            self.kind,
            self.measure,
            self.outline,
            self.fill,
            self.outline_color,
        ];
        let words = (head.iter()).chain(&self.corners).chain(&self.sides);
        let mut bytes = [0; Self::BYTES];
        for (slot, value) in (bytes.as_chunks_mut::<4>().0.iter_mut()).zip(words.flatten()) {
            *slot = value.to_ne_bytes();
        }
        bytes
    }
}

/// The linear working value of a stored colour channel, as a solid has it.
fn linear(channel: u8) -> f32 {
    decode_srgb(f32::from(channel) / 255.0)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the shader computes in single precision"
)]
const fn single(value: f64) -> f32 {
    value as f32
}

const fn vec4([a, b, c, d]: [f64; 4]) -> Vec4 {
    [single(a), single(b), single(c), single(d)]
}

fn share(basis_points: i64) -> f64 {
    f64::from(i32::try_from(basis_points).unwrap_or(10_000)) / 10_000.0
}

/// Screen pixels to the shape's own, whose zero is the middle of the frame:
/// two rows, each with its shift. Any turn, stretch or slant will do.
struct Inverse([[f64; 3]; 2]);

#[derive(Clone, Copy)]
pub(crate) struct ShapeExtent {
    /// Visible overhang as a fraction of the picture. A negative value
    /// leaves that much room for the filter inside the picture.
    pub extra: f64,
    /// Whether placement samples past the outermost texel centre.
    pub border: bool,
}

/// Where the frame and its halo can see the shape, before blur.
/// A Reframe crop gives the shape a fixed boundary instead.
pub(crate) fn overhang(
    kind: ShapeKind,
    effects: &[Effect],
    layer: &LayerParams,
    frame: (u32, u32),
    halo: [u32; 4],
) -> Option<[ShapeExtent; 2]> {
    if layer.reframe(frame).is_some() {
        return None;
    }
    let drawn = ShapeLook::of(effects).size_in(kind, frame);
    let size = [frame.0, frame.1].map(f64::from);
    if layer.pinned() {
        return Some([0, 1].map(|axis| ShapeExtent {
            extra: drawn[axis] / size[axis] * 0.5 - 0.5,
            border: drawn[axis] >= size[axis],
        }));
    }
    let [left, right, top, bottom] = halo.map(f64::from);
    let rows = Inverse::of(layer, size);
    let mut far = [0.0_f64; 2];
    for x in [-left, size[0] + right] {
        for y in [-top, size[1] + bottom] {
            for (extent, [a, b, shift]) in far.iter_mut().zip(rows.0) {
                *extent = extent.max((a * x + b * y + shift).abs());
            }
        }
    }
    Some([0, 1].map(|axis| {
        let [a, b, _] = rows.0[axis];
        // The outermost pixel centres lie half a step in along each frame axis.
        let centre = far[axis] - f64::midpoint(a.abs(), b.abs());
        ShapeExtent {
            extra: far[axis].min(drawn[axis] * 0.5) / size[axis] - 0.5,
            border: centre > (size[axis] - 1.0) * 0.5,
        }
    }))
}

/// Continuous program pixels to centred layer pixels, before crop and reframe.
pub(crate) fn inverse_rows(layer: &LayerParams, size: [f64; 2]) -> [[f64; 3]; 2] {
    Inverse::of(layer, size).0
}

pub(crate) fn source_pixel(
    layer: &LayerParams,
    frame: (u32, u32),
    pixel: (u32, u32),
) -> Option<(u32, u32)> {
    let size = [frame.0, frame.1].map(f64::from);
    let [x, y] = [pixel.0, pixel.1].map(|v| f64::from(v) + 0.5);
    let rows = Inverse::of(layer, size);
    let [[xx, xy, _], [yx, yy, _]] = rows.0;
    if (xx * yy - xy * yx).abs() <= f64::EPSILON {
        return None;
    }
    let mut uv = [0, 1].map(|axis| {
        let [a, b, shift] = rows.0[axis];
        (a * x + b * y + shift) / size[axis] + 0.5
    });
    if layer.pinned() {
        let matrix =
            glam::DMat3::from_cols_array_2d(&layer.pin.map(|row| row.map(f64::from))).transpose();
        if matrix.determinant().abs() <= f64::EPSILON {
            return None;
        }
        let point = matrix.inverse() * glam::dvec3(uv[0], uv[1], 1.);
        if point.z <= 0. {
            return None;
        }
        uv = [point.x / point.z, point.y / point.z];
    }
    let [left, right, top, bottom] = layer.crop_insets().map(f64::from);
    if uv[0] < left || uv[0] > 1.0 - right || uv[1] < top || uv[1] > 1.0 - bottom {
        return None;
    }
    if let Some(window) = layer.reframe(frame) {
        uv[window.axis] = f64::from(window.start) + uv[window.axis] * f64::from(window.visible);
    }
    let point = glam::DVec2::from_array(uv) * glam::DVec2::from_array(size);
    let texel = point.floor().as_uvec2();
    (texel.x < frame.0 && texel.y < frame.1).then_some((texel.x, texel.y))
}

impl Inverse {
    /// This undoes the vertex stage's transform.
    fn of(layer: &LayerParams, [width, height]: [f64; 2]) -> Self {
        let scale = [layer.scale_x, layer.scale_y].map(f64::from);
        if scale.contains(&0.0) {
            // The quad has no area, so no pixel ever asks.
            return Self([[0.0; 3]; 2]);
        }
        let (sin, cos) = f64::from(layer.rotation).sin_cos();
        let linear = [
            [cos / scale[0], sin / scale[0]],
            [-sin / scale[1], cos / scale[1]],
        ];
        let anchor = [
            (f64::from(layer.anchor_x) - 0.5) * width,
            (f64::from(layer.anchor_y) - 0.5) * height,
        ];
        // Where the anchor lands on the screen.
        let landed = [
            anchor[0] + (f64::from(layer.offset_x) + 1.0) * width / 2.0,
            anchor[1] + (f64::from(layer.offset_y) + 1.0) * height / 2.0,
        ];
        let own = Self([0, 1].map(|axis| {
            let [x, y] = linear[axis];
            [x, y, anchor[axis] - x * landed[0] - y * landed[1]]
        }));
        if layer.carrier_on == 0.0 {
            return own;
        }
        // Undo the parents in clip space before applying the shape's own
        // inverse. Three corners determine the affine map in pixel units.
        let corner = |point| {
            let [x, y] = crate::carrier::uncarried(layer.carrier, point)?;
            let pixel = [(x + 1.0) * width * 0.5, (1.0 - y) * height * 0.5];
            Some(
                own.0
                    .map(|[a, b, shift]| a * pixel[0] + b * pixel[1] + shift),
            )
        };
        let [Some(zero), Some(right), Some(bottom)] =
            [[-1.0, 1.0], [1.0, 1.0], [-1.0, -1.0]].map(corner)
        else {
            return Self([[0.0; 3]; 2]);
        };
        Self([0, 1].map(|axis| {
            [
                (right[axis] - zero[axis]) / width,
                (bottom[axis] - zero[axis]) / height,
                zero[axis],
            ]
        }))
    }

    /// How much of the raster's width or height the shape and its edge need.
    fn quad(&self, geometry: &Geometry, size: [f64; 2], axis: usize) -> f64 {
        let [x, y, _] = self.0[axis];
        (geometry.size[axis] + 2.0 * EDGE_MARGIN * x.hypot(y)) / size[axis]
    }
}

struct Geometry {
    params: ShapeParams,
    /// The width and height of all it draws.
    size: [f64; 2],
}

impl Geometry {
    fn of(kind: ShapeKind, look: &ShapeLook, frame: (u32, u32)) -> Self {
        let size = look.size_in(kind, frame);
        let thickness = length_in(look.outline_width, frame);
        let drawn = share(look.drawn);
        let shape = match kind {
            _ if size.contains(&0.0) => None,
            ShapeKind::Line { start, end } => line([start, end], size[0], thickness, drawn),
            ShapeKind::Ellipse => Some(ellipse(size, thickness, drawn)),
            ShapeKind::Rectangle | ShapeKind::Polygon { .. } => {
                Some(rounded(kind, size, look, frame))
            }
        };
        let nothing = || ShapeParams {
            kind: vec4([NOTHING, 0.0, 0.0, 0.0]),
            ..ShapeParams::default()
        };
        Self {
            size: if shape.is_some() { size } else { [0.0; 2] },
            params: shape.unwrap_or_else(nothing),
        }
    }
}

/// A rectangle or polygon with each corner rounded by the look's radius, or by
/// the largest one that fits.
fn rounded(kind: ShapeKind, size: [f64; 2], look: &ShapeLook, frame: (u32, u32)) -> ShapeParams {
    let points: Vec<[f64; 2]> = (kind.corners().iter())
        .map(|[x, y]| [x * size[0] / 2.0, y * size[1] / 2.0])
        .collect();
    let count = points.len();
    let sides: Vec<([f64; 2], f64)> = (0..count)
        .map(|index| {
            let (from, to) = (points[index], points[(index + 1) % count]);
            let along = [to[0] - from[0], to[1] - from[1]];
            let length = along[0].hypot(along[1]);
            ([along[1] / length, -along[0] / length], length)
        })
        .collect();
    let before = |index: usize| (index + count - 1) % count;
    // How far the edge turns at each corner.
    let turns: Vec<f64> = (0..count)
        .map(|index| {
            let (a, b) = (sides[before(index)].0, sides[index].0);
            (a[0] * b[1] - a[1] * b[0]).atan2(dot(a, b))
        })
        .collect();
    // A corner takes this much off each side it touches, for a radius of one.
    let taken = |index: usize| (turns[index] / 2.0).tan();
    let largest = kind.largest_corner_radius(size);
    let radius = length_in(look.corner_radius, frame).min(largest);

    let mut params = ShapeParams {
        kind: vec4([CORNERS, whole(count), 0.0, 0.0]),
        ..ShapeParams::default()
    };
    // Where each side starts along the edge, and how long it is.
    let mut spans = Vec::with_capacity(count);
    let mut along = 0.0;
    for index in 0..count {
        if index > 0 {
            along += radius * turns[index];
        }
        let (normal, length) = sides[index];
        let direction = [-normal[1], normal[0]];
        let left = (length - radius * (taken(index) + taken((index + 1) % count))).max(0.0);
        let middle = [0, 1].map(|axis| {
            points[index][axis] + direction[axis] * radius * taken(index) - normal[axis] * radius
        });
        params.corners[index] = vec4([middle[0], middle[1], along, radius]);
        params.sides[index] = vec4([normal[0], normal[1], dot(points[index], normal), left]);
        spans.push((along, left, dot(middle, direction)));
        along += left;
    }
    let edge = along + radius * turns[0];
    let stop = edge * share(look.drawn);
    // The side the drawn part stops on and where, or the corner and which way
    // the edge faces there.
    let on_side =
        (spans.iter()).position(|(start, left, _)| (0.0..=*left).contains(&(stop - start)));
    params.measure = if let Some(side) = on_side {
        let (start, _, from) = spans[side];
        vec4([whole(side), from + stop - start, 0.0, 0.0])
    } else {
        let corner = (1..count).find(|index| stop < spans[*index].0).unwrap_or(0);
        let end = if corner > 0 { spans[corner].0 } else { edge };
        let [x, y] = sides[corner].0;
        let (sin, cos) = ((stop - end) / radius).sin_cos();
        vec4([
            whole(MAX_CORNERS + corner),
            x * cos - y * sin,
            x * sin + y * cos,
            0.0,
        ])
    };
    params.outline = vec4([length_in(look.outline_width, frame), 0.0, stop, edge]);
    params
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn whole(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// An ellipse. Places along its edge are angles of the circle it was stretched
/// from, clockwise from the top.
fn ellipse(size: [f64; 2], thickness: f64, drawn: f64) -> ShapeParams {
    let half = size.map(|side| side / 2.0);
    let stop = ellipse_angle(half, drawn);
    let (sin, cos) = stop.sin_cos();
    ShapeParams {
        kind: vec4([ELLIPSE, 0.0, 0.0, 0.0]),
        measure: vec4([half[0], half[1], sin, -cos]),
        outline: vec4([thickness, 0.0, stop, std::f64::consts::TAU]),
        ..ShapeParams::default()
    }
}

/// The angle at which this share of an ellipse's edge has gone by.
fn ellipse_angle(half: [f64; 2], drawn: f64) -> f64 {
    const STEPS: u32 = 1_024;
    if drawn <= 0.0 {
        return 0.0;
    }
    if drawn >= 1.0 {
        return std::f64::consts::TAU;
    }
    let step = std::f64::consts::TAU / f64::from(STEPS);
    let lengths: Vec<f64> = (0..STEPS)
        .map(|index| {
            let angle = (f64::from(index) + 0.5) * step;
            (half[0] * angle.cos()).hypot(half[1] * angle.sin())
        })
        .collect();
    let mut left = lengths.iter().sum::<f64>() * drawn;
    let mut angle = 0.0;
    for length in lengths {
        if left <= length {
            return angle + step * left / length;
        }
        left -= length;
        angle += step;
    }
    std::f64::consts::TAU
}

/// A line from left to right, drawn up to a share of its length. An arrow head
/// at its end moves along with the part that is drawn.
fn line(ends: [LineEnd; 2], length: f64, thickness: f64, drawn: f64) -> Option<ShapeParams> {
    let there = length * drawn;
    if there <= 0.0 {
        return None;
    }
    let units = |count: i64| f64::from(i32::try_from(count).unwrap_or(0)) * thickness;
    let heads = [0, 1].map(|end| f64::from(u8::from(ends[end] == LineEnd::Arrow)));
    let full = units(ARROW_HEAD_LENGTH) * (heads[0] + heads[1]);
    // Heads that do not fit yet are drawn smaller, with no line behind them.
    let scale = if full > there { there / full } else { 1.0 };
    let head = units(ARROW_HEAD_LENGTH) * scale;
    let half_width = units(ARROW_HEAD_WIDTH) * scale / 2.0;
    let (from, to) = (-length / 2.0, there - length / 2.0);
    let mut params = ShapeParams {
        kind: vec4([LINE, 0.0, heads[0], heads[1]]),
        ..ShapeParams::default()
    };
    if scale >= 1.0 {
        // The line runs half way into a head, where the head is still wider.
        let body = [from + heads[0] * head / 2.0, to - heads[1] * head / 2.0];
        let half = [(body[1] - body[0]) / 2.0, thickness / 2.0];
        let round = [0, 1].map(|end| {
            let round = ends[end] == LineEnd::Round;
            if round { half[0].min(half[1]) } else { 0.0 }
        });
        let middle = f64::midpoint(body[0], body[1]);
        params.kind[1] = 4.0;
        for (index, [x, y]) in SQUARE.into_iter().enumerate() {
            let radius = round[usize::from(x > 0.0)];
            let center = [middle + x * (half[0] - radius), y * (half[1] - radius)];
            params.corners[index] = vec4([center[0], center[1], 0.0, radius]);
        }
        let sides = [
            [0.0, -1.0, half[1]],
            [1.0, 0.0, body[1]],
            [0.0, 1.0, half[1]],
            [-1.0, 0.0, -body[0]],
        ];
        for (index, [x, y, reach]) in sides.into_iter().enumerate() {
            params.sides[index] = vec4([x, y, reach, 0.0]);
        }
    }
    for (index, (tip, facing)) in [(from, -1.0), (to, 1.0)].into_iter().enumerate() {
        let long = half_width.hypot(head);
        let slope = [facing * half_width / long, head / long];
        params.sides[4 + 3 * index] = vec4([slope[0], slope[1], slope[0] * tip, 0.0]);
        params.sides[5 + 3 * index] = vec4([slope[0], -slope[1], slope[0] * tip, 0.0]);
        params.sides[6 + 3 * index] = vec4([-facing, 0.0, head - facing * tip, 0.0]);
    }
    Some(params)
}

#[cfg(test)]
mod tests;
