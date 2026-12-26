//! What a blur, a glow and a drop shadow should look like, worked out on the
//! CPU from their definitions: exact Gaussians in f64, summed over every texel
//! they reach, with none of the renderer's levels, margins or passes. Only the
//! reading of a layer's stored parameters is shared with it.

use half::f16;
use kinewright_core::{BlendMode, Effect, LinearRgbaImage, PictureEffect};

use super::{LayerParams, TransitionRenderParams, blend_word, params_for, twin};
use crate::color_pipeline::decode_bt709;

type Texel = [f64; 4];

/// A premultiplied linear picture and what lies around it: texel (-margin,
/// -margin) comes first.
#[derive(Clone)]
pub(crate) struct Picture {
    size: [usize; 2],
    margin: usize,
    texels: Vec<Texel>,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
impl Picture {
    pub(crate) fn new(size: [usize; 2], margin: usize, texel: impl Fn([i64; 2]) -> Texel) -> Self {
        let edge = margin as i64;
        let (width, height) = (size[0] as i64, size[1] as i64);
        let texels = (-edge..height + edge)
            .flat_map(|y| (-edge..width + edge).map(move |x| [x, y]))
            .map(texel)
            .collect();
        Self {
            size,
            margin,
            texels,
        }
    }

    /// The texel there, and nothing outside.
    pub(crate) fn at(&self, [x, y]: [i64; 2]) -> Texel {
        let edge = self.margin as i64;
        let row = self.size[0] + 2 * self.margin;
        let (x, y) = (x + edge, y + edge);
        if x < 0 || y < 0 || x >= row as i64 || y >= (self.size[1] + 2 * self.margin) as i64 {
            return [0.0; 4];
        }
        self.texels[y as usize * row + x as usize]
    }

    /// Straight interpolation at a position whose texel centres are at .5.
    fn between(&self, position: [f64; 2], held: bool) -> Texel {
        let [x, y] = position.map(|value| value - 0.5);
        let (left, top) = (x.floor(), y.floor());
        let (across, down) = (x - left, y - top);
        let mut sum = [0.0; 4];
        for (dx, dy, weight) in [
            (0, 0, (1.0 - across) * (1.0 - down)),
            (1, 0, across * (1.0 - down)),
            (0, 1, (1.0 - across) * down),
            (1, 1, across * down),
        ] {
            let mut texel = [left as i64 + dx, top as i64 + dy];
            if held {
                texel[0] = texel[0].clamp(0, self.size[0] as i64 - 1);
                texel[1] = texel[1].clamp(0, self.size[1] as i64 - 1);
            }
            for (sum, value) in sum.iter_mut().zip(self.at(texel)) {
                *sum += weight * value;
            }
        }
        sum
    }

    /// Convolve with a Gaussian on each axis and move the result right and down
    /// by `moved`, so a texel shows what was that far left and up. Outside
    /// `repeat` its edge goes on; without it there is nothing out there.
    pub(crate) fn blurred(
        &self,
        deviation: [f64; 2],
        moved: [f64; 2],
        repeat: Option<[[i64; 2]; 2]>,
    ) -> Self {
        let mut picture = self.clone();
        for axis in 0..2 {
            let (mut deviation, moved) = (deviation[axis], moved[axis]);
            if deviation < 1.0 && moved.fract() != 0.0 {
                // Too narrow for its value at each texel to stand for it, so
                // the move is straight interpolation and counts as softness.
                let between = moved.rem_euclid(1.0);
                let left = (deviation * deviation - between * (1.0 - between)).max(0.0);
                let only = |axes: f64| [0, 1].map(|each| if each == axis { axes } else { 0.0 });
                picture = picture.blurred(only(left.sqrt()), [0.0; 2], repeat);
                deviation = 0.0;
            }
            // What lies further out is less than a millionth of it.
            let reach = (5.0 * deviation + 1.0 + moved.abs()).ceil() as i64;
            let weights: Vec<(i64, f64)> = (-reach..=reach)
                .map(|offset| {
                    let distance = offset as f64 + moved;
                    let weight = if deviation > 0.0 {
                        (-0.5 * (distance / deviation).powi(2)).exp()
                    } else {
                        (1.0 - distance.abs()).max(0.0)
                    };
                    (offset, weight)
                })
                .filter(|(_, weight)| *weight > 0.0)
                .collect();
            let total: f64 = weights.iter().map(|(_, weight)| weight).sum();
            picture = picture.convolved(axis, &weights, total, repeat);
        }
        picture
    }

