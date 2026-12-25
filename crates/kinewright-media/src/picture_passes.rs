//! Blur, glow and drop shadow in the compositor.
//!
//! A layer with one of them is drawn in stages, in one order everywhere:
//! reframe, colour and key make its picture, a blur softens that in the layer's
//! own space, then crop, mask, transform and track matte give it its place and
//! shape (a blur that fades at the edges takes the crop first). Glow and shadow come from that shape, in the space of the frame,
//! and opacity, transition and blend mode apply to all of it. An adjustment has
//! no shape of its own: all three change the picture below it, and its shape
//! says where that shows. `docs/BLUR-GLOW-SHADOW.md` says it for a person.
//!
//! A radius is reached by halving the picture until a short Gaussian is wide
//! enough, so a large one costs no more than a small one.
use std::sync::OnceLock;

use kinewright_core::{Blur, Glow, PictureEffect, Shadow};
use wgpu::util::DeviceExt as _;

use super::{
    CompositorInput, CompositorLayer, Effect, FrameResources, LayerBindings, LayerMode,
    LayerParams, LayerRole, LutLibrary, MediaError, OUTPUT_FORMAT, PREMULTIPLIED_INPUT, Staging,
    Step, TexturePoolKey, draw_word, params_for, pixel_coverage_edge,
};
use crate::color_pipeline::decode_bt709;

const SHADER_SOURCE: &str = include_str!("picture_passes.wgsl");

/// Added to a draw's word when its picture carries light that covers nothing,
/// as the glow around a layer does. The draw then emits premultiplied colour.
pub(super) const LIT_INPUT: f32 = 512.0;
/// Added to a draw's word when the picture of its track matte does.
pub(super) const LIT_MATTE: f32 = 1024.0;

/// A Gaussian is this many deviations wide on each side, and reaches at most
/// this many texels.
const REACH: f64 = 3.5;
const MOST_TAPS: u32 = 14;
/// Past the edge of a halved picture, this many texels hold all that is left
/// of it, and the last of them is only edge.
const GUARD: u32 = 2;
/// Margins grow by steps, so that an animated effect keeps its raster sizes.
const MARGIN_STEP: u32 = 64;

const UNIFORM_FLOATS: usize = 40;

/// The active effects of one layer at one frame.
struct PictureEffects {
    /// One blur of every blur on the layer: their variances add.
    blur: Option<Blur>,
    glows: Vec<Glow>,
    shadows: Vec<Shadow>,
}

impl PictureEffects {
    /// `None` for a layer that has none, which is then drawn as ever.
    fn of(effects: &[Effect]) -> Option<Self> {
        let mut found = Self {
            blur: None,
            glows: Vec::new(),
            shadows: Vec::new(),
        };
        for effect in effects {
            match PictureEffect::of(effect, None) {
                Some(PictureEffect::Blur(blur)) => {
                    let all = found.blur.get_or_insert(Blur {
                        deviation: [0.0; 2],
                        fades: false,
                    });
                    for (sum, more) in all.deviation.iter_mut().zip(blur.deviation) {
                        *sum = sum.hypot(more);
                    }
                    all.fades |= blur.fades;
                }
                Some(PictureEffect::Glow(glow)) => found.glows.push(glow),
                Some(PictureEffect::Shadow(shadow)) => found.shadows.push(shadow),
                None => {}
            }
        }
        (found.blur.is_some() || !found.glows.is_empty() || !found.shadows.is_empty())
            .then_some(found)
    }

    fn has_halo(&self) -> bool {
        !self.glows.is_empty() || !self.shadows.is_empty()
    }
}

/// Whether a layer has one of these effects at this frame.
pub(super) fn has_picture_effects(effects: &[Effect]) -> bool {
    PictureEffects::of(effects).is_some()
}

/// How the layer's own draw changes when it is only a stage of the picture.
pub(super) struct Part {
    params: LayerParams,
    /// The raster it is drawn into.
    raster: (u32, u32),
}

impl Part {
    /// Replace the parameters a whole layer would be drawn with, keeping what
    /// only its source decides. Returns the raster an exact blit would match.
    pub(super) fn take(&self, params: &mut LayerParams) -> (u32, u32) {
        let whole = *params;
        *params = LayerParams {
            input_linear: whole.input_linear,
            legacy_stage_active: whole.legacy_stage_active,
            external_lut_enabled: whole.external_lut_enabled,
            external_domain_min_r: whole.external_domain_min_r,
            external_domain_min_g: whole.external_domain_min_g,
            external_domain_min_b: whole.external_domain_min_b,
            external_domain_max_r: whole.external_domain_max_r,
            external_domain_max_g: whole.external_domain_max_g,
            external_domain_max_b: whole.external_domain_max_b,
            external_lut_z_origin: whole.external_lut_z_origin,
            external_lut_size: whole.external_lut_size,
            ..self.params
        };
        self.raster
    }
}

/// A raster a stage draws into, and where the picture is in it.
#[derive(Clone)]
struct Canvas {
    view: wgpu::TextureView,
    size: (u32, u32),
    /// Texels left of and above the picture.
    margin: (u32, u32),
    /// The picture's own size.
    picture: (u32, u32),
}

