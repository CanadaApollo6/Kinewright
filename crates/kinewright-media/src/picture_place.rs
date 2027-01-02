//! Where a picture lies: in a raster with room around it, and in the frame.
//!
//! A layer with a picture effect is drawn in stages, so its transform, crop and
//! mask are taken apart here: [`LayerParams::picture_only`] is what makes its
//! own picture, [`LayerParams::placed`] what puts that picture in the frame,
//! and [`Canvas`] moves either draw into a raster with margins.
use super::LayerParams;

/// A raster a stage draws into, and where the picture is in it.
#[derive(Clone)]
pub(super) struct Canvas {
    pub(super) view: wgpu::TextureView,
    pub(super) size: (u32, u32),
    /// Texels left of and above the picture.
    pub(super) margin: (u32, u32),
    /// The picture's own size.
    pub(super) picture: (u32, u32),
}

#[allow(clippy::cast_possible_truncation, reason = "positions in a texture")]
pub(super) fn single<const N: usize>(values: [f64; N]) -> [f32; N] {
    values.map(|value| value as f32)
}

/// A size's width for one of height.
pub(super) fn ratio((width, height): (u32, u32)) -> f64 {
    f64::from(width) / f64::from(height)
}

impl Canvas {
    pub(super) fn all(&self) -> [[f64; 2]; 2] {
        [[0.0; 2], [f64::from(self.size.0), f64::from(self.size.1)]]
    }

    /// A zero inset leaves the whole side of a generated shape intact.
    fn crop(&self, [left, right, top, bottom]: [f32; 4]) -> [f32; 4] {
        let (width, height) = self.picture;
        let (x, y) = self.margin;
        let (across, down) = self.size;
        let inset = |cut: f32, picture: u32, pad: u32, size: u32| {
            if cut > 0.0 {
                (f64::from(cut) * f64::from(picture) + f64::from(pad)) / f64::from(size)
            } else {
                0.0
            }
        };
        single([
            inset(left, width, x, across),
            inset(right, width, across - width - x, across),
            inset(top, height, y, down),
            inset(bottom, height, down - height - y, down),
        ])
    }

    /// The texels a crop leaves of the canvas, as the shader tests it at their
    /// centres. Never none.
    pub(super) fn part(&self, insets: [f32; 4]) -> [[f64; 2]; 2] {
        let [left, right, top, bottom] = self.crop(insets);
        let side = |start: f32, end: f32, length: u32| {
            let length = f64::from(length);
            let low = (f64::from(start) * length - 0.5)
                .ceil()
                .clamp(0.0, length - 1.0);
            let high = ((1.0 - f64::from(end)) * length + 0.5).floor();
            (low, high.clamp(low + 1.0, length))
        };
        let across = side(left, right, self.size.0);
        let down = side(top, bottom, self.size.1);
        [[across.0, down.0], [across.1, down.1]]
    }

    /// The same draw into this canvas instead of one without margins.
    pub(super) fn framed(&self, params: &LayerParams) -> LayerParams {
        if self.size == self.picture {
            return *params;
        }
        let fit = |picture: u32, margin: u32, size: u32| {
            let (picture, margin, size) = (f64::from(picture), f64::from(margin), f64::from(size));
            (picture / size, (picture + 2.0 * margin) / size - 1.0)
        };
        let (across, right) = fit(self.picture.0, self.margin.0, self.size.0);
        let (down, below) = fit(self.picture.1, self.margin.1, self.size.1);
        if params.carrier_on != 0.0 {
            // The parent acts last. Fit the result of the parent transform
            // into this canvas, leaving the child's own aspect unchanged.
            let [xx, xy, x, yx, yy, y] = params.carrier.map(f64::from);
            return LayerParams {
                carrier: single([
                    across * xx,
                    across * xy,
                    across * x + right,
                    down * yx,
                    down * yy,
                    down * y - below,
                ]),
                ..*params
            };
        }
        let anchor = params.anchor();
        // An anchor and an offset only move the draw together.
        let moved = |anchor: f64, offset: f32, scale: f64, by: f64| {
            (anchor + f64::from(offset)) * scale + by - anchor
        };
        let offset = [
            moved(anchor[0], params.offset_x, across, right),
            moved(anchor[1], params.offset_y, down, below),
        ];
        let [scale_x, scale_y, offset_x, offset_y, frame_aspect] = single([
            f64::from(params.scale_x) * across,
            f64::from(params.scale_y) * down,
            offset[0],
            offset[1],
            ratio((self.size.1, self.size.0)),
        ]);
        LayerParams {
            offset_x,
            offset_y,
            scale_x,
            scale_y,
            frame_aspect,
            ..*params
        }
    }