    /// Each texel as the weighted mean of those at `weights`' offsets along one
    /// axis. With `repeat` only the picture itself is worked out, not what lies
    /// around it. Lines of nothing are left as they are.
    fn convolved(
        &self,
        axis: usize,
        weights: &[(i64, f64)],
        total: f64,
        repeat: Option<[[i64; 2]; 2]>,
    ) -> Self {
        let edge = if repeat.is_some() {
            0
        } else {
            self.margin as i64
        };
        let sides = self.size.map(|side| side as i64);
        let place = |along: i64, line: i64| {
            if axis == 0 {
                [along, line]
            } else {
                [line, along]
            }
        };
        let (first, last) = (weights[0].0, weights[weights.len() - 1].0);
        let mut texels = vec![[0.0; 4]; self.texels.len()];
        for line in -edge..sides[1 - axis] + edge {
            let read: Vec<Texel> = (first - edge..sides[axis] + edge + last)
                .map(|along| {
                    let mut there = place(along, line);
                    if let Some([low, high]) = repeat {
                        there = [0, 1].map(|axis| there[axis].clamp(low[axis], high[axis] - 1));
                    }
                    self.at(there)
                })
                .collect();
            if read.iter().flatten().all(|value| *value == 0.0) {
                continue;
            }
            let targets = -edge..sides[axis] + edge;
            for (along, window) in targets.zip(read.windows(weights.len())) {
                let mut sum = [0.0; 4];
                for ((_, weight), [r, g, b, a]) in weights.iter().zip(window) {
                    sum[0] += weight * r;
                    sum[1] += weight * g;
                    sum[2] += weight * b;
                    sum[3] += weight * a;
                }
                let [x, y] = place(along, line).map(|side| (side + self.margin as i64) as usize);
                texels[y * (self.size[0] + 2 * self.margin) + x] = sum.map(|sum| sum / total);
            }
        }
        Self {
            size: self.size,
            margin: self.margin,
            texels,
        }
    }

    pub(crate) fn map(&self, change: impl Fn([i64; 2], Texel) -> Texel) -> Self {
        Self::new(self.size, self.margin, |texel| {
            change(texel, self.at(texel))
        })
    }
}

/// Every effect of one kind.
fn effects<T>(
    effects: &[Effect],
    kind: impl Fn(PictureEffect) -> Option<T>,
) -> impl Iterator<Item = T> {
    (effects.iter()).filter_map(move |effect| kind(PictureEffect::of(effect, None)?))
}

fn blurs(layer: &[Effect]) -> Vec<kinewright_core::Blur> {
    effects(layer, |effect| match effect {
        PictureEffect::Blur(blur) => Some(blur),
        _ => None,
    })
    .collect()
}

/// What of a texel is a surface, and what is light on its own: how much of its
/// colour each part is, and how bright that part looks.
///
/// Without light in the picture, all of it is the surface, whose colour is
/// what is stored divided by its cover. With light in it, the surface is as
/// much as its cover holds at white, and the rest is light, which is as bright
/// as it is.
fn parts([r, g, b, cover]: Texel, has_light: bool) -> Vec<(f64, f64)> {
    let peak = r.max(g).max(b);
    if peak <= 0.0 {
        return Vec::new();
    }
    if cover <= 0.0 {
        return vec![(1.0, peak)];
    }
    if !has_light || peak <= cover {
        return vec![(1.0, peak / cover)];
    }
    let surface = cover / peak;
    vec![(surface, peak.max(1.0)), (1.0 - surface, peak)]
}

/// How far out the halos of these effects can be seen, with their blurs, in
/// texels of a picture of this height.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub(crate) fn reach(layer: &[Effect], height: usize) -> usize {
    let far = |deviation: f64| 4.5 * deviation;
    let (mut blur, mut halo) = (0.0, 0.0_f64);
    for effect in layer {
        match PictureEffect::of(effect, None) {
            Some(PictureEffect::Blur(it)) => blur += far(it.deviation[0].max(it.deviation[1])),
            Some(PictureEffect::Glow(it)) => halo = halo.max(far(it.deviation)),
            Some(PictureEffect::Shadow(it)) => {
                halo = halo.max(far(it.deviation) + it.offset[0].hypot(it.offset[1]));
            }
            None => {}
        }
    }
    ((blur + halo) * height as f64).ceil() as usize + 3
}