/// Part of a texture on a grid of texels, as a filter reads it.
#[derive(Clone)]
struct Plane {
    view: wgpu::TextureView,
    /// The grid texel its texel (0, 0) is.
    origin: [f64; 2],
    /// Its part that counts, in its own texels.
    low: [f64; 2],
    high: [f64; 2],
    /// Whether nothing lies outside that part. Its edge repeats otherwise.
    clear_outside: bool,
    /// Its grid units in one of the picture it was made from.
    ratio: [f64; 2],
}

/// The picture a blur is made of: a part of a canvas, and what is around it.
struct BlurSource<'a> {
    canvas: &'a Canvas,
    view: &'a wgpu::TextureView,
    low: [f64; 2],
    high: [f64; 2],
    clear_outside: bool,
}

/// What one filter pass reads, as `picture_passes.wgsl` has it.
#[derive(Clone, Copy)]
struct Pass {
    target_origin: [f32; 2],
    source_origin: [f32; 2],
    ratio: [f32; 2],
    shift: [f32; 2],
    low: [f32; 2],
    high: [f32; 2],
    axis: [f32; 2],
    taps: u32,
    clear_outside: bool,
    color: [f32; 4],
    threshold: f32,
    strength: f32,
    weights: [f32; 16],
}

impl Pass {
    /// A pass that reads `source` into a target whose texel (0, 0) is this
    /// texel of its grid.
    fn reading(source: &Plane, target_origin: [f64; 2], ratio: [f64; 2]) -> Self {
        Self {
            target_origin: single(target_origin),
            source_origin: single(source.origin),
            ratio: single(ratio),
            shift: [0.0; 2],
            low: single(source.low),
            high: single(source.high),
            axis: [0.0; 2],
            taps: 0,
            clear_outside: source.clear_outside,
            color: [0.0; 4],
            threshold: 0.0,
            strength: 0.0,
            weights: gaussian(0.0).1,
        }
    }

    #[allow(clippy::cast_precision_loss, reason = "a few taps")]
    fn bytes(&self) -> [u8; UNIFORM_FLOATS * 4] {
        let mut floats = [0.0_f32; UNIFORM_FLOATS];
        let pairs = [
            self.target_origin,
            self.source_origin,
            self.ratio,
            self.shift,
            self.low,
            self.high,
            self.axis,
            [self.taps as f32, f32::from(u8::from(self.clear_outside))],
        ];
        floats[..16].copy_from_slice(pairs.as_flattened());
        floats[16..20].copy_from_slice(&self.color);
        floats[20] = self.threshold;
        floats[21] = self.strength;
        floats[24..].copy_from_slice(&self.weights);
        let mut bytes = [0; UNIFORM_FLOATS * 4];
        for (slot, float) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(floats) {
            *slot = float.to_le_bytes();
        }
        bytes
    }
}

#[allow(clippy::cast_possible_truncation, reason = "positions in a texture")]
fn single<const N: usize>(values: [f64; N]) -> [f32; N] {
    values.map(|value| value as f32)
}

/// A display-coded colour in linear light.
fn linear(color: [f64; 3]) -> [f32; 3] {
    single(color).map(decode_bt709)
}

/// A size's width for one of height.
fn ratio((width, height): (u32, u32)) -> f64 {
    f64::from(width) / f64::from(height)
}

/// How far out a Gaussian of this many texels can be seen, with the filters
/// around it.
fn reach(deviation: f64) -> f64 {
    4.0 * deviation + 2.0
}

/// How often an axis is halved for a deviation in texels, and the deviation the
/// Gaussian then has. The halvings and the spline that undoes them blur too;
/// variances add, so what they do is taken off.
fn halvings(deviation: f64) -> (u32, f64) {
    let mut levels = 0;
    let mut scale = 1.0_f64;
    while deviation / scale >= 4.0 {
        levels += 1;
        scale *= 2.0;
    }
    if levels == 0 {
        return (0, deviation);
    }
    let coarse = scale * scale;
    let taken = 0.25 * (coarse - 1.0) + coarse / 3.0;
    (levels, ((deviation * deviation - taken) / coarse).sqrt())
}

/// The deviation left to blur by when the result is then read `shift` texels
/// away. A picture that was never halved is read by straight interpolation,
/// which softens it too, most of all half way between two texels.
fn moved(deviation: f64, shift: f64) -> f64 {
    if halvings(deviation).0 > 0 {
        return deviation;
    }
    let between = shift.rem_euclid(1.0);
    (deviation * deviation - between * (1.0 - between))
        .max(0.0)
        .sqrt()
}

/// A Gaussian's weights from the middle out, which add up to one.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "at most fourteen taps"
)]
fn gaussian(deviation: f64) -> (u32, [f32; 16]) {
    let mut weights = [0.0_f64; 16];
    weights[0] = 1.0;
    if deviation <= 0.0 {
        return (0, weights.map(|weight| weight as f32));
    }
    let taps = ((deviation * REACH).ceil() as u32).min(MOST_TAPS);
    let mut sum = 1.0;
    for tap in 1..=taps {
        let weight = (-0.5 * (f64::from(tap) / deviation).powi(2)).exp();
        weights[tap as usize] = weight;
        sum += 2.0 * weight;
    }
    (taps, weights.map(|weight| (weight / sum) as f32))
}

