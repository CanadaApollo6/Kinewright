//! Layers that need no project: a picture, or a shot of further layers, with
//! an effect stack, a transition, a blend mode and a track matte.

use half::f16;
use kinewright_core::{BlendMode, Effect, LinearRgbaImage, MatteChannel, MediaError, TrackId};

use super::picture_twin::Picture;
use crate::{
    compositor::{
        CompositeSource, Compositor, CompositorInput, CompositorLayer, LayerMode, LayerRole,
        MatteSource,
    },
    frame::WorkingFrame,
    timeline::TransitionRenderParams,
};

pub(super) struct Layer {
    source: Source,
    pub(super) effects: Vec<Effect>,
    pub(super) transition: TransitionRenderParams,
    mode: LayerMode,
}

pub(super) struct Source {
    frame: WorkingFrame,
    shot: Vec<Layer>,
    matte: Option<(MatteChannel, bool, Option<Box<Layer>>)>,
}

impl Layer {
    pub(super) fn picture(frame: &WorkingFrame, effects: Vec<Effect>) -> Self {
        Self {
            source: Source {
                frame: frame.clone(),
                shot: Vec::new(),
                matte: None,
            },
            effects,
            transition: TransitionRenderParams::default(),
            mode: LayerMode {
                blend: BlendMode::Normal,
                role: LayerRole::Pixels,
            },
        }
    }

    /// An adjustment takes only its size from `frame`.
    pub(super) fn adjustment(frame: &WorkingFrame, effects: Vec<Effect>) -> Self {
        let mut layer = Self::picture(frame, effects);
        layer.mode.role = LayerRole::Adjustment;
        layer
    }

    /// A shot of these layers, as large as the first one.
    pub(super) fn shot(layers: Vec<Self>, effects: Vec<Effect>) -> Self {
        let mut layer = Self::picture(&layers[0].source.frame, effects);
        layer.source.shot = layers;
        layer
    }

    pub(super) fn blend(mut self, blend: BlendMode) -> Self {
        self.mode.blend = blend;
        self
    }

    pub(super) fn moving(mut self, transition: TransitionRenderParams) -> Self {
        self.transition = transition;
        self
    }

    /// Shaped by another layer, or by a track that has nothing at this frame.
    pub(super) fn matte(mut self, by: MatteChannel, invert: bool, matte: Option<Self>) -> Self {
        self.source.matte = Some((by, invert, matte.map(Box::new)));
        self
    }

    pub(super) fn drawn(&self) -> CompositorLayer<'_, Source> {
        CompositorLayer {
            frame: &self.source,
            effects: &self.effects,
            transition: self.transition,
            mode: self.mode,
        }
    }
}

impl CompositorInput for Source {
    const FORMAT: wgpu::TextureFormat = WorkingFrame::FORMAT;
    const BYTES_PER_PIXEL: u32 = WorkingFrame::BYTES_PER_PIXEL;
    const LINEAR: bool = WorkingFrame::LINEAR;

    fn width(&self) -> u32 {
        self.frame.width
    }

    fn height(&self) -> u32 {
        self.frame.height
    }

    fn upload_bytes(&self) -> Vec<u8> {
        self.frame.upload_bytes()
    }

    fn composite(&self) -> Option<CompositeSource<'_, Self>> {
        (!self.shot.is_empty()).then(|| CompositeSource {
            resolution: (self.frame.width, self.frame.height),
            layers: self.shot.iter().map(Layer::drawn).collect(),
        })
    }

    fn matte(&self) -> Option<MatteSource<'_, Self>> {
        (self.matte.as_ref()).map(|(channel, invert, layer)| MatteSource {
            track: TrackId(99),
            layer: layer.as_deref().map(Layer::drawn),
            channel: *channel,
            invert: *invert,
        })
    }
}

pub(super) fn try_drawn(
    compositor: &Compositor,
    size: (u32, u32),
    layers: &[Layer],
) -> Result<LinearRgbaImage, MediaError> {
    let layers: Vec<_> = layers.iter().map(Layer::drawn).collect();
    compositor.render_working(size, &layers)
}

pub(super) fn drawn(
    compositor: &Compositor,
    size: (u32, u32),
    layers: &[Layer],
) -> LinearRgbaImage {
    try_drawn(compositor, size, layers).expect("the frame renders")
}

/// An opaque frame of one colour.
pub(super) fn flat((width, height): (u32, u32), [r, g, b]: [f64; 3]) -> WorkingFrame {
    sized((width, height), |_| [r, g, b, 1.0])
}

/// A frame with this premultiplied colour at each texel.
#[allow(clippy::cast_precision_loss)]
pub(super) fn sized(
    (width, height): (u32, u32),
    texel: impl Fn([i64; 2]) -> [f64; 4],
) -> WorkingFrame {
    let pixels = (0..i64::from(height))
        .flat_map(|y| (0..i64::from(width)).map(move |x| [x, y]))
        .flat_map(|at| {
            let [r, g, b, a] = texel(at);
            let whole = if a > 0.0 { a } else { 1.0 };
            [r / whole, g / whole, b / whole, a]
        })
        .map(f16::from_f64)
        .collect();
    WorkingFrame {
        width,
        height,
        pixels: std::sync::Arc::new(pixels),
    }
}

/// What a layer draws, taken off two frames: over black its light, and over
/// white what it lets through. `around` texels of nothing are added.
pub(super) fn seen(
    compositor: &Compositor,
    size: (u32, u32),
    make: impl Fn() -> Layer,
    around: usize,
) -> Picture {
    let over = |level: f64| {
        let ground = Layer::picture(&flat(size, [level; 3]), vec![]);
        drawn(compositor, size, &[ground, make()])
    };
    let (black, white) = (over(0.0), over(1.0));
    let sides = [size.0 as usize, size.1 as usize];
    Picture::new(sides, around, |[x, y]| {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return [0.0; 4];
        };
        if x >= sides[0] || y >= sides[1] {
            return [0.0; 4];
        }
        let at = (y * sides[0] + x) * 4;
        let light = [0, 1, 2].map(|channel| f64::from(black.pixels[at + channel]));
        let through = f64::from(white.pixels[at]) - light[0];
        [
            light[0],
            light[1],
            light[2],
            (1.0 - through).clamp(0.0, 1.0),
        ]
    })
}