/// Add every glow and lay every shadow under, each made from `shape`.
/// `has_light` says whether light without cover came with it.
pub(crate) fn halos(shape: &Picture, layer: &[Effect], has_light: bool) -> Picture {
    shadowed(shape, layer, glowing(shape, layer, has_light))
}

fn linear(color: [f64; 3]) -> [f64; 3] {
    #[allow(clippy::cast_possible_truncation)]
    color.map(|value| f64::from(decode_bt709(value as f32)))
}

fn glowing(shape: &Picture, layer: &[Effect], has_light: bool) -> Picture {
    #[allow(clippy::cast_precision_loss)]
    let height = shape.size[1] as f64;
    let mut all = shape.clone();
    for effect in layer {
        if let Some(PictureEffect::Glow(glow)) = PictureEffect::of(effect, None) {
            let (tint, [threshold, ..]) = (linear(glow.tint), linear([glow.threshold; 3]));
            let light = shape.map(|_, texel| {
                let [r, g, b, _] = texel.map(|value| value.max(0.0));
                let peak = r.max(g).max(b);
                // Each part gives off what is brighter than the threshold.
                let kept = (parts(texel, has_light).iter())
                    .map(|(share, bright)| share * (bright - threshold).max(0.0) / bright)
                    .sum::<f64>()
                    * glow.strength;
                let mix = |own: f64, tint: f64| {
                    own * (1.0 - glow.tint_amount) + tint * peak * glow.tint_amount
                };
                [
                    mix(r, tint[0]) * kept,
                    mix(g, tint[1]) * kept,
                    mix(b, tint[2]) * kept,
                    0.0,
                ]
            });
            let light = light.blurred([glow.deviation * height; 2], [0.0; 2], None);
            all = all.map(|texel, value| {
                let light = light.at(texel);
                std::array::from_fn(|channel| value[channel] + light[channel])
            });
        }
    }
    all
}

fn shadowed(shape: &Picture, layer: &[Effect], mut all: Picture) -> Picture {
    #[allow(clippy::cast_precision_loss)]
    let height = shape.size[1] as f64;
    for effect in layer {
        if let Some(PictureEffect::Shadow(shadow)) = PictureEffect::of(effect, None) {
            let color = linear(shadow.color);
            let moved = shadow.offset.map(|share| share * height);
            let cast = shape.blurred([shadow.deviation * height; 2], moved, None);
            all = all.map(|texel, value| {
                let there = cast.at(texel)[3] * shadow.opacity * (1.0 - value[3]);
                [
                    value[0] + color[0] * there,
                    value[1] + color[1] * there,
                    value[2] + color[2] * there,
                    value[3] + there,
                ]
            });
        }
    }
    all
}