#[derive(Clone, Copy)]
enum Filter {
    Shrink,
    Gauss,
    Spread,
    Bright,
    Glow,
    Shadow,
}

impl Filter {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Shrink, "shrink"),
        (Self::Gauss, "gauss"),
        (Self::Spread, "spread"),
        (Self::Bright, "bright"),
        (Self::Glow, "glow"),
        (Self::Shadow, "shadow"),
    ];

    /// A glow adds to the canvas and a shadow goes under what is on it.
    const fn blend(self) -> Option<wgpu::BlendState> {
        const fn blend(
            src_factor: wgpu::BlendFactor,
            dst_factor: wgpu::BlendFactor,
        ) -> wgpu::BlendComponent {
            wgpu::BlendComponent {
                src_factor,
                dst_factor,
                operation: wgpu::BlendOperation::Add,
            }
        }
        match self {
            Self::Glow => Some(wgpu::BlendState {
                color: blend(wgpu::BlendFactor::One, wgpu::BlendFactor::One),
                alpha: blend(wgpu::BlendFactor::Zero, wgpu::BlendFactor::One),
            }),
            Self::Shadow => {
                let under = blend(wgpu::BlendFactor::OneMinusDstAlpha, wgpu::BlendFactor::One);
                Some(wgpu::BlendState {
                    color: under,
                    alpha: under,
                })
            }
            _ => None,
        }
    }
}

/// Made for the first layer that needs them, so a project without these
/// effects never builds one.
#[derive(Default)]
pub(super) struct PicturePipelines(OnceLock<Pipelines>);

struct Pipelines {
    layout: wgpu::BindGroupLayout,
    filters: [wgpu::RenderPipeline; 6],
}

impl PicturePipelines {
    fn get(&self, device: &wgpu::Device) -> &Pipelines {
        self.0.get_or_init(|| Pipelines::new(device))
    }
}

impl Pipelines {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Kinewright picture effect layout"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Kinewright picture effect pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Kinewright picture effect shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });
        let filters = Filter::ALL.map(|(filter, entry_point)| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry_point),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: OUTPUT_FORMAT,
                        blend: filter.blend(),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        Self { layout, filters }
    }
}

/// One pass of a layer's stages.
enum PicturePass {
    /// Draw `FrameResources::layers[index]` alone into a clear raster.
    Layer {
        index: usize,
        lit: bool,
        target: wgpu::TextureView,
    },
    Filter {
        filter: Filter,
        bindings: wgpu::BindGroup,
        target: wgpu::TextureView,
    },
}

/// A layer whose last draw is ready.
pub(super) struct Staged {
    pub(super) job: Step,
    pub(super) draw: Step,
    /// Whether it leaves light that covers nothing.
    pub(super) lit: bool,
}

/// The stages of one layer, run just before the layer is drawn.
pub(super) struct PictureJob(Vec<PicturePass>);

/// What stages may reuse within a frame. Each layer's stages run right before
/// its draw, so the next layer may write over them.
pub(super) type Scratch = Vec<((Place, TexturePoolKey), wgpu::TextureView)>;

/// The places a stage draws to. A filter never reads the place it writes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// The layer's own picture.
    Picture,
    /// The layer as it lies in the frame.
    Shape,
    /// What of it glows.
    Light,
    /// A picture halved this many times.
    Level(u32),
    /// One blurred across, but not down.
    Across,
    /// The finished blur of one effect.
    Blurred(usize),
}

impl super::Compositor {
    /// Stage a layer with a blur, a glow or a shadow: everything up to its last
    /// draw goes into a [`PictureJob`]. `None` when it has none of them.
    pub(super) fn stage_picture<F: CompositorInput>(
        &self,
        layer: &CompositorLayer<'_, F>,
        raster: (u32, u32),
        library: Option<&LutLibrary>,
        bindings: &LayerBindings<'_>,
        staging: &mut Staging<'_>,
    ) -> Result<Option<Staged>, MediaError> {
        let Some(effects) = PictureEffects::of(layer.effects) else {
            return Ok(None);
        };
        let mut whole = params_for(layer.effects, layer.transition);
        whole.frame_aspect = single([ratio((raster.1, raster.0))])[0];
        let adjustment = layer.mode.role == LayerRole::Adjustment;
        let mut stages = Stages {
            compositor: self,
            raster,
            library,
            bindings,
            staging,
            passes: Vec::new(),
            lit: bindings.lit,
        };
        let last = if adjustment {
            stages.adjustment(layer, &whole, &effects)?
        } else {
            stages.pixels(layer, &whole, &effects)?
        };
        let (job, lit) = (PictureJob(stages.passes), stages.lit);
        self.bind_last(layer.mode, raster, bindings, staging, last, lit)?;
        staging.pictures.push(job);
        let index = staging.layers.len() - 1;
        let draw = if bindings.transparent_below && layer.mode.is_special() {
            Step::Replace(index)
        } else if lit {
            Step::Lit(index)
        } else {
            Step::Draw(index)
        };
        Ok(Some(Staged {
            job: Step::Picture(staging.pictures.len() - 1),
            draw,
            lit,
        }))
    }