    /// The draw of this canvas that puts its picture where `params` would put
    /// a picture without margins.
    pub(super) fn expanded(&self, params: &LayerParams) -> LayerParams {
        if self.size == self.picture {
            return *params;
        }
        // The canvas's own corners, in the picture's -1 to 1.
        let fit = |picture: u32, margin: u32, size: u32| {
            let (picture, margin, size) = (f64::from(picture), f64::from(margin), f64::from(size));
            (size / picture, (size - 2.0 * margin) / picture - 1.0)
        };
        let across = fit(self.picture.0, self.margin.0, self.size.0);
        let down = fit(self.picture.1, self.margin.1, self.size.1);
        let anchor = params.anchor();
        let anchored = [
            (anchor[0] - across.1) / across.0,
            (anchor[1] - down.1) / down.0,
        ];
        let share = |center: f32, picture: u32, margin: u32, size: u32| {
            (f64::from(center) * f64::from(picture) + f64::from(margin)) / f64::from(size)
        };
        let mask = [
            share(
                params.mask_center_x,
                self.picture.0,
                self.margin.0,
                self.size.0,
            ),
            share(
                params.mask_center_y,
                self.picture.1,
                self.margin.1,
                self.size.1,
            ),
            f64::from(params.mask_width) / across.0,
            f64::from(params.mask_height) / down.0,
        ];
        let [mask_center_x, mask_center_y, mask_width, mask_height] = single(mask);
        let [crop_left, crop_right, crop_top, crop_bottom] = self.crop(params.crop_insets());
        let [scale_x, scale_y, anchor_x, anchor_y, offset_x, offset_y] = single([
            f64::from(params.scale_x) * across.0,
            f64::from(params.scale_y) * down.0,
            f64::midpoint(anchored[0], 1.0),
            f64::midpoint(anchored[1], 1.0),
            f64::from(params.offset_x) + anchor[0] - anchored[0],
            f64::from(params.offset_y) + anchor[1] - anchored[1],
        ]);
        if params.pinned() {
            let expand = |[x, y, z]: [f32; 3]| {
                let (x, y) = (f64::from(x), f64::from(y));
                single([
                    x * across.0,
                    y * down.0,
                    f64::from(z)
                        - x * f64::from(self.margin.0) / f64::from(self.picture.0)
                        - y * f64::from(self.margin.1) / f64::from(self.picture.1),
                ])
            };
            return LayerParams {
                pin: params.pin.map(expand),
                crop_left,
                crop_right,
                crop_top,
                crop_bottom,
                mask_center_x,
                mask_center_y,
                mask_width,
                mask_height,
                ..*params
            };
        }
        LayerParams {
            offset_x,
            offset_y,
            crop_left,
            crop_right,
            crop_top,
            crop_bottom,
            mask_center_x,
            mask_center_y,
            mask_width,
            mask_height,
            scale_x,
            scale_y,
            anchor_x,
            anchor_y,
            ..*params
        }
    }
}

/// What a layer with a picture effect asks of its parameters.
impl LayerParams {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn projection_margins(&self, picture: [u32; 2], margins: [u32; 2]) -> [u32; 2] {
        let [p, q, w] = self.pin[2].map(f64::from);
        let nearest = w + p.min(0.) + q.min(0.);
        let reach = |axis: usize, slope: f64| {
            slope.abs() * f64::from(margins[axis]) / f64::from(picture[axis])
        };
        let depth = reach(0, p) + reach(1, q);
        if depth <= nearest * 0.99 {
            return margins;
        }
        let fraction = (nearest * 0.99 / depth).max(0.);
        let shrink = |margin: u32, slope: f64| {
            if slope == 0. {
                margin
            } else {
                (fraction * f64::from(margin)) as u32
            }
        };
        [shrink(margins[0], p), shrink(margins[1], q)]
    }

    /// The layer's directions in output pixels, before its own scale. The
    /// parent rows act in clip space, where y points up and both axes span
    /// two units. Apply them after turning the layer in pixel space.
    pub(crate) fn picture_axes(&self, raster: (u32, u32)) -> [[f64; 2]; 2] {
        let (sin, cos) = f64::from(self.rotation).sin_cos();
        if self.carrier_on == 0.0 {
            return [[cos, -sin], [sin, cos]];
        }
        let [xx, xy, _, yx, yy, _] = self.carrier.map(f64::from);
        let aspect = ratio(raster);
        [[xx, -xy * aspect], [-yx / aspect, yy]]
            .map(|[x, y]| [x * cos + y * sin, y * cos - x * sin])
    }

