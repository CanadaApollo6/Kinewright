//! Blur, glow and drop shadow in the compositor.
//!
//! A layer with one of them is drawn in stages, in one order everywhere:
//! reframe, colour and key make its picture, a blur softens that in the layer's
//! own space, then crop, mask, transform and track matte give it its place and
//! shape (a blur that fades at the edges takes the crop first). Glow and shadow
//! come from that shape, in the space of the frame, a dip from a colour covers
//! the finished picture, and opacity, the other transitions and the blend mode
//! apply to all of it. An adjustment has
//! no shape of its own: all three change the picture below it, and its shape
//! says where that shows. `docs/BLUR-GLOW-SHADOW.md` says it for a person.
//!
//! A radius is reached by halving the picture until a short Gaussian is wide
//! enough, so a large one costs no more than a small one.
use std::{num::NonZeroU64, sync::OnceLock};

use kinewright_core::{Blur, Glow, PictureEffect, Shadow, ShapeKind};
use wgpu::util::DeviceExt as _;

use super::{
    Below, CompositorInput, CompositorLayer, Effect, FrameResources, LayerBindings, LayerMode,
    LayerParams, LayerRole, LutLibrary, MediaError, OUTPUT_FORMAT, PREMULTIPLIED_INPUT, Staging,
    Step, TRACK_MATTE_INVERT, TexturePoolKey, draw_word, params_for,
    picture_place::{Canvas, ratio, single},
    pixel_coverage_edge,
};
use crate::color_pipeline::{GradeDomain, decode_bt709, decode_srgb};

const SHADER_SOURCE: &str = include_str!("picture_passes.wgsl");

/// Added to a draw's word when its picture carries light that covers nothing,
/// as the glow around a layer does. The draw then emits premultiplied colour.
pub(super) const LIT_INPUT: f32 = 512.0;
/// Added to a draw's word when the picture of its track matte does.
pub(super) const LIT_MATTE: f32 = 1024.0;
/// Added to a draw's word when what lies below it in a shot does.
pub(super) const LIT_BELOW: f32 = 2048.0;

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

/// Whether a layer leaves light around it at this frame.
pub(super) fn has_glow(effects: &[Effect]) -> bool {
    PictureEffects::of(effects).is_some_and(|found| !found.glows.is_empty())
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
    /// How far right and down the result will be read, in texels.
    shift: [f64; 2],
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
    /// How strong a glow is, or how much of a dip's colour is left.
    strength: f32,
    /// Whether the source came with light that covers nothing.
    lit: bool,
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
            lit: false,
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
        floats[22] = f32::from(u8::from(self.lit));
        floats[24..].copy_from_slice(&self.weights);
        let mut bytes = [0; UNIFORM_FLOATS * 4];
        for (slot, float) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(floats) {
            *slot = float.to_le_bytes();
        }
        bytes
    }
}

/// A display-coded colour in linear light.
fn linear(color: [f64; 3], domain: GradeDomain) -> Result<[f32; 3], MediaError> {
    if domain.is_hdr() {
        domain.insert_graphic(single(color).map(decode_srgb))
    } else {
        Ok(single(color).map(decode_bt709))
    }
}

/// Whether a track matte's word asks for what lies outside it.
fn inverts(word: f32) -> bool {
    word % (2.0 * TRACK_MATTE_INVERT) >= TRACK_MATTE_INVERT
}

/// How far out a Gaussian of this many texels can be seen, with the filters
/// around it. One of nothing reaches nowhere.
fn reach(deviation: f64) -> f64 {
    if deviation > 0.0 {
        4.0 * deviation + 2.0
    } else {
        0.0
    }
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
    Dip,
}

impl Filter {
    const ALL: [&'static str; 7] = [
        "shrink", "gauss", "spread", "bright", "glow", "shadow", "dip",
    ];
}

/// Each is made for the first layer that needs it, so a project without these
/// effects never builds one.
#[derive(Default)]
pub(super) struct PicturePipelines {
    parts: OnceLock<PipelineParts>,
    filters: [OnceLock<wgpu::RenderPipeline>; Filter::ALL.len()],
}

/// What every filter's pipeline is made of.
struct PipelineParts {
    bindings: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
}

impl PicturePipelines {
    fn parts(&self, device: &wgpu::Device) -> &PipelineParts {
        self.parts.get_or_init(|| PipelineParts::new(device))
    }