    /// Bind the draw that puts the finished picture on the raster.
    fn bind_last(
        &self,
        mode: LayerMode,
        raster: (u32, u32),
        bindings: &LayerBindings<'_>,
        staging: &mut Staging<'_>,
        (canvas, mut params, matte): (Canvas, LayerParams, bool),
        lit: bool,
    ) -> Result<(), MediaError> {
        pixel_coverage_edge(&mut params, raster.0, raster.1);
        let matte = bindings.matte.filter(|_| matte);
        params.blend_mode =
            draw_word(mode, bindings.transparent_below) + matte.map_or(0.0, |it| it.1);
        if lit {
            params.blend_mode += LIT_INPUT;
        }
        // A canvas in the frame's own pixels is read texel for texel.
        let exact = canvas.picture == raster && params.sits_still();
        self.bind_canvas(&canvas, &params, exact, bindings, matte, staging)
    }

    fn bind_canvas(
        &self,
        canvas: &Canvas,
        params: &LayerParams,
        exact: bool,
        bindings: &LayerBindings<'_>,
        matte: Option<(&wgpu::TextureView, f32)>,
        staging: &mut Staging<'_>,
    ) -> Result<(), MediaError> {
        let atlas = self.lut_binding(&[], None)?.atlas;
        let grade = super::grade_buffer_bytes_for(&[], None, canvas.size, None)?;
        let sampler = if exact {
            &self.point_sampler
        } else {
            &self.sampler
        };
        let params = canvas.expanded(LayerParams {
            input_linear: PREMULTIPLIED_INPUT,
            ..*params
        });
        let bindings = LayerBindings {
            source: None,
            matte,
            part: None,
            ..*bindings
        };
        staging.layers.push(self.bind_layer(
            None,
            &canvas.view,
            sampler,
            &params,
            atlas,
            &grade,
            &bindings,
        ));
        Ok(())
    }

    pub(super) fn lit_pipeline(&self) -> &wgpu::RenderPipeline {
        self.lit_pipeline.get_or_init(|| {
            let over = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            };
            let (layout, shader) = &self.pipeline_parts;
            super::layer_pipeline(
                &self.gpu.device,
                layout,
                shader,
                "Kinewright compositor lit pipeline",
                Some(wgpu::BlendState {
                    color: over,
                    alpha: over,
                }),
            )
        })
    }

    /// Whether the filters, and the pipeline for light, were ever made.
    #[cfg(test)]
    pub(crate) fn picture_effect_pipelines(&self) -> (bool, bool) {
        (
            self.picture_pipelines.0.get().is_some(),
            self.lit_pipeline.get().is_some(),
        )
    }

    pub(super) fn encode_picture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameResources,
        job: usize,
    ) {
        let pipelines = self.picture_pipelines.get(&self.gpu.device);
        for pass in &frame.pictures[job].0 {
            let (target, load) = match pass {
                PicturePass::Layer { target, .. } => {
                    (target, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT))
                }
                PicturePass::Filter { filter, target, .. } if filter.blend().is_some() => {
                    (target, wgpu::LoadOp::Load)
                }
                PicturePass::Filter { target, .. } => {
                    (target, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT))
                }
            };
            let mut encoded = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Kinewright picture effect pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            match pass {
                PicturePass::Layer { index, lit, .. } => {
                    encoded.set_pipeline(if *lit {
                        self.lit_pipeline()
                    } else {
                        &self.pipeline
                    });
                    encoded.set_bind_group(0, &frame.layers[*index].bind_group, &[]);
                    encoded.draw(0..4, 0..1);
                }
                PicturePass::Filter {
                    filter, bindings, ..
                } => {
                    encoded.set_pipeline(&pipelines.filters[*filter as usize]);
                    encoded.set_bind_group(0, bindings, &[]);
                    encoded.draw(0..3, 0..1);
                }
            }
        }
    }
}

/// The canvas a layer's last draw shows, how, and whether its track matte still
/// has to be applied.
type LastDraw = (Canvas, LayerParams, bool);

struct Stages<'a, 'b, 'f> {
    compositor: &'a super::Compositor,
    raster: (u32, u32),
    library: Option<&'a LutLibrary>,
    bindings: &'a LayerBindings<'b>,
    staging: &'a mut Staging<'f>,
    passes: Vec<PicturePass>,
    /// Whether what was drawn last carries light that covers nothing.
    lit: bool,
}