/// Where a pixel of the frame is in the layer's picture, from 0 to 1.
fn position_in_layer(params: &LayerParams, size: [f64; 2], pixel: [f64; 2]) -> [f64; 2] {
    let [width, height] = size;
    let anchor = [
        f64::from(params.anchor_x) * width,
        f64::from(params.anchor_y) * height,
    ];
    let x = pixel[0] - anchor[0] - f64::from(params.offset_x) * width / 2.0;
    let y = pixel[1] - anchor[1] - f64::from(params.offset_y) * height / 2.0;
    // Turned back: a clockwise turn on screen.
    let (sin, cos) = f64::from(params.rotation).sin_cos();
    let (x, y) = (x * cos + y * sin, y * cos - x * sin);
    [
        (x / f64::from(params.scale_x) + anchor[0]) / width,
        (y / f64::from(params.scale_y) + anchor[1]) / height,
    ]
}

/// How much of the layer its crop and an unfeathered or feathered mask leave.
fn kept(params: &LayerParams, [u, v]: [f64; 2], cropped: bool) -> f64 {
    let [left, right, top, bottom] = params.crop_insets().map(f64::from);
    if !cropped && (u < left || u > 1.0 - right || v < top || v > 1.0 - bottom) {
        return 0.0;
    }
    if params.mask_shape < 0.5 {
        return 1.0;
    }
    let across = (u - f64::from(params.mask_center_x)).abs() * 2.0 / f64::from(params.mask_width);
    let down = (v - f64::from(params.mask_center_y)).abs() * 2.0 / f64::from(params.mask_height);
    let distance = if params.mask_shape > 1.5 {
        across.hypot(down)
    } else {
        across.max(down)
    };
    let soft = f64::from(params.mask_feather) / 2.0;
    let inside = if soft > 0.00001 {
        let share = ((1.0 - distance) / soft).clamp(0.0, 1.0);
        share * share * (3.0 - 2.0 * share)
    } else {
        f64::from(u8::from(distance <= 1.0))
    };
    if params.mask_invert > 0.5 {
        1.0 - inside
    } else {
        inside
    }
}

fn params(layer: &[Effect]) -> LayerParams {
    params_for(layer, TransitionRenderParams::default())
}

/// The layer in the space of the frame, before its opacity. `picture` has the
/// frame's size.
pub(crate) fn layer(picture: &Picture, stack: &[Effect]) -> Picture {
    #[allow(clippy::cast_precision_loss)]
    let aspect = picture.size[0] as f64 / picture.size[1] as f64;
    layer_of(picture, aspect, stack)
}

/// The same for a source of another shape, which is stretched over the frame:
/// `aspect` is its own width for one of height. A blur is round in the source.
pub(crate) fn layer_of(picture: &Picture, aspect: f64, stack: &[Effect]) -> Picture {
    halos(&silhouette(picture, aspect, stack), stack, false)
}

fn silhouette(picture: &Picture, aspect: f64, stack: &[Effect]) -> Picture {
    let params = params(stack);
    #[allow(clippy::cast_precision_loss)]
    let size = picture.size.map(|side| side as f64);
    let crop = params.crop_insets().map(f64::from);
    let blurs = blurs(stack);
    let fades = blurs.iter().any(|blur| blur.fades);
    let mut own = picture.clone();
    if fades {
        // What fades out is the edge that is seen, so the crop comes first.
        own = own.map(|[x, y], value| {
            #[allow(clippy::cast_precision_loss)]
            let center = [(x as f64 + 0.5) / size[0], (y as f64 + 0.5) / size[1]];
            let outside = center[0] < crop[0]
                || center[0] > 1.0 - crop[1]
                || center[1] < crop[2]
                || center[1] > 1.0 - crop[3];
            if outside { [0.0; 4] } else { value }
        });
    }
    // Texels whose centres the crop leaves.
    #[allow(clippy::cast_possible_truncation)]
    let first = |share: f64, side: f64| (share * side - 0.5).ceil() as i64;
    #[allow(clippy::cast_possible_truncation)]
    let end = |share: f64, side: f64| ((1.0 - share) * side - 0.5).floor() as i64 + 1;
    let part = [
        [first(crop[0], size[0]), first(crop[2], size[1])],
        [end(crop[1], size[0]), end(crop[3], size[1])],
    ];
    for blur in &blurs {
        let [across, down] = blur.deviation;
        let deviation = [across * size[0] / aspect, down * size[1]];
        own = own.blurred(deviation, [0.0; 2], (!fades).then_some(part));
    }
    if blurs.is_empty() {
        // Drawn from its source, whose colour is not multiplied by coverage.
        own = own.map(|_, [r, g, b, a]| {
            let whole = if a > 0.0 { a } else { 1.0 };
            [r / whole, g / whole, b / whole, a]
        });
    }
    picture.map(|[x, y], _| {
        #[allow(clippy::cast_precision_loss)]
        let there = position_in_layer(&params, size, [x as f64 + 0.5, y as f64 + 0.5]);
        if !fades && there.iter().any(|share| !(0.0..=1.0).contains(share)) {
            return [0.0; 4];
        }
        let mut value = own.between([there[0] * size[0], there[1] * size[1]], !fades);
        if blurs.is_empty() {
            for channel in 0..3 {
                value[channel] *= value[3];
            }
        }
        let kept = kept(&params, there, fades);
        value.map(|value| value * kept)
    })
}