    fn filter(&self, device: &wgpu::Device, filter: Filter) -> &wgpu::RenderPipeline {
        let index = filter as usize;
        self.filters[index].get_or_init(|| self.parts(device).pipeline(device, Filter::ALL[index]))
    }
}

impl PipelineParts {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture = |filterable| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let flag = wgpu::BufferBindingType::Storage { read_only: false };
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Kinewright picture effect layout"),
            entries: &[
                entry(0, texture(true)),
                entry(1, sampler),
                entry(2, buffer(wgpu::BufferBindingType::Uniform)),
                entry(3, texture(false)),
                entry(4, buffer(flag)),
                entry(5, texture(false)),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Kinewright picture effect pipeline layout"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Kinewright picture effect shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });
        Self {
            bindings,
            layout,
            shader,
        }
    }

    fn pipeline(&self, device: &wgpu::Device, entry_point: &str) -> wgpu::RenderPipeline {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry_point),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vertex_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some(entry_point),
                targets: &[Some(OUTPUT_FORMAT.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }
}

/// One pass of a layer's stages.
enum PicturePass {
    /// Draw `FrameResources::layers[index]` alone into a clear raster.
    Layer {
        index: usize,
        replace: bool,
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
    /// The layer as it lies in the frame. Every halo is made from it.
    Shape,
    /// Its track matte, with the same room around it.
    Matte,
    /// The plain colour that covers it at the start of a dip.
    Veil,
    /// What of it glows.
    Light,
    /// A picture halved this many times.
    Level(u32),
    /// One blurred across, but not down.
    Across,
    /// A finished blur.
    Blurred,
    /// The shape with some of its halos. Two take turns.
    Result(bool),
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
            matte: bindings.matte.map(|(view, word)| (view.clone(), word)),
            turn: false,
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
        Ok(Some(Staged {
            job: Step::Picture(staging.pictures.len() - 1),
            draw: bindings.step(index),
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
        params.blend_mode = draw_word(mode, bindings, lit) + matte.map_or(0.0, |it| it.1);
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
        let mut grade = super::grade_buffer_bytes_for(&[], None, canvas.size, None)?;
        let sampler = if exact {
            &self.point_sampler
        } else {
            &self.sampler
        };
        let mut params = LayerParams {
            input_linear: PREMULTIPLIED_INPUT,
            ..*params
        };
        super::clip_matte::write_mask_and_view(bindings.mask, None, &mut params, &mut grade);
        let params = canvas.expanded(&params);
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
            None,
            atlas,
            &grade,
            &bindings,
        ));
        Ok(())
    }

    /// The filters that were ever made.
    #[cfg(test)]
    pub(crate) fn picture_effect_pipelines(&self) -> Vec<&'static str> {
        (Filter::ALL.iter().zip(&self.picture_pipelines.filters))
            .filter_map(|(name, pipeline)| pipeline.get().map(|_| *name))
            .collect()
    }