impl Stages<'_, '_, '_> {
    /// The picture below, changed and then cut to the adjustment's shape.
    fn adjustment<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        whole: &LayerParams,
        effects: &PictureEffects,
    ) -> Result<LastDraw, MediaError> {
        let canvas = self.canvas(Place::Picture, self.raster, [0; 4]);
        self.draw_source(layer, &canvas, whole.picture_only(false), false)?;
        if let Some(blur) = &effects.blur {
            // The picture goes on past the adjustment's crop.
            let whole = canvas.part([0.0; 4]);
            self.blur(&canvas, blur, ratio(self.raster), whole);
        }
        self.halos(&canvas, effects);
        Ok((canvas, whole.placed(false), true))
    }

    fn pixels<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        whole: &LayerParams,
        effects: &PictureEffects,
    ) -> Result<LastDraw, MediaError> {
        let picture = (effects.blur.as_ref())
            .map(|blur| self.blurred_picture(layer, whole, blur))
            .transpose()?;
        if !effects.has_halo() {
            let (canvas, params) = picture.expect("a layer with neither has a blur");
            return Ok((canvas, params, true));
        }
        let shape = |params: LayerParams| LayerParams {
            opacity: 1.0,
            coverage_on: 0.0,
            ..params
        };
        // A picture whose edges fade out is larger by its margins.
        let outline =
            (picture.as_ref()).map_or(*whole, |(picture, params)| picture.expanded(*params));
        let margins = self.halo_margins(&outline, effects);
        let canvas = self.canvas(Place::Shape, self.raster, margins);
        if let Some((picture, params)) = picture {
            let exact = picture.picture == self.raster && params.sits_still();
            let mut params = canvas.framed(shape(params));
            params.blend_mode = self.stage_word(self.bindings.matte);
            self.compositor.bind_canvas(
                &picture,
                &params,
                exact,
                self.bindings,
                self.bindings.matte,
                self.staging,
            )?;
            self.push_layer(&canvas);
        } else {
            self.draw_source(layer, &canvas, shape(*whole), true)?;
        }
        self.halos(&canvas, effects);
        let last = LayerParams {
            opacity: if whole.fade_mix > 0.0 {
                1.0
            } else {
                whole.opacity
            },
            coverage_edge: whole.coverage_edge,
            coverage_axis: whole.coverage_axis,
            coverage_on: whole.coverage_on,
            frame_aspect: whole.frame_aspect,
            ..LayerParams::default()
        };
        Ok((canvas, last, false))
    }

    /// The layer's own picture, blurred, and what is left to draw it with.
    fn blurred_picture<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        whole: &LayerParams,
        blur: &Blur,
    ) -> Result<(Canvas, LayerParams), MediaError> {
        let source = (layer.frame.width(), layer.frame.height());
        let size = self.picture_size(source, whole);
        let shape = if whole.reframe_aspect > 0.0 {
            f64::from(whole.reframe_aspect)
        } else {
            ratio(source)
        };
        let mut margins = [0; 4];
        if blur.fades {
            let [across, down] = deviations(blur, size, shape).map(reach);
            let (x, y) = (self.margin(across, size.0), self.margin(down, size.1));
            margins = [x, x, y, y];
        }
        let canvas = self.canvas(Place::Picture, size, margins);
        self.draw_source(layer, &canvas, whole.picture_only(blur.fades), false)?;
        let part = canvas.part([
            whole.crop_left,
            whole.crop_right,
            whole.crop_top,
            whole.crop_bottom,
        ]);
        self.blur(&canvas, blur, shape, part);
        Ok((canvas, whole.placed(blur.fades)))
    }

    /// The size the layer's picture is blurred at: the frame's, or closer to
    /// the source's own when the transform enlarges it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn picture_size(&self, source: (u32, u32), whole: &LayerParams) -> (u32, u32) {
        let scale = whole.scale_x.abs().max(whole.scale_y.abs());
        let larger = if scale <= 1.0 {
            1
        } else if scale <= 2.0 {
            2
        } else {
            4
        };
        let limit = self.largest_side();
        let side = |frame: u32, source: u32| {
            source
                .min(frame.saturating_mul(larger))
                .max(frame)
                .min(limit)
        };
        let (width, height) = self.raster;
        (side(width, source.0), side(height, source.1))
    }

    fn largest_side(&self) -> u32 {
        (self.compositor.gpu.device.limits()).max_texture_dimension_2d
    }

    /// Room for a reach in texels, in steps, on both ends of a side.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn margin(&self, reach: f64, side: u32) -> u32 {
        let most = self.largest_side().saturating_sub(side) / 2;
        // A cast saturates, and nothing has to be held past the limit.
        (reach.ceil().max(0.0) as u32)
            .min(most)
            .next_multiple_of(MARGIN_STEP)
            .min(most)
    }

    /// How far outside the frame a layer still casts a halo into it: left,
    /// right, top and bottom. Only as far as the layer itself reaches. A track
    /// matte shows nothing outside the frame.
    fn halo_margins(&self, outline: &LayerParams, effects: &PictureEffects) -> [u32; 4] {
        if self.bindings.matte.is_some() {
            return [0; 4];
        }
        let height = f64::from(self.raster.1);
        let mut wanted = [0.0_f64; 4];
        let mut want = |deviation: f64, [x, y]: [f64; 2]| {
            let reach = reach(deviation * height);
            for (side, moved) in wanted.iter_mut().zip([x, -x, y, -y]) {
                *side = side.max(reach + moved * height);
            }
        };
        for glow in &effects.glows {
            want(glow.deviation, [0.0; 2]);
        }
        for shadow in &effects.shadows {
            want(shadow.deviation, shadow.offset);
        }
        let past = outline.past_frame(self.raster);
        let (width, height) = self.raster;
        let sides = [width, width, height, height];
        std::array::from_fn(|side| self.margin(wanted[side].min(past[side]), sides[side]))
    }

    fn texture(&mut self, place: Place, size: (u32, u32)) -> wgpu::TextureView {
        let key = TexturePoolKey {
            width: size.0,
            height: size.1,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let held = (self.staging.scratch.iter()).find(|(slot, _)| *slot == (place, key));
        if let Some((_, view)) = held {
            return view.clone();
        }
        let texture = self.compositor.acquire_layer_texture(key);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.staging.snapshots.push((key, texture));
        self.staging.scratch.push(((place, key), view.clone()));
        view
    }

    /// `margins` are left, right, top and bottom.
    fn canvas(
        &mut self,
        place: Place,
        picture: (u32, u32),
        [left, right, top, bottom]: [u32; 4],
    ) -> Canvas {
        let size = (picture.0 + left + right, picture.1 + top + bottom);
        Canvas {
            view: self.texture(place, size),
            size,
            margin: (left, top),
            picture,
        }
    }

    fn stage_word(&self, matte: Option<(&wgpu::TextureView, f32)>) -> f32 {
        let lit = if self.lit { LIT_INPUT } else { 0.0 };
        lit + matte.map_or(0.0, |(_, word)| word)
    }

    /// Draw the layer from its own source, with only these of its parameters.
    fn draw_source<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        canvas: &Canvas,
        params: LayerParams,
        in_frame: bool,
    ) -> Result<(), MediaError> {
        // A matte has the frame's pixels.
        let matte = self.bindings.matte.filter(|_| in_frame);
        let mut params = canvas.framed(params);
        params.blend_mode = self.stage_word(matte);
        let bindings = LayerBindings {
            matte,
            accumulator: &self.compositor.dummy_accumulator.0,
            transparent_below: false,
            part: Some(Part {
                params,
                raster: canvas.size,
            }),
            ..*self.bindings
        };
        let (width, height) = self.raster;
        let resources = self.compositor.layer_resources(
            layer,
            width,
            height,
            self.library,
            None,
            &bindings,
            self.staging.upload_batch,
        )?;
        self.staging.layers.push(resources);
        self.push_layer(canvas);
        Ok(())
    }

    /// Blur a canvas in place. `shape` is its picture's width for one of
    /// height, as it is meant to be seen.
    fn blur(&mut self, canvas: &Canvas, blur: &Blur, shape: f64, part: [[f64; 2]; 2]) {
        let deviation = deviations(blur, canvas.picture, shape);
        let [low, high] = if blur.fades { canvas.all() } else { part };
        let source = BlurSource {
            canvas,
            view: &canvas.view,
            low,
            high,
            clear_outside: blur.fades,
        };
        let blurred = self.blurred(&source, deviation, 0);
        let pass = blurred.onto_canvas(low);
        self.filter(Filter::Spread, &blurred.view, &canvas.view, &pass);
    }

    /// Add the glows and lay the shadows under. Each is made from the canvas as
    /// it is now, so none of them sees another.
    fn halos(&mut self, canvas: &Canvas, effects: &PictureEffects) {
        let height = f64::from(self.raster.1);
        let [low, high] = canvas.all();
        let mut drawn = Vec::new();
        for glow in &effects.glows {
            let light = self.texture(Place::Light, canvas.size);
            let whole = Plane::of(canvas, &canvas.view, [low, high], true);
            let [red, green, blue] = linear(glow.tint);
            let mut pass = Pass::reading(&whole, [0.0; 2], [1.0; 2]);
            [pass.threshold, pass.strength] = single([glow.threshold, glow.strength]);
            pass.threshold = decode_bt709(pass.threshold);
            pass.color = [red, green, blue, single([glow.tint_amount])[0]];
            self.filter(Filter::Bright, &canvas.view, &light, &pass);
            let source = BlurSource {
                canvas,
                view: &light,
                low,
                high,
                clear_outside: true,
            };
            let blurred = self.blurred(&source, [glow.deviation * height; 2], drawn.len());
            let pass = blurred.onto_canvas(low);
            drawn.push((Filter::Glow, blurred.view, pass));
        }
        for shadow in &effects.shadows {
            let source = BlurSource {
                canvas,
                view: &canvas.view,
                low,
                high,
                clear_outside: true,
            };
            let shift = shadow.offset.map(|share| share * height);
            let softness = shift.map(|shift| moved(shadow.deviation * height, shift));
            let blurred = self.blurred(&source, softness, drawn.len());
            let mut pass = blurred.onto_canvas(low);
            pass.shift = single(shift);
            let [red, green, blue] = linear(shadow.color);
            pass.color = [red, green, blue, single([shadow.opacity])[0]];
            drawn.push((Filter::Shadow, blurred.view, pass));
        }
        for (filter, view, pass) in drawn {
            self.filter(filter, &view, &canvas.view, &pass);
        }
        self.lit |= !effects.glows.is_empty();
    }

    /// Blur a part of a canvas by a deviation in texels, at the size that
    /// takes few of them.
    fn blurred(&mut self, source: &BlurSource<'_>, deviation: [f64; 2], slot: usize) -> Plane {
        let part = [source.low, source.high];
        let mut plane = Plane::of(source.canvas, source.view, part, source.clear_outside);
        let mut length = [0, 1].map(|axis| source.high[axis] - source.low[axis]);
        let axes = deviation.map(halvings);
        for level in 0..axes[0].0.max(axes[1].0) {
            let ratio = axes.map(|(levels, _)| if level < levels { 2.0 } else { 1.0 });
            for (length, ratio) in length.iter_mut().zip(ratio) {
                *length = (*length / ratio).ceil();
            }
            let target = self.plane(
                Place::Level(level),
                length,
                [f64::from(GUARD); 2],
                &plane,
                ratio,
            );
            let pass = Pass::reading(&plane, target.origin, ratio);
            self.filter(Filter::Shrink, &plane.view, &target.view, &pass);
            plane = target;
        }
        // A deviation of nothing is a copy, as an effect may not read the
        // canvas it draws to.
        let mut around = [f64::from(GUARD); 2];
        let runs: Vec<usize> = (0..2).filter(|axis| axes[*axis].1 > 0.0).collect();
        let last = runs.last().copied().unwrap_or_default();
        for axis in if runs.is_empty() { vec![0] } else { runs } {
            if source.clear_outside {
                around[axis] += f64::from(MOST_TAPS);
            }
            let place = if axis == last {
                Place::Blurred(slot)
            } else {
                Place::Across
            };
            let target = self.plane(place, length, around, &plane, [1.0; 2]);
            let mut pass = Pass::reading(&plane, target.origin, [1.0; 2]);
            pass.axis[axis] = 1.0;
            (pass.taps, pass.weights) = gaussian(axes[axis].1);
            self.filter(Filter::Gauss, &plane.view, &target.view, &pass);
            plane = target;
        }
        plane
    }

    /// A place for `length` texels from grid texel 0 on, with some around them,
    /// made from `source` by a pass with this `ratio`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn plane(
        &mut self,
        place: Place,
        length: [f64; 2],
        around: [f64; 2],
        source: &Plane,
        ratio: [f64; 2],
    ) -> Plane {
        let most = f64::from(self.largest_side());
        let size = [0, 1].map(|axis| (length[axis] + 2.0 * around[axis]).min(most));
        Plane {
            view: self.texture(place, (size[0] as u32, size[1] as u32)),
            origin: around.map(|texels| -texels),
            low: [0.0; 2],
            high: size,
            // Its outermost texels already hold what is outside.
            clear_outside: false,
            ratio: [0, 1].map(|axis| source.ratio[axis] / ratio[axis]),
        }
    }

    fn push_layer(&mut self, canvas: &Canvas) {
        self.passes.push(PicturePass::Layer {
            index: self.staging.layers.len() - 1,
            lit: self.lit,
            target: canvas.view.clone(),
        });
    }

    fn filter(
        &mut self,
        filter: Filter,
        source: &wgpu::TextureView,
        target: &wgpu::TextureView,
        pass: &Pass,
    ) {
        let gpu = &self.compositor.gpu;
        let uniform = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Kinewright picture effect parameters"),
                contents: &pass.bytes(),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let pipelines = self.compositor.picture_pipelines.get(&gpu.device);
        let bindings = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Kinewright picture effect bindings"),
            layout: &pipelines.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.compositor.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        self.staging.buffers.push(gpu.charge_buffer(uniform));
        self.passes.push(PicturePass::Filter {
            filter,
            bindings,
            target: target.clone(),
        });
    }
}