    /// Largest magnification in any direction, including diagonals.
    pub(super) fn picture_scale(&self, raster: (u32, u32)) -> f64 {
        let [x, y] = [self.scale_x, self.scale_y].map(|v| f64::from(v.abs()));
        if self.carrier_on == 0.0 && !self.pinned() {
            return x.max(y);
        }
        let [[xx, xy], [yx, yy]] = self.picture_axes(raster);
        // A turn under a non-uniform parent can stretch a diagonal
        // more than either axis. Use the largest singular value of the
        // combined 2×2 transform.
        let [xx, xy, yx, yy] = [x * xx, y * xy, x * yx, y * yy];
        let scale = f64::midpoint((xx + yy).hypot(yx - xy), (xx - yy).hypot(yx + xy));
        if !self.pinned() {
            return scale;
        }
        scale * self.pin_edge_scale(raster).max(1.)
    }

    fn pin_edge_scale(&self, raster: (u32, u32)) -> f64 {
        let projected = |u: f64, v: f64| {
            let [x, y, depth] = self.pin.map(|row| {
                let [horizontal, vertical, offset] = row.map(f64::from);
                horizontal * u + vertical * v + offset
            });
            (x / depth, y / depth)
        };
        let aspect = ratio(raster);
        let mut longest = 0.0_f64;
        for side in [0., 1.] {
            let (left, top) = projected(0., side);
            let (right, bottom) = projected(1., side);
            longest = longest.max((right - left).hypot((bottom - top) / aspect));
            let (left, top) = projected(side, 0.);
            let (right, bottom) = projected(side, 1.);
            longest = longest.max(((right - left) * aspect).hypot(bottom - top));
        }
        longest
    }

    /// The point a transform turns and scales around, from -1 to 1, right and
    /// down.
    fn anchor(&self) -> [f64; 2] {
        [self.anchor_x, self.anchor_y].map(|share| 2.0 * f64::from(share) - 1.0)
    }

    /// Whether it lies over the frame texel for texel.
    #[allow(clippy::float_cmp, reason = "any other value moves the picture")]
    pub(super) fn sits_still(&self) -> bool {
        self.scale_x == 1.0
            && self.scale_y == 1.0
            && self.rotation == 0.0
            && self.offset_x == 0.0
            && self.offset_y == 0.0
            && self.carrier_on == 0.0
            && !self.pinned()
    }

    /// The stage that makes the layer's own picture. One whose edges fade is
    /// cut out first, so that they are the edges that are seen.
    pub(super) fn picture_only(&self, cut: bool) -> Self {
        let mut picture = Self {
            opacity: 1.0,
            fade_mix: 0.0,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            carrier_on: 0.0,
            pin: [[0.; 3]; 3],
            mask_shape: 0.0,
            coverage_on: 0.0,
            ..*self
        };
        if !cut {
            picture.crop_left = 0.0;
            picture.crop_right = 0.0;
            picture.crop_top = 0.0;
            picture.crop_bottom = 0.0;
        }
        picture
    }

    /// The layer without its fade from a colour, which covers all of it.
    pub(super) fn undipped(&self) -> Self {
        let opacity = if self.fade_mix > 0.0 {
            1.0
        } else {
            self.opacity
        };
        Self {
            opacity,
            fade_mix: 0.0,
            ..*self
        }
    }

    /// What is left to do with that picture. A key took effect there.
    pub(super) fn placed(&self, cut: bool) -> Self {
        let mut placed = Self {
            opacity: self.opacity,
            fade_mix: self.fade_mix,
            fade_white: self.fade_white,
            crop_left: self.crop_left,
            crop_right: self.crop_right,
            crop_top: self.crop_top,
            crop_bottom: self.crop_bottom,
            mask_shape: self.mask_shape,
            mask_center_x: self.mask_center_x,
            mask_center_y: self.mask_center_y,
            mask_width: self.mask_width,
            mask_height: self.mask_height,
            mask_feather: self.mask_feather,
            mask_invert: self.mask_invert,
            carrier: self.carrier,
            carrier_on: self.carrier_on,
            pin: self.pin,
            scale: self.scale,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            scale_x: self.scale_x,
            scale_y: self.scale_y,
            rotation: self.rotation,
            frame_aspect: self.frame_aspect,
            anchor_x: self.anchor_x,
            anchor_y: self.anchor_y,
            coverage_edge: self.coverage_edge,
            coverage_axis: self.coverage_axis,
            coverage_on: self.coverage_on,
            ..Self::default()
        };
        if cut {
            placed.crop_left = 0.0;
            placed.crop_right = 0.0;
            placed.crop_top = 0.0;
            placed.crop_bottom = 0.0;
        }
        placed
    }