/// How far a texel is there, from its cover or its light, and its colour as far
/// as it is.
fn presence([r, g, b, cover]: Texel) -> (f64, [f64; 3]) {
    let there = cover.max(r.max(g).max(b).min(1.0));
    let colour = |value: f64| if there > 0.0 { value / there } else { 0.0 };
    (there, [r, g, b].map(colour))
}

/// A blend mode's result for one channel, as MO2 defines it.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a small whole number"
)]
fn mixed(mode: BlendMode, source: f64, below: f64) -> f64 {
    f64::from(twin::blend(
        blend_word(mode) as u32,
        source as f32,
        below as f32,
    ))
}

/// One texel, with its opacity taken in, over an opaque colour.
fn placed_over(texel: Texel, opacity: f64, mode: BlendMode, below: [f64; 3]) -> Texel {
    let mut out = [1.0; 4];
    if mode == BlendMode::Normal {
        // Cover hides what is below, and light adds to it.
        for channel in 0..3 {
            let seen = 1.0 - texel[3] * opacity;
            out[channel] = texel[channel] * opacity + seen * below[channel];
        }
        return out;
    }
    let (there, colour) = presence(texel);
    for channel in 0..3 {
        let blended = mixed(mode, colour[channel], below[channel]);
        out[channel] = below[channel] + there * opacity * (blended - below[channel]);
    }
    out
}

/// The frame: the layer with its opacity over an opaque colour.
pub(crate) fn over(layer: &Picture, stack: &[Effect], below: [f64; 3]) -> LinearRgbaImage {
    blended(layer, stack, BlendMode::Normal, below)
}

pub(crate) fn blended(
    layer: &Picture,
    stack: &[Effect],
    mode: BlendMode,
    below: [f64; 3],
) -> LinearRgbaImage {
    let opacity = f64::from(params(stack).opacity);
    image(layer.size, |texel| {
        placed_over(layer.at(texel), opacity, mode, below)
    })
}