impl Plane {
    /// A part of a canvas whose low corner is grid texel (0, 0).
    fn of(
        canvas: &Canvas,
        view: &wgpu::TextureView,
        [low, high]: [[f64; 2]; 2],
        clear_outside: bool,
    ) -> Self {
        debug_assert!(high[0] <= f64::from(canvas.size.0) && high[1] <= f64::from(canvas.size.1));
        Self {
            view: view.clone(),
            origin: low.map(|texel| 0.0 - texel),
            low,
            high,
            clear_outside,
            ratio: [1.0; 2],
        }
    }

    /// The pass that draws this over the whole canvas it came from, of which
    /// `low` is the texel its grid starts at.
    fn onto_canvas(&self, low: [f64; 2]) -> Pass {
        Pass::reading(self, low.map(|texel| 0.0 - texel), self.ratio)
    }
}

/// A blur's deviations in the texels of a picture of this size.
fn deviations(blur: &Blur, (width, height): (u32, u32), shape: f64) -> [f64; 2] {
    let [across, down] = blur.deviation;
    [across * f64::from(width) / shape, down * f64::from(height)]
}

impl Canvas {
    fn all(&self) -> [[f64; 2]; 2] {
        [[0.0; 2], [f64::from(self.size.0), f64::from(self.size.1)]]
    }