    /// How many pixels of the layer lie past each side of the frame: left,
    /// right, top and bottom.
    pub(super) fn past_frame(&self, raster: (u32, u32)) -> [f64; 4] {
        let aspect = f64::from(raster.1) / f64::from(raster.0);
        let (sin, cos) = f64::from(self.rotation).sin_cos();
        let anchor = self.anchor();
        let mut past = [f64::NEG_INFINITY; 4];
        for corner in [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
            let corner = if self.pinned() {
                let [horizontal, vertical] = corner.map(|v| f64::midpoint(v, 1.));
                let [x, y, depth] = self.pin.map(|row| {
                    let [across, down, shift] = row.map(f64::from);
                    across * horizontal + down * vertical + shift
                });
                if depth <= 0.0 {
                    return [f64::from(raster.0.max(raster.1)); 4];
                }
                [2. * x / depth - 1., 2. * y / depth - 1.]
            } else {
                corner
            };
            let x = (corner[0] - anchor[0]) * f64::from(self.scale_x);
            let y = (corner[1] - anchor[1]) * f64::from(self.scale_y) * aspect;
            let x_there = x * cos - y * sin + anchor[0] + f64::from(self.offset_x);
            let y_there = (x * sin + y * cos) / aspect + anchor[1] + f64::from(self.offset_y);
            let (x_there, y_there) = if self.carrier_on == 0.0 {
                (x_there, y_there)
            } else {
                let [x, up] = crate::carrier::carried(self.carrier, [x_there, -y_there]);
                (x, -up)
            };
            for (side, there) in past.iter_mut().zip([-x_there, x_there, -y_there, y_there]) {
                *side = side.max(there - 1.0);
            }
        }
        let (width, height) = (f64::from(raster.0), f64::from(raster.1));
        let halves = [width, width, height, height].map(|side| side / 2.0);
        std::array::from_fn(|side| past[side] * halves[side])
    }
}

#[test]
fn turning_a_layer_under_a_stretched_parent_keeps_its_widest_scale() {
    // A 45° turn puts the most enlarged direction halfway between the
    // two picture axes. Rotation alone cannot change the zoom needed.
    let picture = LayerParams {
        rotation: std::f32::consts::FRAC_PI_4,
        carrier_on: 1.0,
        carrier: [2.5, 0.0, 0.0, 0.0, 0.5, 0.0],
        ..LayerParams::default()
    };
    assert!((picture.picture_scale((1920, 1080)) - 2.5).abs() < 1.0e-6);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_pin_limits_blur_padding_before_the_projection_horizon() {
        let mut layer = LayerParams::default();
        let margins = [32, 20];
        assert_eq!(layer.projection_margins([100, 100], margins), margins);
        for corners in [
            [0, 0, 200_000, 80_000, 200_000, 120_000, 0, 200_000],
            [0, 80_000, 200_000, 0, 200_000, 200_000, 0, 120_000],
            [0, 0, 200_000, 90_000, 150_000, 150_000, 90_000, 200_000],
        ] {
            layer.pin = kinewright_core::pin_matrix(corners).unwrap();
            let [pad_x, pad_y] = layer
                .projection_margins([100, 100], margins)
                .map(|m| f64::from(m) / 100.);
            let [slope_x, slope_y, intercept] = layer.pin[2].map(f64::from);
            for u in [-pad_x, 1. + pad_x] {
                for v in [-pad_y, 1. + pad_y] {
                    assert!(intercept + slope_x * u + slope_y * v > 0.);
                }
            }
        }
        layer.pin =
            kinewright_core::pin_matrix([0, 0, 400_000, 0, 400_000, 200_000, 0, 200_000]).unwrap();
        assert_eq!(layer.projection_margins([100, 100], margins), margins);
        assert!((layer.picture_scale((100, 100)) - 2.).abs() < 1e-6);
    }
}