    pub(super) fn encode_picture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameResources,
        job: usize,
    ) {
        for pass in &frame.pictures[job].0 {
            let (PicturePass::Layer { target, .. } | PicturePass::Filter { target, .. }) = pass;
            let mut drawing = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Kinewright picture effect pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            match pass {
                PicturePass::Layer { index, replace, .. } => {
                    // HDR and lit layers already multiplied in their coverage.
                    drawing.set_pipeline(if *replace {
                        &self.replace_pipeline
                    } else {
                        &self.pipeline
                    });
                    drawing.set_bind_group(0, &frame.layers[*index].bind_group, &[]);
                    drawing.draw(0..4, 0..1);
                }
                PicturePass::Filter {
                    filter, bindings, ..
                } => {
                    let device = &self.gpu.device;
                    drawing.set_pipeline(self.picture_pipelines.filter(device, *filter));
                    drawing.set_bind_group(0, bindings, &[]);
                    drawing.draw(0..3, 0..1);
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
    /// The layer's track matte, on the texels of the shape it is drawn into.
    matte: Option<(wgpu::TextureView, f32)>,
    /// Which of the two places the result was put in last.
    turn: bool,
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
        self.draw_source(layer, &canvas, &whole.picture_only(false), false)?;
        if let Some(blur) = &effects.blur {
            // The picture goes on past the adjustment's crop.
            let whole = canvas.part([0.0; 4]);
            self.blur(&canvas, blur, ratio(self.raster), whole);
        }
        let canvas = self.halos(&canvas, effects)?;
        Ok((canvas, whole.placed(false), true))
    }

    fn pixels<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        whole: &LayerParams,
        effects: &PictureEffects,
    ) -> Result<LastDraw, MediaError> {
        let bare = whole.undipped();
        // Generated shapes can extend past all four edges of their picture.
        let generated = layer
            .frame
            .shape()
            .map(|kind| (kind, self.halo_margins(None, effects)));
        let picture = (effects.blur.as_ref())
            .map(|blur| self.blurred_picture(layer, &bare, blur, generated))
            .transpose()?;
        let dips = whole.fade_mix > 0.0;
        if !effects.has_halo() && !dips {
            let (canvas, params) = picture.expect("a layer with neither has a blur");
            return Ok((canvas, params, true));
        }
        let shape = |params: LayerParams| LayerParams {
            opacity: 1.0,
            coverage_on: 0.0,
            ..params
        };
        let margins = if let Some((_, margins)) = generated {
            margins
        } else {
            let outline = picture
                .as_ref()
                .map_or(bare, |(picture, params)| picture.expanded(params));
            self.halo_margins(Some(&outline), effects)
        };
        let canvas = self.canvas(Place::Shape, self.raster, margins);
        self.frame_matte(&canvas);
        if let Some((picture, params)) = picture {
            let exact = picture.picture == self.raster && params.sits_still();
            self.draw_canvas(&picture, &canvas, &shape(params), exact)?;
        } else {
            self.draw_source(layer, &canvas, &shape(bare), true)?;
        }
        let silhouette = canvas;
        let mut canvas = self.halos(&silhouette, effects)?;
        let screen_key = whole.key_method > 0.5 && whole.key_threshold >= 0.0;
        if dips && screen_key {
            // The subject itself sets the coverage of a keyed dip. Its colour
            // comes after the blur, but the shadow must not enlarge the subject.
            let plane = Plane::of(&silhouette, &silhouette.view, silhouette.all(), true);
            let mut pass = Pass::reading(&plane, [0.0; 2], [1.0; 2]);
            pass.strength = whole.fade_mix;
            pass.color = [whole.fade_white, whole.fade_white, whole.fade_white, 1.0];
            canvas = self.onto(canvas, Filter::Dip, &silhouette.view, &silhouette, &pass);
        } else if dips {
            let veil = LayerParams {
                fade_mix: 1.0,
                ..shape(whole.placed(false))
            };
            canvas = self.dip(canvas, &silhouette, &veil, whole.fade_mix)?;
        }
        let last = LayerParams {
            opacity: bare.opacity,
            coverage_edge: whole.coverage_edge,
            coverage_axis: whole.coverage_axis,
            coverage_on: whole.coverage_on,
            frame_aspect: whole.frame_aspect,
            ..LayerParams::default()
        };
        Ok((canvas, last, false))
    }

    /// Fade from the masked colour to the finished layer. The silhouette
    /// tells us how much coverage came from shadows.
    fn dip(
        &mut self,
        canvas: Canvas,
        silhouette: &Canvas,
        veil: &LayerParams,
        mix: f32,
    ) -> Result<Canvas, MediaError> {
        let plain = Canvas {
            view: self.compositor.dummy_accumulator.0.clone(),
            size: (1, 1),
            margin: (0, 0),
            picture: (1, 1),
        };
        let colour = Canvas {
            view: self.texture(Place::Veil, canvas.size),
            ..canvas.clone()
        };
        self.draw_canvas(&plain, &colour, veil, false)?;
        let whole = Plane::of(&colour, &colour.view, colour.all(), true);
        let mut pass = Pass::reading(&whole, [0.0; 2], [1.0; 2]);
        pass.strength = mix;
        Ok(self.onto(canvas, Filter::Dip, &colour.view, silhouette, &pass))
    }

    /// Give the track matte the shape's own room. Outside the frame it has
    /// nothing, which an inverted one keeps.
    fn frame_matte(&mut self, canvas: &Canvas) {
        let Some((view, word)) = self.matte.take_if(|_| canvas.size != canvas.picture) else {
            return;
        };
        let size = view.texture().size();
        let matte = Plane {
            view: view.clone(),
            origin: [0.0; 2],
            low: [0.0; 2],
            high: [f64::from(size.width), f64::from(size.height)],
            clear_outside: true,
            ratio: [1.0; 2],
        };
        let corner = [canvas.margin.0, canvas.margin.1].map(|margin| 0.0 - f64::from(margin));
        let framed = self.texture(Place::Matte, canvas.size);
        // A Gaussian of nothing is a copy.
        let pass = Pass::reading(&matte, corner, [1.0; 2]);
        self.filter(Filter::Gauss, &view, &framed, &pass);
        self.matte = Some((framed, word));
    }

    /// The layer's own picture, blurred, and what is left to draw it with.
    fn blurred_picture<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        whole: &LayerParams,
        blur: &Blur,
        generated: Option<(ShapeKind, [u32; 4])>,
    ) -> Result<(Canvas, LayerParams), MediaError> {
        let source = if generated.is_some() {
            self.raster
        } else {
            (layer.frame.width(), layer.frame.height())
        };
        let shape = if whole.reframe_aspect > 0.0 {
            f64::from(whole.reframe_aspect)
        } else {
            ratio(source)
        };
        let canvas = if whole.pinned() && generated.is_some() {
            self.canvas(Place::Picture, self.raster, [0; 4])
        } else {
            let overhang = generated.and_then(|(kind, halo)| {
                crate::shape::overhang(kind, layer.effects, whole, self.raster, halo)
            });
            self.picture_canvas(source, whole, blur, shape, overhang)
        };
        self.draw_source(layer, &canvas, &whole.picture_only(blur.fades), false)?;
        let part = canvas.part(whole.crop_insets());
        self.blur(&canvas, blur, shape, part);
        Ok((canvas, whole.placed(blur.fades)))
    }

    /// The layer's picture and its margins at the resolution used for blur.
    /// A transform that enlarges it can use more of the source's detail.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn picture_canvas(
        &mut self,
        source: (u32, u32),
        whole: &LayerParams,
        blur: &Blur,
        shape: f64,
        overhang: Option<[crate::shape::ShapeExtent; 2]>,
    ) -> Canvas {
        let scale = whole.picture_scale(self.raster);
        // Converting a parent's rotation to GPU floats can turn a unit
        // vector into one a few parts in ten million longer. Keep the
        // resolution stable through a turn at either threshold.
        let unit = 1.0 + 1.0e-6;
        let larger = if scale <= unit {
            1
        } else if scale <= 2.0 * unit {
            2
        } else {
            4
        };
        let limit = self.largest_side();
        let deviations = deviations(blur, (1, 1), shape);
        let side = |frame: u32, source: u32, axis: usize| {
            let mut length = source
                .min(frame.saturating_mul(larger))
                .max(frame)
                .min(limit);
            let (extra, border) = if let Some(extents) = overhang {
                let extent = extents[axis];
                (extent.extra, if extent.border { 1.0 } else { 0.0 })
            } else if blur.fades {
                (0.0, 0.0)
            } else {
                return (length, 0);
            };
            let deviation = deviations[axis];
            let padding = |side: u32| {
                let side = f64::from(side);
                extra * side + reach(deviation * side).max(border)
            };
            // Fit each axis only if its filter needs more room than it has.
            // A stationary, fixed picture can fade at the texture edge.
            if (overhang.is_some() || !whole.sits_still())
                && padding(length) > f64::from((limit - length) / 2)
            {
                let reaches = 1.0 + 2.0 * extra + 8.0 * deviation;
                let most = (f64::from(limit - 2 * MARGIN_STEP - 4) / reaches) as u32;
                length = length.min(most.max(1));
            }
            (length, self.margin(padding(length), length))
        };
        let (width, x) = side(self.raster.0, source.0, 0);
        let (height, y) = side(self.raster.1, source.1, 1);
        let [x, y] = whole.projection_margins([width, height], [x, y]);
        self.canvas(Place::Picture, (width, height), [x, x, y, y])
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
    /// matte has nothing outside the frame, so only an inverted one leaves the
    /// layer there.
    fn halo_margins(&self, outline: Option<&LayerParams>, effects: &PictureEffects) -> [u32; 4] {
        if (self.bindings.matte).is_some_and(|(_, word)| !inverts(word)) {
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
        let past = outline.map_or(wanted, |params| params.past_frame(self.raster));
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

    fn stage_word(&self, matte: Option<&(wgpu::TextureView, f32)>) -> f32 {
        let lit = if self.lit { LIT_INPUT } else { 0.0 };
        let clear = if self.bindings.domain.is_hdr() {
            super::TRANSPARENT_BELOW
        } else {
            0.0
        };
        clear + lit + matte.map_or(0.0, |(_, word)| *word)
    }

    /// Draw a canvas into another one, shaped by the track matte.
    fn draw_canvas(
        &mut self,
        canvas: &Canvas,
        onto: &Canvas,
        params: &LayerParams,
        exact: bool,
    ) -> Result<(), MediaError> {
        let mut params = onto.framed(params);
        params.blend_mode = self.stage_word(self.matte.as_ref());
        let matte = (self.matte.as_ref()).map(|(view, word)| (view, *word));
        self.compositor
            .bind_canvas(canvas, &params, exact, self.bindings, matte, self.staging)?;
        self.push_layer(onto);
        Ok(())
    }

    /// Draw the layer from its own source, with only these of its parameters.
    fn draw_source<F: CompositorInput>(
        &mut self,
        layer: &CompositorLayer<'_, F>,
        canvas: &Canvas,
        params: &LayerParams,
        in_frame: bool,
    ) -> Result<(), MediaError> {
        let matte = self.matte.clone().filter(|_| in_frame);
        // A shape has its own inverse transform in pixels. Fit the margins
        // after its placement so both directions use the picture's aspect.
        let mut params = if layer.frame.shape().is_some() && params.carrier_on == 0.0 {
            canvas.framed(&LayerParams {
                carrier_on: 1.0,
                carrier: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                ..*params
            })
        } else {
            canvas.framed(params)
        };
        params.blend_mode = self.stage_word(matte.as_ref());
        let bindings = LayerBindings {
            matte: matte.as_ref().map(|(view, word)| (view, *word)),
            accumulator: None,
            below: Below::Opaque,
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
            shift: [0.0; 2],
        };
        let blurred = self.blurred(&source, deviation);
        let pass = blurred.onto_canvas(low);
        self.filter(Filter::Spread, &blurred.view, &canvas.view, &pass);
    }

    /// Add the glows and lay the shadows under. Each is made from the canvas as
    /// it came, so none of them sees another.
    fn halos(&mut self, canvas: &Canvas, effects: &PictureEffects) -> Result<Canvas, MediaError> {
        let height = f64::from(self.raster.1);
        let [low, high] = canvas.all();
        let whole = Plane::of(canvas, &canvas.view, [low, high], true);
        let mut result = canvas.clone();
        for glow in &effects.glows {
            let light = self.texture(Place::Light, canvas.size);
            let [red, green, blue] = linear(glow.tint, self.bindings.domain)?;
            let mut pass = Pass::reading(&whole, [0.0; 2], [1.0; 2]);
            pass.threshold = decode_bt709(single([glow.threshold])[0]);
            pass.lit = self.bindings.lit;
            pass.color = [red, green, blue, single([glow.tint_amount])[0]];
            self.filter(Filter::Bright, &canvas.view, &light, &pass);
            let source = BlurSource {
                canvas,
                view: &light,
                low,
                high,
                clear_outside: true,
                shift: [0.0; 2],
            };
            let blurred = self.blurred(&source, [glow.deviation * height; 2]);
            let mut pass = blurred.onto_canvas(low);
            // Applied where the light arrives: what leaves may be more than a
            // picture can hold.
            [pass.strength] = single([glow.strength]);
            result = self.onto(result, Filter::Glow, &blurred.view, canvas, &pass);
        }
        for shadow in &effects.shadows {
            let shift = shadow.offset.map(|share| share * height);
            let source = BlurSource {
                canvas,
                view: &canvas.view,
                low,
                high,
                clear_outside: true,
                shift,
            };
            let softness = shift.map(|shift| moved(shadow.deviation * height, shift));
            let blurred = self.blurred(&source, softness);
            let mut pass = blurred.onto_canvas(low);
            pass.shift = single(shift);
            let [red, green, blue] = linear(shadow.color, self.bindings.domain)?;
            pass.color = [red, green, blue, single([shadow.opacity])[0]];
            result = self.onto(result, Filter::Shadow, &blurred.view, canvas, &pass);
        }
        self.lit |= !effects.glows.is_empty();
        Ok(result)
    }

    /// Put one more thing on the finished part of a layer, which goes from one
    /// of two places to the other and leaves the shape as it is.
    fn onto(
        &mut self,
        mut canvas: Canvas,
        filter: Filter,
        source: &wgpu::TextureView,
        silhouette: &Canvas,
        pass: &Pass,
    ) -> Canvas {
        self.turn = !self.turn;
        let view = self.texture(Place::Result(self.turn), canvas.size);
        self.filter_over(filter, source, &canvas.view, &silhouette.view, &view, pass);
        canvas.view = view;
        canvas
    }

    /// Blur a part of a canvas by a deviation in texels, at the size that
    /// takes few of them.
    fn blurred(&mut self, source: &BlurSource<'_>, deviation: [f64; 2]) -> Plane {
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
                (length, [f64::from(GUARD); 2], [0.0; 2]),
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
            let onto = if axis == last {
                Place::Blurred
            } else {
                Place::Across
            };
            // Keep all rows until the vertical pass has read them. When
            // the texture is full, shift each axis only as we filter it.
            let mut shift = source.shift;
            if axis != last {
                shift[1] = 0.0;
            }
            let target = self.plane(onto, (length, around, shift), &plane, [1.0; 2]);
            let mut pass = Pass::reading(&plane, target.origin, [1.0; 2]);
            pass.axis[axis] = 1.0;
            (pass.taps, pass.weights) = gaussian(axes[axis].1);
            self.filter(Filter::Gauss, &plane.view, &target.view, &pass);
            plane = target;
        }
        plane
    }

    /// A place for `length` texels from grid texel 0 on, with some around them,
    /// made from `source` by a pass with this `ratio`. Where that is more than
    /// a texture holds, it is the part that is read `shift` texels away, in the
    /// texels of the canvas.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn plane(
        &mut self,
        place: Place,
        (length, around, shift): ([f64; 2], [f64; 2], [f64; 2]),
        source: &Plane,
        ratio: [f64; 2],
    ) -> Plane {
        let most = f64::from(self.largest_side());
        let ratio = [0, 1].map(|axis| source.ratio[axis] / ratio[axis]);
        let wanted = [0, 1].map(|axis| length[axis] + 2.0 * around[axis]);
        let size = wanted.map(|wanted| wanted.min(most));
        let origin = [0, 1].map(|axis| {
            let first = 0.0 - around[axis];
            // With no room for guard texels, put the samples exactly
            // where they will be read, including a fractional shadow shift.
            let read = -shift[axis] * ratio[axis];
            read.clamp(first, first + wanted[axis] - size[axis])
        });
        Plane {
            view: self.texture(place, (size[0] as u32, size[1] as u32)),
            origin,
            low: [0.0; 2],
            high: size,
            // At the texture limit there can be no guard texels for a
            // reduction or for the fractional part of a shadow offset.
            clear_outside: source.clear_outside && (size[0] < wanted[0] || size[1] < wanted[1]),
            ratio,
        }
    }

    fn push_layer(&mut self, canvas: &Canvas) {
        self.passes.push(PicturePass::Layer {
            index: self.staging.layers.len() - 1,
            replace: self.lit || self.bindings.domain.is_hdr(),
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
        let nothing = self.compositor.dummy_accumulator.0.clone();
        self.filter_over(filter, source, &nothing, &nothing, target, pass);
    }

    /// A filter that puts what it makes on or under the picture `below`.
    fn filter_over(
        &mut self,
        filter: Filter,
        source: &wgpu::TextureView,
        below: &wgpu::TextureView,
        silhouette: &wgpu::TextureView,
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
        let parts = self.compositor.picture_pipelines.parts(&gpu.device);
        let (validity, offset) = self.bindings.validity;
        let resources = [
            wgpu::BindingResource::TextureView(source),
            wgpu::BindingResource::Sampler(&self.compositor.sampler),
            uniform.as_entire_binding(),
            wgpu::BindingResource::TextureView(below),
            wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: validity,
                offset,
                size: NonZeroU64::new(4),
            }),
            wgpu::BindingResource::TextureView(silhouette),
        ];
        let entries: Vec<_> = (0..)
            .zip(resources)
            .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
            .collect();
        let bindings = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Kinewright picture effect bindings"),
            layout: &parts.bindings,
            entries: &entries,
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