    /// The texels a crop leaves of the picture, as the shader tests it at their
    /// centres. Never none.
    fn part(&self, [left, right, top, bottom]: [f32; 4]) -> [[f64; 2]; 2] {
        let side = |start: f32, end: f32, length: u32, margin: u32| {
            let (length, margin) = (f64::from(length), f64::from(margin));
            let low = (f64::from(start) * length - 0.5)
                .ceil()
                .clamp(0.0, length - 1.0);
            let high = ((1.0 - f64::from(end)) * length + 0.5).floor();
            (margin + low, margin + high.clamp(low + 1.0, length))
        };
        let across = side(left, right, self.picture.0, self.margin.0);
        let down = side(top, bottom, self.picture.1, self.margin.1);
        [[across.0, down.0], [across.1, down.1]]
    }

    /// The same draw into this canvas instead of one without margins.
    fn framed(&self, params: LayerParams) -> LayerParams {
        if self.size == self.picture {
            return params;
        }
        let fit = |picture: u32, margin: u32, size: u32| {
            let (picture, margin, size) = (f64::from(picture), f64::from(margin), f64::from(size));
            (picture / size, (picture + 2.0 * margin) / size - 1.0)
        };
        let (across, right) = fit(self.picture.0, self.margin.0, self.size.0);
        let (down, below) = fit(self.picture.1, self.margin.1, self.size.1);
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
            scale_x,
            scale_y,
            offset_x,
            offset_y,
            frame_aspect,
            ..params
        }
    }

    /// The draw of this canvas that puts its picture where `params` would put
    /// a picture without margins.
    fn expanded(&self, params: LayerParams) -> LayerParams {
        if self.size == self.picture {
            return params;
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
        let [scale_x, scale_y, anchor_x, anchor_y, offset_x, offset_y] = single([
            f64::from(params.scale_x) * across.0,
            f64::from(params.scale_y) * down.0,
            f64::midpoint(anchored[0], 1.0),
            f64::midpoint(anchored[1], 1.0),
            f64::from(params.offset_x) + anchor[0] - anchored[0],
            f64::from(params.offset_y) + anchor[1] - anchored[1],
        ]);
        LayerParams {
            scale_x,
            scale_y,
            anchor_x,
            anchor_y,
            offset_x,
            offset_y,
            mask_center_x,
            mask_center_y,
            mask_width,
            mask_height,
            ..params
        }
    }
}