/// The frame while a layer dips from `colour`, `mix` of it left. The mask
/// stays in place as the colour gives way to the picture and its shadow.
pub(crate) fn dipped(
    picture: &Picture,
    stack: &[Effect],
    (mix, colour): (f64, f64),
    below: [f64; 3],
) -> LinearRgbaImage {
    let params = params(stack);
    #[allow(clippy::cast_precision_loss)]
    let size = picture.size.map(|side| side as f64);
    let shape = silhouette(picture, size[0] / size[1], stack);
    let coverage = |[x, y]: [i64; 2]| {
        #[allow(clippy::cast_precision_loss)]
        let there = position_in_layer(&params, size, [x as f64 + 0.5, y as f64 + 0.5]);
        let inside = there.iter().all(|share| (0.0..=1.0).contains(share));
        if inside {
            kept(&params, there, false)
        } else {
            0.0
        }
    };
    // Cast the shadows onto a clear sheet. The picture hides their colour,
    // while the dip's mask also limits what can show through from behind.
    let shadows = shadowed(&shape, stack, shape.map(|_, _| [0.0; 4]));
    let layer = glowing(&shape, stack, false);
    image(layer.size, |at| {
        let own = coverage(at);
        let lit = layer.at(at);
        let cast = shadows.at(at);
        let through = (1.0 - own.max(lit[3])) * (1.0 - cast[3]);
        let seen = (1.0 - own) * mix + through * (1.0 - mix);
        std::array::from_fn(|channel| {
            if channel == 3 {
                1.0
            } else {
                let picture = lit[channel] + cast[channel] * (1.0 - lit[3]);
                picture * (1.0 - mix) + own * mix * colour + seen * below[channel]
            }
        })
    })
}

/// One texel of a shot after a layer is put over what the shot already has.
/// Over nothing a layer is simply there, whatever its mode, and over something
/// half there it blends half. Light alone counts as something as far as it is
/// bright. A mode that shows the layer as it is over black treats light as
/// lying on black.
pub(crate) fn over_in_shot(texel: Texel, mode: BlendMode, below: Texel) -> Texel {
    let cover = texel[3] + (1.0 - texel[3]) * below[3];
    if mode == BlendMode::Normal {
        return std::array::from_fn(|channel| {
            if channel == 3 {
                cover
            } else {
                texel[channel] + (1.0 - texel[3]) * below[channel]
            }
        });
    }
    let (there, colour) = presence(texel);
    let (under, under_colour) = presence(below);
    std::array::from_fn(|channel| {
        if channel == 3 {
            return cover;
        }
        let source = colour[channel];
        let partly = source + under * (mixed(mode, source, under_colour[channel]) - source);
        let shown = if mode == BlendMode::Lighten && under > below[3] {
            let covered = below[3] / under;
            let on_black = source.max(below[channel]);
            covered * partly + (1.0 - covered) * on_black
        } else {
            partly
        };
        there * shown + (1.0 - there) * below[channel]
    })
}

/// An adjustment over an opaque picture: the picture changed as a whole, shown
/// as far as the adjustment is there.
pub(crate) fn adjustment(below: &Picture, stack: &[Effect]) -> LinearRgbaImage {
    #[allow(clippy::cast_precision_loss)]
    let size = below.size.map(|side| side as f64);
    #[allow(clippy::cast_possible_wrap)]
    let whole = [[0, 0], below.size.map(|side| side as i64)];
    let params = params(stack);
    let mut changed = below.clone();
    for blur in blurs(stack) {
        let deviation = blur.deviation.map(|share| share * size[1]);
        changed = changed.blurred(deviation, [0.0; 2], (!blur.fades).then_some(whole));
    }
    let changed = halos(&changed, stack, false);
    image(below.size, |[x, y]| {
        #[allow(clippy::cast_precision_loss)]
        let there = [(x as f64 + 0.5) / size[0], (y as f64 + 0.5) / size[1]];
        let kept = kept(&params, there, false) * f64::from(params.opacity);
        let (new, old) = (changed.at([x, y]), below.at([x, y]));
        let shown = kept * new[3];
        std::array::from_fn(|channel| {
            if channel == 3 {
                1.0
            } else {
                kept * new[channel] + (1.0 - shown) * old[channel]
            }
        })
    })
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
fn image(size: [usize; 2], texel: impl Fn([i64; 2]) -> Texel) -> LinearRgbaImage {
    let (width, height) = (size[0] as i64, size[1] as i64);
    LinearRgbaImage {
        width: width as u32,
        height: height as u32,
        pixels: (0..height)
            .flat_map(|y| (0..width).map(move |x| [x, y]))
            .flat_map(texel)
            .map(|value| f16::from_f64(value).to_f32())
            .collect(),
    }
}