/// What a layer with a picture effect asks of its parameters.
impl LayerParams {
    /// The point a transform turns and scales around, from -1 to 1, right and
    /// down.
    fn anchor(&self) -> [f64; 2] {
        [self.anchor_x, self.anchor_y].map(|share| 2.0 * f64::from(share) - 1.0)
    }

    /// Whether it lies over the frame texel for texel.
    #[allow(clippy::float_cmp, reason = "any other value moves the picture")]
    fn sits_still(&self) -> bool {
        self.scale_x == 1.0
            && self.scale_y == 1.0
            && self.rotation == 0.0
            && self.offset_x == 0.0
            && self.offset_y == 0.0
    }

    /// The stage that makes the layer's own picture. One whose edges fade is
    /// cut out first, so that they are the edges that are seen.
    fn picture_only(&self, cut: bool) -> Self {
        let mut picture = Self {
            opacity: 1.0,
            fade_mix: 0.0,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            mask_shape: 0.0,
            coverage_on: 0.0,
            ..*self
        };
        if cut {
            picture.fade_mix = self.fade_mix;
        } else {
            picture.crop_left = 0.0;
            picture.crop_right = 0.0;
            picture.crop_top = 0.0;
            picture.crop_bottom = 0.0;
        }
        picture
    }

    /// What is left to do with that picture. A key took effect there, and so
    /// did a fade to a colour if the edges fade.
    fn placed(&self, cut: bool) -> Self {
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
            if placed.fade_mix > 0.0 {
                placed.opacity = 1.0;
            }
            placed.fade_mix = 0.0;
            placed.crop_left = 0.0;
            placed.crop_right = 0.0;
            placed.crop_top = 0.0;
            placed.crop_bottom = 0.0;
        }
        placed
    }

    /// How many pixels of the layer lie past each side of the frame: left,
    /// right, top and bottom.
    fn past_frame(&self, raster: (u32, u32)) -> [f64; 4] {
        let aspect = f64::from(raster.1) / f64::from(raster.0);
        let (sin, cos) = f64::from(self.rotation).sin_cos();
        let anchor = self.anchor();
        let mut past = [f64::NEG_INFINITY; 4];
        for corner in [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
            let x = (corner[0] - anchor[0]) * f64::from(self.scale_x);
            let y = (corner[1] - anchor[1]) * f64::from(self.scale_y) * aspect;
            let x_there = x * cos - y * sin + anchor[0] + f64::from(self.offset_x);
            let y_there = (x * sin + y * cos) / aspect + anchor[1] + f64::from(self.offset_y);
            for (side, there) in past.iter_mut().zip([-x_there, x_there, -y_there, y_there]) {
                *side = side.max(there - 1.0);
            }
        }
        let (width, height) = (f64::from(raster.0), f64::from(raster.1));
        let halves = [width, width, height, height].map(|side| side / 2.0);
        std::array::from_fn(|side| past[side] * halves[side])
    }
}
