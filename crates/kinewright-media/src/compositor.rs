use std::{
    collections::{BTreeMap, HashMap},
    fs,
    num::NonZeroU64,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use half::f16;
use kinewright_core::{
    BlendMode, COLOR_NODE_LIMIT_PER_LAYER, ClipId, ColorContext, ColorCurveChannel,
    ColorDescription, ColorFailureKind, ColorNodeKind, ColorTransfer, ColorWheelChannel,
    ColorWheelsParams, CurvePoints, Effect, EffectId, EffectParameterDescriptor, EffectUniform,
    FrameTexture, LinearRgbaImage, LutNodeParams, MATTE_WINDOW_LIMIT, MatteChannel, MatteParams,
    MatteProofError, MediaError, MonitorProofMetadata, MonitorProofRenderKind, NodeDomainReport,
    ParamValue, ParticlePreset, Rational, ResolvedCurves, ShapeKind, TimeCode, TrackId,
    TransitionAxis, WorkingReference, WorkingSpace, classify_color_node,
    color_node_inactive_reason, effect_descriptor, managed_color_node_count,
};

use crate::{
    color_pipeline::{
        GradeDomain, PrimaryCorrection, encode_delivery_for_description,
        encode_monitor_rgba8_for_description,
    },
    conversion::{delivery_rgba16, monitor_rgba8},
    frame::WorkingFrame,
    lut::{CubeLut, parse_cube_lut},
    lut_store::LutLibrary,
    render::RenderScale,
    shape::ShapeParams,
    timeline::TransitionRenderParams,
};

/// The compositor's WGSL source.
///
/// Named rather than inlined into `create_shader_module` so the ABI fixtures
/// can assert against the very text the pipeline compiles — CC4 4.2 requires a
/// shader branch for every `ColorNodeKind`, and a test that read a second copy
/// could not prove that.
const COMPOSITOR_SHADER_SOURCE: &str =
    concat!(include_str!("compositor.wgsl"), include_str!("shape.wgsl"));

const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
// MO1 R2: the six transform words ride after the historical 46, so every
// pre-MO1 word keeps its offset. (The constant used to read 48 with only 46
// words on either side — two trailing zero words from the CC4 reclaim era;
// the `as_bytes` length assert below pins the constant to the layout now.)
const UNIFORM_FLOATS: usize = 81;
const UNIFORM_SIZE: u64 = UNIFORM_FLOATS as u64 * 4;
const UNIFORM_BYTES: usize = UNIFORM_FLOATS * 4;
/// `vec4<u32>` header of the CC3 grade buffer: active node count, curve
/// payload word offset, ABI version, reserved.
const GRADE_HEADER_BYTES: usize = 16;
/// Node record stride in words (CC3 3.2): `[kind, payload_word_offset,
/// bypass, hdr_lut, v0 .. v11]`.
const GRADE_NODE_WORDS: usize = 16;
/// Node record stride in bytes.
const GRADE_NODE_BYTES: usize = GRADE_NODE_WORDS * 4;
/// Word offset of `v0` inside a node record.
const GRADE_NODE_VALUE_OFFSET: usize = 4;
/// `v0 .. v11`, the per-kind value block of a node record.
const GRADE_NODE_VALUE_WORDS: usize = 12;
/// One curve slot: `[count, x0, y0, m0, ... x15, y15, m15]`.
const GRADE_CURVE_SLOT_WORDS: usize = 49;
/// A curve node owns four slots, ordered red, green, blue, master.
const GRADE_CURVE_PAYLOAD_WORDS: usize = 4 * GRADE_CURVE_SLOT_WORDS;
/// The storage-buffer ABI version written into `header.z`.
///
/// CC4 4.2 took this `1 -> 2`: the buffer carries node kinds whose
/// interpretation depends on a companion texture binding (the LUT atlas), so a
/// consumer that understands only the CC3 kinds cannot safely read it.
///
/// CC5 3.1 takes it `2 -> 3`: `v11` stopped being a reserved zero and became
/// the matte payload word offset, so a CC4 consumer would read a matte-gated
/// node as an unmasked correction applied to the whole raster.
const GRADE_ABI_VERSION: u32 = 3;

/// CC5 3.1: the matte block is 64 words (256 bytes) in the payload region.
const MATTE_BLOCK_WORDS: usize = 64;
/// CC5 3.1: one window occupies twelve words of the matte block.
const MATTE_WINDOW_WORDS: usize = 12;
/// CC5 3.1: window `j` starts at `MATTE_WINDOW_BASE_WORD + 12 * j`.
const MATTE_WINDOW_BASE_WORD: usize = 16;
const _: () = assert!(
    MATTE_WINDOW_BASE_WORD + MATTE_WINDOW_LIMIT * MATTE_WINDOW_WORDS == MATTE_BLOCK_WORDS,
    "the CC5 3.1 matte block is exactly its header plus four window slots"
);
/// Word index of `v11` inside a node record: the matte payload word offset.
///
/// `0` means *no matte*, unambiguous because `words[0]` is always the first
/// record's `kind`.
const GRADE_NODE_MATTE_OFFSET_WORD: usize = GRADE_NODE_VALUE_OFFSET + 11;
/// The `grade709` range of one curve-coordinate basis point.
const CURVE_BASIS_POINT_SCALE: f32 = 10_000.0;

/// CC4 4.1: managed LUT atlas slots per layer, one per *active* LUT node.
///
/// Mirrors Core's `LUT_NODE_LIMIT_PER_LAYER`, which is what the edit path
/// enforces; this constant is the GPU-side reason that limit exists, and the
/// limit-contract test asserts the two agree.
pub const COMPOSITOR_LUT_SLOTS_PER_LAYER: usize = 4;

/// CC4 4.1: the legacy external `cube_lut` compatibility stage owns the last
/// atlas slot, so no new binding is introduced for it.
pub const COMPOSITOR_LEGACY_LUT_SLOT: usize = 4;

/// CC4 4.1: total slots in the single depth-packed 3D atlas at binding 3.
pub const COMPOSITOR_LUT_ATLAS_SLOTS: usize = COMPOSITOR_LUT_SLOTS_PER_LAYER + 1;

/// CC4 4.1: the 3D texture dimension the compositor negotiates.
///
/// The worst-case atlas is `COMPOSITOR_LUT_ATLAS_SLOTS * MAX_CUBE_SIZE = 325`
/// texels deep, which exceeds the 256 that both `downlevel_defaults` and
/// `downlevel_webgl2_defaults` advertise.  Production negotiates
/// `wgpu::Limits::default()` (2048), so raising the floor to 512 changes no
/// production adapter's behaviour and makes the downlevel requirement explicit
/// instead of latent.
pub const COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D: u32 = 512;

/// How many distinct atlases the compositor keeps hot.
///
/// One entry would thrash whenever two layers of the same frame carry
/// different looks, which is the ordinary multi-layer case; a handful covers a
/// realistic stack.
const LUT_ATLAS_CACHE_ENTRIES: usize = 8;

/// The GPU memory the atlas cache may hold in retained atlases.
///
/// The count bound alone says nothing about size: eight worst-case
/// `65 x 65 x 325` atlases is about 168 MiB held purely as a reuse
/// optimization, the same failure mode `TEXTURE_POOL_MAX_BYTES` exists for. A
/// dropped atlas is simply rebuilt on demand, and the entry the current frame
/// is using is kept alive by its `Arc` regardless.
///
/// A cached atlas also retains a strong `Arc` to each source lattice (see
/// [`CachedLutSlot`]), so this budget bounds the retained CPU samples too: the
/// parsed lattice of a slot is the same 16 bytes per texel as the texel it was
/// uploaded to. Those lattices are normally already held by the published
/// [`LutLibrary`], so the retention usually costs nothing beyond the `Arc`.
const LUT_ATLAS_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The compositor's fragment stage binds two storage buffers: the read-only
/// managed colour-node stack (CC3 3.2) and MO2 R14's writable per-layer
/// validity flag (R10).  Keep this requirement next to the bind-group layout
/// so native device setup cannot accidentally negotiate it away.
pub const COMPOSITOR_REQUIRED_STORAGE_BUFFERS_PER_SHADER_STAGE: u32 = 2;

/// CC5 3.1's worst case is sixteen curve nodes that each carry a matte:
/// `16 + 16 * 64 + 16 * 4 * 49 * 4 + 16 * 64 * 4 = 17680` bytes, which no
/// longer fits the CC3 binding size.  The negotiated limit is the next power
/// of two, following CC3's stated convention.  The binding *count* stays `1`.
pub const COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE: u64 = 32_768;

/// The largest buffer [`grade_buffer_bytes_with_matte`] can produce, asserted
/// against the negotiated binding size by
/// `grade_buffer_worst_case_fits_the_binding_size`.
const GRADE_BUFFER_WORST_CASE_BYTES: usize = GRADE_HEADER_BYTES
    + COLOR_NODE_LIMIT_PER_LAYER * GRADE_NODE_BYTES
    + COLOR_NODE_LIMIT_PER_LAYER * GRADE_CURVE_PAYLOAD_WORDS * 4
    + COLOR_NODE_LIMIT_PER_LAYER * MATTE_BLOCK_WORDS * 4;

/// Add the minimum limits required by the production compositor to a device
/// request. This deliberately preserves stronger caller requirements while
/// making the shader ABI explicit for both headless and windowed devices.
#[must_use]
pub fn compositor_required_limits(mut limits: wgpu::Limits) -> wgpu::Limits {
    limits.max_storage_buffers_per_shader_stage = limits
        .max_storage_buffers_per_shader_stage
        .max(COMPOSITOR_REQUIRED_STORAGE_BUFFERS_PER_SHADER_STAGE);
    limits.max_storage_buffer_binding_size = limits
        .max_storage_buffer_binding_size
        .max(COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE);
    limits.max_texture_dimension_3d = limits
        .max_texture_dimension_3d
        .max(COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D);
    limits
}

#[derive(Clone)]
pub struct GpuContext {
    full_frame_readbacks: Arc<AtomicU64>,
    lost: Arc<AtomicBool>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    provenance: GpuProvenance,
    ledger: Arc<GpuLedger>,
}

/// MO2 R28: the compositors' live + idle GPU bytes — textures (pooled ones
/// included), buffers, upload staging, readback and validity flags — each
/// allocation charged once, from creation until its handle drops.
#[derive(Default)]
pub struct GpuLedger {
    live: AtomicU64,
    peak: AtomicU64,
}

impl GpuLedger {
    /// Bytes currently allocated.
    pub fn live_bytes(&self) -> u64 {
        self.live.load(Ordering::Relaxed)
    }

    /// The high-water mark.
    pub fn peak_bytes(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    pub(crate) fn charge<T>(self: &Arc<Self>, inner: T, bytes: u64) -> Ledgered<T> {
        let live = self.live.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.peak.fetch_max(live, Ordering::Relaxed);
        Ledgered(inner, bytes, Arc::clone(self))
    }
}

/// MO2 R28 (ME15): copy each staged layer into its source texture, ahead of
/// the frame's passes.
fn copy_uploads(encoder: &mut wgpu::CommandEncoder, frame: &FrameResources) {
    for layer in &frame.layers {
        if let (Some((staging, row)), Some((key, texture))) = (&layer.upload, &layer.source) {
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(*row),
                rows_per_image: Some(key.height),
            };
            let source = wgpu::TexelCopyBufferInfo {
                buffer: staging,
                layout,
            };
            let size = wgpu::Extent3d {
                width: key.width,
                height: key.height,
                depth_or_array_layers: 1,
            };
            #[cfg(test)]
            ledger_probes::count_upload_copy();
            encoder.copy_buffer_to_texture(source, texture.as_image_copy(), size);
        }
    }
}

/// One charged allocation; dropping it releases the charge.
pub(crate) struct Ledgered<T>(T, u64, Arc<GpuLedger>);
pub(crate) type HeldTexture = Ledgered<wgpu::Texture>;

impl<T> Deref for Ledgered<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Drop for Ledgered<T> {
    fn drop(&mut self) {
        self.2.live.fetch_sub(self.1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct GpuProvenance {
    #[cfg(test)]
    selected: Option<wgpu::AdapterInfo>,
    backend: String,
    adapter: String,
    software_fallback: bool,
    gpu_claim: bool,
}

impl GpuContext {
    /// Share the device and provenance while accounting only new test allocations.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn test_ledger_view(&self) -> Self {
        Self {
            ledger: Arc::default(),
            ..self.clone()
        }
    }

    /// Exact selected renderer identity for eval observations; no render claim.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn observed_adapter(&self) -> (String, String, bool) {
        (
            self.provenance.backend.clone(),
            self.provenance.adapter.clone(),
            self.provenance.software_fallback,
        )
    }
    #[must_use]
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let lost = Self::watch_loss(&device);
        Self {
            device,
            queue,
            lost,
            provenance: GpuProvenance {
                #[cfg(test)]
                selected: None,
                backend: "unknown".to_owned(),
                adapter: "unknown".to_owned(),
                software_fallback: false,
                gpu_claim: false,
            },
            ledger: Arc::default(),
            full_frame_readbacks: Arc::default(),
        }
    }

    /// Build a context from an already-created adapter/device pair.
    ///
    /// The native app shares eframe's wgpu device with the media renderer.
    /// Keeping the adapter info alongside that device is important because a
    /// monitor proof must identify the backend that actually rendered it.
    /// Callers that do not have adapter metadata should use [`Self::new`],
    /// which deliberately makes no GPU claim.
    #[must_use]
    pub fn new_with_adapter_info(
        device: wgpu::Device,
        queue: wgpu::Queue,
        info: wgpu::AdapterInfo,
    ) -> Self {
        let software_fallback = info.device_type == wgpu::DeviceType::Cpu;
        let lost = Self::watch_loss(&device);
        Self {
            device,
            queue,
            lost,
            provenance: GpuProvenance {
                #[cfg(test)]
                selected: Some(info.clone()),
                backend: info.backend.to_string(),
                adapter: info.name,
                software_fallback,
                gpu_claim: !software_fallback,
            },
            ledger: Arc::default(),
            full_frame_readbacks: Arc::default(),
        }
    }

    fn watch_loss(device: &wgpu::Device) -> Arc<AtomicBool> {
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Release));
        lost
    }
    pub(crate) fn device_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub(crate) fn poll_device_loss(&self) -> bool {
        // Destroy reports loss once queued work is drained; preserve normal panics otherwise.
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        self.device_lost()
    }

    /// Actual full-frame monitor/proof copies, excluding display flags and self-check.
    #[must_use]
    pub fn full_frame_readbacks(&self) -> u64 {
        self.full_frame_readbacks.load(Ordering::Relaxed)
    }

    /// MO2 R28: the GPU bytes every compositor on this context holds.
    #[must_use]
    pub fn ledger(&self) -> &GpuLedger {
        &self.ledger
    }

    /// The ledger alone, to read after the context is dropped (re-review B
    /// D6: the harness samples RSS with no GPU context held).
    #[cfg(test)]
    pub(crate) fn shared_ledger(&self) -> Arc<GpuLedger> {
        Arc::clone(&self.ledger)
    }

    #[cfg(test)]
    pub(crate) fn selected_adapter(&self) -> &wgpu::AdapterInfo {
        self.provenance.selected.as_ref().expect("selected adapter")
    }

    /// A texture charged at its bytes (uncompressed formats, one mip).
    pub(crate) fn charge_texture(&self, texture: wgpu::Texture) -> HeldTexture {
        let (size, texel) = (texture.size(), texture.format().block_copy_size(None));
        let texels = u64::from(size.width)
            * u64::from(size.height)
            * u64::from(size.depth_or_array_layers)
            * u64::from(texture.sample_count());
        self.ledger
            .charge(texture, texels * u64::from(texel.unwrap_or(16)))
    }

    pub(crate) fn charge_buffer(&self, buffer: wgpu::Buffer) -> Ledgered<wgpu::Buffer> {
        let bytes = buffer.size();
        self.ledger.charge(buffer, bytes)
    }

    /// Acquire a headless adapter and device for rendering.
    ///
    /// # Errors
    ///
    /// Returns a media error when no compatible adapter or device is available.
    pub fn headless(force_fallback_adapter: bool) -> Result<Self, MediaError> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter,
            compatible_surface: None,
        }))
        .map_err(|error| {
            MediaError::Backend(format!("could not acquire a wgpu adapter: {error}"))
        })?;
        let info = adapter.get_info();
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("Kinewright compositor device"),
            required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
            required_limits: compositor_required_limits(wgpu::Limits::default()),
            ..Default::default()
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).map_err(|error| {
                MediaError::Backend(format!("could not create a wgpu device: {error}"))
            })?;
        let mut context = Self::new_with_adapter_info(device, queue, info);
        if force_fallback_adapter {
            context.provenance.software_fallback = true;
            context.provenance.gpu_claim = false;
        }
        Ok(context)
    }

    /// Describe a monitor proof rendered at the document's full raster.
    ///
    /// Test-only: fixtures that only need the adapter provenance render a
    /// 1x1 document raster at full scale by construction. Production callers
    /// go through [`Self::monitor_proof_metadata_for`], which derives the
    /// claim instead of asserting it.
    #[cfg(test)]
    pub(crate) fn monitor_proof_metadata(&self) -> MonitorProofMetadata {
        self.monitor_proof_metadata_for(RenderScale::FullResolution, (1, 1), (1, 1))
    }

    /// Describe a monitor proof, deriving `full_resolution` from the render
    /// scale that was requested and the raster that came back.
    ///
    /// CC1 5 says a thumbnail, proxy, or stale cache cannot establish
    /// conformance. Comparing the rendered raster against the document raster
    /// alone is not enough to prove that: a proxy render is sized from the
    /// document too, so the two agree whenever the proxy bound does not bite
    /// (a 1280-wide or smaller document, for instance). The requested scale is
    /// the part that says whether a proxy path was taken at all, so both must
    /// hold.
    pub(crate) fn monitor_proof_metadata_for(
        &self,
        scale: RenderScale,
        rendered: (u32, u32),
        document: (u32, u32),
    ) -> MonitorProofMetadata {
        MonitorProofMetadata {
            render_kind: MonitorProofRenderKind::GpuPreview,
            backend: self.provenance.backend.clone(),
            adapter: self.provenance.adapter.clone(),
            software_fallback: self.provenance.software_fallback,
            gpu_claim: self.provenance.gpu_claim,
            full_resolution: matches!(scale, RenderScale::FullResolution) && rendered == document,
        }
    }
}

/// A composited frame encoded for the CC1 delivery target.
///
/// RGBA64LE, BT.709 transfer coded, quantized exactly once at 16 bits so the
/// export path's only 8-bit quantization is the YUV420P step.  Nominal white
/// is [`DELIVERY_INTERMEDIATE_WHITE`] (`65_280` = `255 << 8`), swscale's
/// convention for 16-bit RGB input, **not** `u16::MAX`.
///
/// [`DELIVERY_INTERMEDIATE_WHITE`]: crate::color_pipeline::DELIVERY_INTERMEDIATE_WHITE
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryFrame {
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Interleaved little-endian 16-bit RGBA samples.
    pub rgba64le: Vec<u8>,
}

pub struct CompositorLayer<'a, F = FrameTexture> {
    pub frame: &'a F,
    pub effects: &'a [Effect],
    pub transition: TransitionRenderParams,
    /// MO2 R1/R18: the layer's blend and role.
    pub mode: LayerMode,
}

/// MO3: the layers a composite shot's picture is made of, and the raster they
/// are drawn into. The result keeps its transparency.
pub struct CompositeSource<'a, F> {
    pub resolution: (u32, u32),
    pub layers: Vec<CompositorLayer<'a, F>>,
}

/// MO5: what shapes a layer.
pub struct MatteSource<'a, F> {
    /// Layers of one raster that name the same track share its picture.
    pub track: TrackId,
    pub channel: MatteChannel,
    pub invert: bool,
    /// What the track shows, a `Normal` layer. `None` is an empty matte.
    pub layer: Option<CompositorLayer<'a, F>>,
}

/// MO2 R1/R18/R32: how one resolved layer enters the composite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerMode {
    /// The blend onto the composite below the layer (R9).
    pub blend: BlendMode,
    /// Whether the layer draws its own pixels or grades the composite below.
    pub role: LayerRole,
}

/// MO2 R32: distinguishes adjustment instructions from pixel sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerRole {
    /// The layer's `frame` is its source (media, title, solid).
    Pixels,
    /// R18: the layer's `frame` is ignored; its source is the composite of
    /// the layers below it.
    Adjustment,
}

impl LayerMode {
    /// A `Normal` pixel layer: exactly the pre-MO2 layer.
    pub const NORMAL: Self = Self {
        blend: BlendMode::Normal,
        role: LayerRole::Pixels,
    };

    /// R12: the layer reads the accumulator, so the pass must split for it.
    const fn is_special(self) -> bool {
        !self.blend.is_normal() || matches!(self.role, LayerRole::Adjustment)
    }
}

/// MO2 R14: the blend selector word (0 = `Normal` with no snapshot).
const fn blend_word(blend: BlendMode) -> f32 {
    match blend {
        BlendMode::Normal => 0.0,
        BlendMode::Multiply => 1.0,
        BlendMode::Screen => 2.0,
        BlendMode::Overlay => 3.0,
        BlendMode::Darken => 4.0,
        BlendMode::Lighten => 5.0,
        BlendMode::Add => 6.0,
    }
}

/// MO2 R13: the selector of the full-raster Push backdrop draw.
const PUSH_BACKDROP_WORD: f32 = 7.0;

/// MO2 R10: a `Normal` layer blended and validated against the accumulator.
const VALIDATED_NORMAL_WORD: f32 = 8.0;

/// MO3: added to a draw's word when what lies below it may be transparent, as
/// it is inside a composite shot.
const TRANSPARENT_BELOW: f32 = 16.0;

/// MO3: added to an adjustment's word there. It replaces what lies below it
/// with a graded copy, transparency included, instead of covering it.
const REPLACES_BELOW: f32 = 32.0;

/// MO3: `LayerParams::input_linear` for a composite shot's picture, whose
/// colour is linear and already multiplied by its alpha.
const PREMULTIPLIED_INPUT: f32 = 2.0;

/// MO5: added to a draw's word when a track matte shapes it, and which part of
/// the matte's picture is read.
const TRACK_MATTE: f32 = 64.0;
const TRACK_MATTE_LUMA: f32 = 128.0;
const TRACK_MATTE_INVERT: f32 = 256.0;

/// The word that tells the shader how a layer meets what lies below it.
fn draw_word(mode: LayerMode, bindings: &LayerBindings<'_>, lit: bool) -> f32 {
    let mut word = if bindings.accumulator.is_some() && mode.blend.is_normal() {
        VALIDATED_NORMAL_WORD
    } else {
        blend_word(mode.blend)
    };
    if lit {
        word += picture_passes::LIT_INPUT;
    }
    if bindings.below != Below::Opaque {
        word += TRANSPARENT_BELOW;
        if bindings.below == Below::Lit {
            word += picture_passes::LIT_BELOW;
        }
        if mode.role == LayerRole::Adjustment {
            word += REPLACES_BELOW;
        }
    }
    word
}

/// Store a shader composite directly inside a shot. The frame's opaque
/// emission passes through the fixed-function blend unchanged.
const fn draw_step(index: usize, blended: bool, inside_shot: bool) -> Step {
    if blended && inside_shot {
        Step::Replace(index)
    } else {
        Step::Draw(index)
    }
}

/// Does this layer read what lies below it, so the pass must split for it?
fn reads_below<F: CompositorInput>(layer: &CompositorLayer<'_, F>) -> bool {
    layer.mode.is_special() || layer.transition.backdrop.is_some()
}

/// MO3: the shot this layer shows. An adjustment draws no pixels of its own.
fn shot_of<'a, F: CompositorInput>(
    layer: &CompositorLayer<'a, F>,
) -> Option<CompositeSource<'a, F>> {
    match layer.mode.role {
        LayerRole::Pixels => layer.frame.composite(),
        LayerRole::Adjustment => None,
    }
}

/// Which layer's grade buffer carries the CC5 3.2 matte-debug selector.
///
/// The selector is a word of the *layer's own* storage buffer, not a global
/// render mode, so it is resolved per layer and every other layer renders
/// colour exactly as it always did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatteDebugSelection {
    /// Index into the composited layer slice.
    layer_index: usize,
    /// The colour node, key or mask to show.
    view: clip_matte::CoverageView,
}

/// The colour node whose matte coverage [`Compositor::render_matte`] renders.
///
/// `clip` is carried only so the typed [`MatteProofError`] failures can name
/// the clip a caller asked about; the compositor itself addresses layers
/// positionally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatteRenderTarget {
    /// Index into the composited layer slice.
    pub layer_index: usize,
    /// The clip the layer was staged from, for error reporting.
    pub clip: ClipId,
    /// The matte-carrying colour node on that layer.
    pub effect: EffectId,
}

/// Resolve a matte-proof target to its index among a layer's *active* nodes.
///
/// CC5 3.2: an inactive node is not written to the buffer and therefore shifts
/// the indices of the nodes after it, so the active index is resolved at the
/// requested frame from the same evaluated effects the serializer walks. A
/// target that is inactive, carries no matte, is not a colour node, or is
/// absent fails typed rather than silently selecting a different node.
fn matte_debug_active_index(
    effects: &[Effect],
    clip: ClipId,
    effect_id: EffectId,
) -> Result<usize, MatteProofError> {
    let mut active = 0_usize;
    for effect in effects {
        let is_target = effect.id == effect_id;
        let Some(_kind) = classify_color_node(effect) else {
            if is_target {
                return Err(MatteProofError::NotAColorNode {
                    clip,
                    effect: effect_id,
                    name: effect.name.clone(),
                });
            }
            continue;
        };
        if !effect.enabled {
            if is_target {
                return Err(MatteProofError::NodeInactive {
                    reason: "disabled".to_owned(),
                });
            }
            continue;
        }
        if let Some(reason) = color_node_inactive_reason(effect) {
            if is_target {
                return Err(MatteProofError::NodeInactive {
                    reason: reason.as_str().to_owned(),
                });
            }
            continue;
        }
        if is_target {
            if !MatteParams::from_effect(effect).has_matte() {
                return Err(MatteProofError::NoMatte);
            }
            return Ok(active);
        }
        active += 1;
    }
    Err(MatteProofError::EffectNotFound {
        clip,
        effect: effect_id,
    })
}

#[doc(hidden)]
pub trait CompositorInput {
    const FORMAT: wgpu::TextureFormat;
    const BYTES_PER_PIXEL: u32;
    const LINEAR: bool;

    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn upload_bytes(&self) -> Vec<u8>;
    /// Origin of this draw, available on the decoded proof layers.
    fn proof_clip(&self) -> Option<ClipId> {
        None
    }
    /// MO3: the layers this input is drawn from, for a composite shot. Its
    /// `width` and `height` are then that raster's, and it is never uploaded.
    fn composite(&self) -> Option<CompositeSource<'_, Self>>
    where
        Self: Sized,
    {
        None
    }
    /// MO5: what shapes this layer, for a clip with a track matte.
    fn matte(&self) -> Option<MatteSource<'_, Self>>
    where
        Self: Sized,
    {
        None
    }
    fn residency(&self) -> Option<(ResidencyKey, std::sync::Weak<Vec<f16>>)> {
        None
    }
    /// The shape to draw in place of a picture. It looks as the layer's
    /// `shape` effect says, and it is never uploaded.
    fn shape(&self) -> Option<ShapeKind> {
        None
    }
    /// Particle preset, clip source frame and project frame rate.
    fn particles(&self) -> Option<(ParticlePreset, TimeCode, Rational)> {
        None
    }
    /// A shot drawn on one surface of this model, separate from a flat shot layer.
    fn model_screen(&self) -> Option<(&str, CompositeSource<'_, Self>)>
    where
        Self: Sized,
    {
        None
    }
    fn model(&self) -> Option<&crate::model::ModelFrame> {
        None
    }

    fn write_upload(
        &self,
        mapped: &mut wgpu::BufferViewMut,
        pitch: usize,
    ) -> Result<(), MediaError> {
        let bytes = self.upload_bytes();
        #[cfg(test)]
        s3b_tests::intermediate(bytes.len());
        write_upload_rows(
            &bytes,
            mapped,
            pitch,
            self.width(),
            self.height(),
            Self::BYTES_PER_PIXEL,
        )
    }
}

fn write_upload_rows(
    bytes: &[u8],
    mapped: &mut wgpu::BufferViewMut,
    pitch: usize,
    width: u32,
    height: u32,
    stride: u32,
) -> Result<(), MediaError> {
    let row = width as usize * stride as usize;
    let rows = height as usize;
    if row == 0 || bytes.len() != row * rows {
        return Err(MediaError::Backend(
            "invalid compositor input frame".to_owned(),
        ));
    }
    if pitch == row {
        mapped.slice(..bytes.len()).copy_from_slice(bytes);
        return Ok(());
    }
    for (index, source) in bytes.chunks_exact(row).enumerate() {
        let start = index * pitch;
        mapped.slice(start..start + row).copy_from_slice(source);
    }
    Ok(())
}

fn readback_worker_count(pixel_count: usize) -> usize {
    if pixel_count < 262_144 {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(8)
    }
}

impl CompositorInput for FrameTexture {
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
    const BYTES_PER_PIXEL: u32 = 4;
    const LINEAR: bool = false;

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn upload_bytes(&self) -> Vec<u8> {
        (*self.rgba).clone()
    }

    fn write_upload(
        &self,
        mapped: &mut wgpu::BufferViewMut,
        pitch: usize,
    ) -> Result<(), MediaError> {
        write_upload_rows(&self.rgba, mapped, pitch, self.width, self.height, 4)
    }
}

impl CompositorInput for WorkingFrame {
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
    const BYTES_PER_PIXEL: u32 = 8;
    const LINEAR: bool = true;

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn upload_bytes(&self) -> Vec<u8> {
        self.upload_bytes()
    }

    fn write_upload(
        &self,
        mapped: &mut wgpu::BufferViewMut,
        pitch: usize,
    ) -> Result<(), MediaError> {
        #[cfg(target_endian = "little")]
        return write_upload_rows(
            bytemuck::cast_slice(&self.pixels),
            mapped,
            pitch,
            self.width,
            self.height,
            8,
        );
        #[cfg(target_endian = "big")]
        {
            if self.width == 0
                || self.pixels.len() != self.width as usize * self.height as usize * 4
            {
                return Err(MediaError::Backend(
                    "invalid compositor input frame".to_owned(),
                ));
            }
            for (index, row) in self
                .pixels
                .chunks_exact(self.width as usize * 4)
                .enumerate()
            {
                for (column, value) in row.iter().enumerate() {
                    let start = index * pitch + column * 2;
                    mapped
                        .slice(start..start + 2)
                        .copy_from_slice(&value.to_le_bytes());
                }
            }
            Ok(())
        }
    }
}

/// PF1 G-1/K-6: who a monitor frame is for. Only the live preview monitor
/// encodes through the exact BT.709 table; proofs, thumbnails and every other
/// caller keep the f32 encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MonitorPurpose {
    Proof,
    LiveMonitor,
}

#[cfg(test)]
thread_local! {
    static LIVE_TABLE_FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Frames this thread has encoded through the G-1 table (routing tests).
#[cfg(test)]
pub(crate) fn live_table_frames() -> usize {
    LIVE_TABLE_FRAMES.with(std::cell::Cell::get)
}

pub struct Compositor {
    gpu: GpuContext,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// The sampler used when a layer is a pixel-exact 1:1 blit; see
    /// [`Compositor::is_pixel_exact_blit`].
    point_sampler: wgpu::Sampler,
    pipeline: wgpu::RenderPipeline,
    linear_pipeline: wgpu::RenderPipeline,
    /// Set only on the isolated pipelines for an instrumented working proof.
    domain_frame: Option<i64>,
    replace_pipeline: wgpu::RenderPipeline,
    picture_pipelines: picture_passes::PicturePipelines,
    model_pipelines: model::Pipelines,
    particle_pipeline: OnceLock<wgpu::RenderPipeline>,
    particle_tile_pipeline: OnceLock<wgpu::RenderPipeline>,
    lut_cache: Mutex<HashMap<PathBuf, CachedCubeLut>>,
    /// The `S = 2` identity lattice bound in the legacy slot when no layer
    /// effect supplies one.  Held once, not rebuilt per frame, so its `Arc`
    /// identity is stable and the atlas cache below actually hits.
    identity_lut: Arc<CubeLut>,
    /// CC4 4.1's mandatory atlas cache, most recently used first. Keyed by the
    /// ordered slot signature, so playback re-uploads only when the bound set
    /// changes.
    lut_atlas_cache: Mutex<Vec<Arc<LutAtlas>>>,
    /// Per-layer source textures are recycled across `render` calls. Playback
    /// composites the same raster every frame, so allocating and destroying a
    /// texture per layer per frame is pure overhead; the frame's upload copy
    /// (ME15) still replaces the full contents, so no stale pixels survive.
    texture_pool: Mutex<TexturePool>,
    /// MO2 R12/R14: the cached 1x1 accumulator every fast-path draw binds.
    dummy_accumulator: (wgpu::TextureView, Ledgered<()>),
    /// MO2 R14: the validity slot the Push backdrop binds; never written.
    dummy_validity: Ledgered<wgpu::Buffer>,
    /// What a layer that is no shape binds.
    no_shape: Ledgered<wgpu::Buffer>,
    /// MO2 R10: per-layer validity slot stride (the storage offset alignment).
    validity_stride: u64,
    /// MO2 R10 (ME11): an all-`Normal` frame's flag slots, recycled (B8).
    flag_pool: Mutex<Option<Ledgered<wgpu::Buffer>>>,
    /// MO2 R12/R13: accumulator snapshots taken, for the copy-count probes.
    accumulator_copies: AtomicU64,
    /// MO2 R28 (ME15/ME16): resources a submission may still use — failed
    /// and unfinished frames, atlas staging — charged until a poll marks the
    /// submission done.
    retired: Mutex<Vec<(Arc<AtomicBool>, FrameResources)>>,
    upload_ring: Mutex<upload_ring::UploadRing>,
}

#[path = "clip_matte.rs"]
mod clip_matte;
mod domains;
mod model;
mod particles;
#[path = "upload_ring.rs"]
mod upload_ring;

#[path = "picture_place.rs"]
mod picture_place;

#[path = "picture_passes.rs"]
mod picture_passes;

impl Drop for Compositor {
    fn drop(&mut self) {
        crate::display::complete(&self.gpu, self.gpu.queue.submit([]));
        loop {
            // A retired failed frame owns its Writing lease until swept.
            self.sweep_retired();
            #[cfg(test)]
            s3b_tests::swept();
            let mut ring = self
                .upload_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            ring.advance();
            if !ring.pending() {
                break;
            }
            drop(ring);
            let _ = frame_poll(&self.gpu.device, wgpu::PollType::Poll);
            std::thread::yield_now();
        }
    }
}

/// MO2 R28 (ME15): the longest a failed frame waits for its queued writes.
const FAILED_FRAME_WAIT: Duration = Duration::from_millis(100);

/// MO2 R28 (ME16): every frame-path wait polls through here, so the tests can
/// observe and override it (`ledger_probes::hook`).
pub(crate) fn frame_poll(
    device: &wgpu::Device,
    wait: wgpu::PollType,
) -> Result<wgpu::PollStatus, wgpu::PollError> {
    #[cfg(test)]
    if let Some(result) = ledger_probes::hook(device, &wait) {
        return result;
    }
    device.poll(wait)
}

/// The number of distinct (width, height, format) shapes the pool retains.
/// A resized preview or a proxy/full-raster switch must not accumulate
/// textures for every raster the session has ever used.
const TEXTURE_POOL_MAX_SHAPES: usize = 8;

/// The number of idle textures retained per shape. This bounds the pool by
/// the deepest layer stack that has actually been composited at that shape.
const TEXTURE_POOL_MAX_PER_SHAPE: usize = 8;

/// The total GPU memory the recycling pool may hold in idle textures.
///
/// The count bounds alone say nothing about size: eight shapes of eight
/// `Rgba16Float` 3840x2160 textures is roughly 4 GiB of resident VRAM held
/// purely as a reuse optimization, which is more than many cards have. 256 MiB
/// still covers a deep layer stack at one working raster (a 4K `Rgba16Float`
/// source texture is about 31.6 MiB) while staying a small fraction of a
/// modern GPU's memory.
const TEXTURE_POOL_MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TexturePoolKey {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    /// MO3: a composite shot's raster, which is drawn into.
    drawn: bool,
}

/// Bytes one idle texture of this shape occupies. Every pooled format is
/// uncompressed with a 1x1 block, so the block copy size is the pixel stride.
fn texture_pool_bytes(key: TexturePoolKey) -> u64 {
    let bytes_per_pixel = u64::from(key.format.block_copy_size(None).unwrap_or(8));
    u64::from(key.width)
        .saturating_mul(u64::from(key.height))
        .saturating_mul(bytes_per_pixel)
}

fn layer_pool_key<F: CompositorInput>(width: u32, height: u32) -> TexturePoolKey {
    TexturePoolKey {
        width,
        height,
        format: F::FORMAT,
        drawn: false,
    }
}

fn upload_row_layout(width: u32, height: u32, bytes_per_pixel: u32) -> Option<(u32, u32, u64)> {
    let row = width.checked_mul(bytes_per_pixel)?;
    let pitch = row.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)?;
    let bytes = u64::from(pitch).checked_mul(u64::from(height))?;
    Some((row, pitch, bytes))
}

/// Idle source textures kept for recycling, bounded by shape count, per-shape
/// depth, and total bytes, and evicted least-recently-used shape first.
#[derive(Default)]
struct TexturePool {
    shapes: HashMap<TexturePoolKey, Vec<HeldTexture>>,
    /// Every retained shape, least recently used first.
    recency: Vec<TexturePoolKey>,
    bytes: u64,
    residents: HashMap<ResidencyKey, Resident>,
    retiring: Vec<Resident>,
    resident_bytes: u64,
    models: model::Cache,
}

impl TexturePool {
    fn touch(&mut self, key: TexturePoolKey) {
        if let Some(index) = self.recency.iter().position(|candidate| *candidate == key) {
            self.recency.remove(index);
        }
        self.recency.push(key);
    }

    fn take(&mut self, key: TexturePoolKey) -> Option<HeldTexture> {
        let texture = self.shapes.get_mut(&key)?.pop()?;
        self.bytes = self.bytes.saturating_sub(texture_pool_bytes(key));
        self.touch(key);
        Some(texture)
    }

    fn store(&mut self, key: TexturePoolKey, texture: HeldTexture) {
        self.touch(key);
        let textures = self.shapes.entry(key).or_default();
        if textures.len() >= TEXTURE_POOL_MAX_PER_SHAPE {
            texture.destroy();
            return;
        }
        textures.push(texture);
        self.bytes = self.bytes.saturating_add(texture_pool_bytes(key));
    }

    fn over_budget(&self) -> bool {
        self.bytes > TEXTURE_POOL_MAX_BYTES || self.shapes.len() > TEXTURE_POOL_MAX_SHAPES
    }

    fn drop_shape(&mut self, key: TexturePoolKey) {
        for texture in self.shapes.remove(&key).unwrap_or_default() {
            self.bytes = self.bytes.saturating_sub(texture_pool_bytes(key));
            texture.destroy();
        }
    }

    /// Bring the pool back inside its budgets.
    ///
    /// `hot` names the shapes the frame that just finished used. Clearing the
    /// whole pool on the ninth shape would throw those away and guarantee a
    /// reallocation on the very next frame, so cold shapes go first and their
    /// textures are explicitly destroyed rather than left for a later drop.
    fn evict(&mut self, hot: &[TexturePoolKey]) {
        let mut index = 0;
        while self.over_budget() && index < self.recency.len() {
            let key = self.recency[index];
            if hot.contains(&key) {
                index += 1;
                continue;
            }
            self.recency.remove(index);
            self.drop_shape(key);
        }
        let mut index = 0;
        while self.bytes > TEXTURE_POOL_MAX_BYTES && index < self.recency.len() {
            let key = self.recency[index];
            match self.shapes.get_mut(&key).and_then(Vec::pop) {
                Some(texture) => {
                    self.bytes = self.bytes.saturating_sub(texture_pool_bytes(key));
                    texture.destroy();
                }
                None => index += 1,
            }
        }
    }
}

const RESIDENT_MAX_BYTES: u64 = 64 * 1024 * 1024;
const RESIDENT_MAX_ENTRIES: usize = 128;
const RESIDENT_EXPIRY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ResidentContent {
    Video(Arc<crate::render::VideoSourceKey>),
    Generated(crate::render::TitleCacheKey),
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResidencyKey {
    content: ResidentContent,
    at: kinewright_core::TimeCode,
    allocation: usize,
    shape: (u32, u32),
}

impl ResidencyKey {
    pub(crate) fn new(
        content: ResidentContent,
        at: kinewright_core::TimeCode,
        frame: &WorkingFrame,
    ) -> Self {
        Self {
            content,
            at,
            allocation: Arc::as_ptr(&frame.pixels) as usize,
            shape: (frame.width, frame.height),
        }
    }
}

struct Resident {
    pixels: std::sync::Weak<Vec<f16>>,
    texture: Arc<HeldTexture>,
    shape: TexturePoolKey,
    used: std::time::Instant,
    done: Arc<AtomicBool>,
    prefetched: bool,
}

impl Resident {
    fn can_recycle(&self) -> bool {
        self.done.load(Ordering::Acquire) && Arc::strong_count(&self.texture) == 1
    }
}

impl TexturePool {
    fn resident(&mut self, key: &ResidencyKey) -> Option<Arc<HeldTexture>> {
        let entry = self.residents.get(key)?;
        entry.pixels.upgrade()?;
        Some(entry.texture.clone())
    }

    fn can_fit(&self, bytes: u64) -> bool {
        self.resident_bytes.saturating_add(bytes) <= RESIDENT_MAX_BYTES
            && self.residents.len() + self.retiring.len() < RESIDENT_MAX_ENTRIES
    }

    fn publish(&mut self, frame: &FrameResources, done: &Arc<AtomicBool>) {
        self.models.publish(&frame.models);
        let layers = frame.layers.iter();
        let graphics = layers.clone().filter(|layer| layer.is_graphic());
        let rest = layers.filter(|layer| !layer.is_graphic());
        for layer in graphics.chain(rest) {
            let (Some((key, pixels)), Some((shape, texture))) = (&layer.residency, &layer.source)
            else {
                continue;
            };
            if let Some(entry) = self
                .residents
                .get_mut(key)
                .filter(|entry| Arc::ptr_eq(&entry.texture, texture))
            {
                entry.done = done.clone();
                entry.used = std::time::Instant::now();
                entry.prefetched = false;
            } else if let Some(entry) = self
                .retiring
                .iter_mut()
                .find(|e| Arc::ptr_eq(&e.texture, texture))
            {
                entry.done = done.clone();
            } else if layer.upload.is_some()
                && !self.residents.contains_key(key)
                && texture_pool_bytes(*shape) <= RESIDENT_MAX_BYTES
            {
                if !self.make_room(texture_pool_bytes(*shape), Some(frame)) {
                    continue;
                }
                self.resident_bytes += texture_pool_bytes(*shape);
                self.residents.insert(
                    key.clone(),
                    Resident {
                        pixels: pixels.clone(),
                        texture: texture.clone(),
                        shape: *shape,
                        used: std::time::Instant::now(),
                        done: done.clone(),
                        prefetched: false,
                    },
                );
            }
        }
    }

    fn make_room(&mut self, bytes: u64, frame: Option<&FrameResources>) -> bool {
        if !self.can_fit(bytes) && !self.retiring.is_empty() {
            self.maintain(false);
        }
        while !self.can_fit(bytes) {
            let Some((key, entry)) = self
                .residents
                .iter()
                .filter(|(_, entry)| !entry.prefetched)
                .filter(|(_, entry)| frame.is_none_or(|f| !f.samples(&entry.texture)))
                .min_by_key(|(key, entry)| {
                    (
                        frame.is_none() && matches!(key.content, ResidentContent::Generated(_)),
                        entry.used,
                    )
                })
            else {
                return false;
            };
            if frame.is_none() && !entry.can_recycle() {
                return false;
            }
            let key = key.clone();
            self.retiring
                .push(self.residents.remove(&key).expect("selected resident"));
            self.maintain(false);
        }
        true
    }

    fn maintain(&mut self, clear: bool) {
        self.models.maintain(clear);
        let now = std::time::Instant::now();
        let expired: Vec<_> = self
            .residents
            .iter()
            .filter(|(_, e)| {
                clear
                    || now.duration_since(e.used) >= RESIDENT_EXPIRY
                    || (e.prefetched && e.pixels.strong_count() == 0)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.retiring
                .push(self.residents.remove(&key).expect("selected resident"));
        }
        let mut index = 0;
        while index < self.retiring.len() {
            let entry = &self.retiring[index];
            if entry.can_recycle() {
                let entry = self.retiring.swap_remove(index);
                self.resident_bytes -= texture_pool_bytes(entry.shape);
                self.store(
                    entry.shape,
                    Arc::try_unwrap(entry.texture)
                        .unwrap_or_else(|_| unreachable!("sole pool owner")),
                );
            } else {
                index += 1;
            }
        }
        self.evict(&[]);
    }
}

/// MO2 R28 (ME15): a staged source — pool key, texture, staging + row bytes.
type LayerUpload = (
    TexturePoolKey,
    HeldTexture,
    (Arc<Ledgered<wgpu::Buffer>>, u32),
);

struct LayerResources {
    plain_linear: bool,
    /// The uploaded source texture; `None` for an adjustment or a backdrop,
    /// which sample an accumulator snapshot instead.
    source: Option<(TexturePoolKey, Arc<HeldTexture>)>,
    /// MO2 R28 (ME15): the source's staging buffer and its padded row bytes,
    /// copied into `source` at the head of the frame's commands.
    upload: Option<(Arc<Ledgered<wgpu::Buffer>>, u32)>,
    residency: Option<(ResidencyKey, std::sync::Weak<Vec<f16>>)>,
    /// The atlas this layer's bind group reads; held so the texture outlives
    /// the queue submission even if the cache evicts it meanwhile.
    _lut_atlas: Arc<LutAtlas>,
    _uniform: Ledgered<wgpu::Buffer>,
    _grade: Ledgered<wgpu::Buffer>,
    _shape: Option<Ledgered<wgpu::Buffer>>,
    /// MO2 R28: this draw's uniform + grade queue-write staging.
    _staging: Ledgered<()>,
    bind_group: wgpu::BindGroup,
}

/// Everything one composite binds, kept until its readback has been
/// submitted, then recycled.
#[derive(Default)]
struct FrameResources {
    /// Some of the frame's light can lie beyond the covered pixels.
    has_glow: bool,
    upload_batch: Option<upload_ring::UploadLease>,
    layers: Vec<LayerResources>,
    domains: Option<Box<domains::Measurements>>,
    /// MO2 R13: pooled accumulator snapshots A (and B), and MO3 composite
    /// shot rasters with snapshots of their own.
    snapshots: Vec<(TexturePoolKey, HeldTexture)>,
    /// MO2 R10: a split frame's sticky validity flags, slot = layer.
    validity: Option<Ledgered<wgpu::Buffer>>,
    /// MO2 R10 (ME11): an all-`Normal` frame's pooled flags, slot = layer.
    pooled_flags: Option<Ledgered<wgpu::Buffer>>,
    /// MO2 R28 (ME16): the output, an unfinished readback's buffer, and
    /// atlas staging, held while their submission may still run.
    output: Option<HeldTexture>,
    buffers: Vec<Ledgered<wgpu::Buffer>>,
    /// The stages of the layers with a blur, a glow or a shadow.
    pictures: Vec<picture_passes::PictureJob>,
    particles: Vec<particles::Draw>,
    models: Vec<model::Pass>,
    _pick: Option<model::PickResources>,
    #[cfg(feature = "blood-smear")]
    _staging: Option<Ledgered<()>>,
    /// MO2 R28 (ME16): set when the readback wait ended without completion
    /// (a poll error, device loss); true once the submission completes.
    pending: Option<Arc<AtomicBool>>,
}

impl LayerResources {
    fn is_graphic(&self) -> bool {
        self.residency
            .as_ref()
            .is_some_and(|(key, _)| matches!(key.content, ResidentContent::Generated(_)))
    }
}

impl FrameResources {
    fn samples(&self, texture: &Arc<HeldTexture>) -> bool {
        self.layers.iter().any(|layer| {
            layer
                .source
                .as_ref()
                .is_some_and(|(_, sampled)| Arc::ptr_eq(sampled, texture))
        })
    }
}

/// Linear colour and coverage. A glow can contribute colour at zero coverage.
pub(crate) struct LayerImage {
    pub image: LinearRgbaImage,
    pub has_glow: bool,
}

/// One entry of a frame's schedule.
enum Step {
    /// Draw `FrameResources::layers[index]` over the accumulator.
    Draw(usize),
    /// MO3: draw `FrameResources::layers[index]` in place of what the
    /// accumulator holds; the shader has already blended the two.
    Replace(usize),
    /// End the pass and copy the accumulator into snapshot `index`.
    Snapshot(usize),
    /// End the pass and run `FrameResources::pictures[index]`.
    Picture(usize),
}

/// A shot can contain a model and a model can show a shot. Stage both
/// after their inputs so every texture is finished before its first use.
enum SourcePass {
    Shot { raster: usize, steps: Vec<Step> },
    Model(usize),
}

/// Where one raster's layers are staged. A shot's layers stage into the same
/// frame as the layers around it.
struct Staging<'f> {
    layers: &'f mut Vec<LayerResources>,
    snapshots: &'f mut Vec<(TexturePoolKey, HeldTexture)>,
    upload_batch: &'f mut Option<upload_ring::UploadLease>,
    flags: &'f wgpu::Buffer,
    domains: Option<&'f mut domains::Measurements>,
    sources: Vec<SourcePass>,
    pictures: &'f mut Vec<picture_passes::PictureJob>,
    particles: &'f mut Vec<particles::Draw>,
    models: &'f mut Vec<model::Pass>,
    buffers: &'f mut Vec<Ledgered<wgpu::Buffer>>,
    scratch: picture_passes::Scratch,
}

/// One raster to stage: the frame itself, or a composite shot's picture.
#[derive(Clone, Copy)]
struct Raster {
    domain: GradeDomain,
    width: u32,
    height: u32,
    /// MO3: the validity slot of the layer showing this shot, which speaks
    /// for everything inside it. `None` for the frame: one slot per layer.
    shot_slot: Option<u64>,
}

impl Raster {
    /// A frame of its own, not inside a shot.
    const fn frame(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            shot_slot: None,
            domain: GradeDomain::Sdr709,
        }
    }
}

#[derive(Clone, Copy)]
enum Readback {
    Frame(u32, u32),
    Pixel(u32, u32),
}

/// What a frame's layers are drawn onto.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ground {
    Black,
    /// Nothing, so the frame keeps its transparency.
    Transparent,
}

/// MO3: what the layers below a draw have left.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Below {
    /// The frame, which is black where nothing was drawn.
    Opaque,
    /// A shot, which may be transparent.
    Transparent,
    /// A shot with light that covers nothing.
    Lit,
}

/// What one draw reads besides its own uniforms.
struct LayerBindings<'a> {
    domain: GradeDomain,
    /// Mask and original raster for the stage that places the layer.
    mask: Option<(&'a Effect, (u32, u32))>,
    /// The snapshot below an adjustment, or a finished shot, particle or model layer.
    source: Option<&'a wgpu::TextureView>,
    /// MO3: `source` carries transparency, multiplied into its colour.
    premultiplied: bool,
    below: Below,
    /// The backdrop to blend in the shader, if the raster needs a snapshot.
    accumulator: Option<&'a wgpu::TextureView>,
    /// The validity slot and its byte offset.
    validity: (&'a wgpu::Buffer, u64),
    counters: Option<&'a wgpu::Buffer>,
    /// MO5: the picture that shapes this draw, at this raster's size, and how
    /// the shader reads it.
    matte: Option<(&'a wgpu::TextureView, f32)>,
    /// `source` has light that covers nothing.
    lit: bool,
    /// This draw is only a stage of the layer.
    part: Option<picture_passes::Part>,
}

impl LayerBindings<'_> {
    fn step(&self, index: usize) -> Step {
        let blended = self.domain.is_hdr() || self.accumulator.is_some();
        draw_step(index, blended, self.below != Below::Opaque)
    }

    fn can_use_linear_over<F>(&self, layer: &CompositorLayer<'_, F>, params: &LayerParams) -> bool {
        !self.domain.is_hdr()
            && self.part.is_none()
            && self.accumulator.is_none()
            && self.matte.is_none()
            && !self.lit
            && params.input_linear >= 1.0
            && params.fade_mix == 0.0
            && params.coverage_on == 0.0
            && layer.mode == LayerMode::NORMAL
            && layer
                .effects
                .iter()
                .all(|e| matches!(e.name.as_str(), "transform" | "opacity"))
    }

    fn input_mode<F: CompositorInput>(&self, effects: &[Effect]) -> Result<f32, MediaError> {
        let linear = F::LINEAR || self.source.is_some();
        if self.domain.is_hdr() {
            if !linear {
                return Err(MediaError::ColorContextInvalid {
                    field: "compositor_input",
                    observed: "display-coded source".to_owned(),
                    allowed: "linear Rec.2020 working pixels",
                    reason: ColorFailureKind::Unavailable,
                    location: None,
                });
            }
            crate::color_pipeline::validate_hdr_effects(effects)?;
        }
        Ok(if self.premultiplied {
            PREMULTIPLIED_INPUT
        } else {
            f32::from(linear)
        })
    }
}

struct CachedCubeLut {
    modified: Option<SystemTime>,
    len: u64,
    lut: Arc<CubeLut>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerParams {
    brightness: f32,
    contrast: f32,
    saturation: f32,
    pub(crate) opacity: f32,
    scale: f32,
    pub(crate) offset_x: f32,
    pub(crate) offset_y: f32,
    pub(crate) fade_mix: f32,
    fade_white: f32,
    crop_left: f32,
    crop_right: f32,
    crop_top: f32,
    crop_bottom: f32,
    pub(crate) reframe_aspect: f32,
    reframe_focus_x: f32,
    reframe_focus_y: f32,
    exposure: f32,
    temperature: f32,
    tint: f32,
    lut_preset: f32,
    lut_intensity: f32,
    mask_shape: f32,
    mask_center_x: f32,
    mask_center_y: f32,
    mask_width: f32,
    mask_height: f32,
    mask_feather: f32,
    mask_invert: f32,
    key_red: f32,
    key_green: f32,
    key_blue: f32,
    key_threshold: f32,
    key_softness: f32,
    key_spill: f32,
    external_lut_enabled: f32,
    external_lut_intensity: f32,
    external_domain_min_r: f32,
    external_domain_min_g: f32,
    external_domain_min_b: f32,
    external_domain_max_r: f32,
    external_domain_max_g: f32,
    external_domain_max_b: f32,
    input_linear: f32,
    legacy_stage_active: f32,
    /// CC4 4.1: the two reclaimed `_uniform_padding` words. The legacy stage
    /// reads its slot's depth origin and edge length from here instead of
    /// calling `textureDimensions` on a texture it no longer owns alone.
    external_lut_z_origin: f32,
    external_lut_size: f32,
    /// MO1 R2: effective per-axis scale (master/100 × axis/100 × fine/10000),
    /// folded by `params_for`. The vertex stage scales by these; the legacy
    /// `scale` word above keeps folding the master for compat but the shader
    /// no longer reads it.
    pub(crate) scale_x: f32,
    pub(crate) scale_y: f32,
    /// MO1 R2: rotation in radians, clockwise positive (Premiere).
    pub(crate) rotation: f32,
    /// MO1 R2: output frame aspect (height ÷ width), set per render by
    /// `composite` — not folded from effects — for the R3 correction.
    pub(crate) frame_aspect: f32,
    /// MO1 R2: rotation/scale anchor as fractions, top-left origin
    /// (Premiere: `(0, 0)` is the layer's top-left, `(0.5, 0.5)` its centre).
    pub(crate) anchor_x: f32,
    pub(crate) anchor_y: f32,
    /// MO2 R14: blend selector, see [`blend_word`]; 7 draws a Push backdrop.
    pub(crate) blend_mode: f32,
    /// MO2 R14/R21: output-space coverage — the edge (a screen fraction
    /// from [`params_for`], pixels after [`pixel_coverage_edge`]), the axis
    /// (0 = x, 1 = y), and on (0 = off, 1 = keep `< edge`, 2 = keep
    /// `>= edge`). The backdrop draw carries its displacement (a screen
    /// fraction) in `coverage_edge` along `coverage_axis`.
    pub(crate) coverage_edge: f32,
    pub(crate) coverage_axis: f32,
    pub(crate) coverage_on: f32,
    /// Where the windows of a mask start in the grade buffer, 0 for none.
    mask_block: f32,
    /// 0 keys by distance from a colour, 1 takes a lit screen out.
    key_method: f32,
    key_screen_removal: f32,
    key_screen_softness: f32,
    key_screen_spill: f32,
    key_screen_balance: f32,
    /// [`Carrier::rows`](crate::carrier::Carrier), applied to the placed quad
    /// when `carrier_on` is not 0.
    pub(crate) carrier: [f32; 6],
    pub(crate) carrier_on: f32,
    grade_max: f32,
    pub(crate) pin: [[f32; 3]; 3],
    pin_frame: [f32; 2],
}

impl Default for LayerParams {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            opacity: 1.0,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            fade_mix: 0.0,
            fade_white: 0.0,
            crop_left: 0.0,
            crop_right: 0.0,
            crop_top: 0.0,
            crop_bottom: 0.0,
            reframe_aspect: 0.0,
            reframe_focus_x: 0.5,
            reframe_focus_y: 0.5,
            exposure: 0.0,
            temperature: 0.0,
            tint: 0.0,
            lut_preset: 0.0,
            lut_intensity: 1.0,
            mask_shape: 0.0,
            mask_center_x: 0.5,
            mask_center_y: 0.5,
            mask_width: 1.0,
            mask_height: 1.0,
            mask_feather: 0.0,
            mask_invert: 0.0,
            key_red: 0.0,
            key_green: 1.0,
            key_blue: 0.0,
            key_threshold: -1.0,
            key_softness: 0.0,
            key_spill: 0.0,
            external_lut_enabled: 0.0,
            external_lut_intensity: 1.0,
            external_domain_min_r: 0.0,
            external_domain_min_g: 0.0,
            external_domain_min_b: 0.0,
            external_domain_max_r: 1.0,
            external_domain_max_g: 1.0,
            external_domain_max_b: 1.0,
            input_linear: 0.0,
            legacy_stage_active: 0.0,
            external_lut_z_origin: 0.0,
            external_lut_size: 2.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            // Square until `composite` stamps the render aspect; at 1.0 the
            // R3 correction cancels exactly.
            frame_aspect: 1.0,
            anchor_x: 0.5,
            anchor_y: 0.5,
            blend_mode: 0.0,
            coverage_edge: 0.0,
            coverage_axis: 0.0,
            coverage_on: 0.0,
            mask_block: 0.0,
            key_method: 0.0,
            key_screen_removal: 0.0,
            key_screen_softness: 0.0,
            key_screen_spill: 0.0,
            key_screen_balance: 0.0,
            carrier: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            carrier_on: 0.0,
            grade_max: 0.0,
            pin: [[0.; 3]; 3],
            pin_frame: [0.; 2],
        }
    }
}

fn layer_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    label: &str,
    fragment: &str,
    blend: Option<wgpu::BlendState>,
    measure_domains: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vertex_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format: OUTPUT_FORMAT,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &[("MEASURE_DOMAINS", f64::from(measure_domains))],
                ..Default::default()
            },
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl Compositor {
    #[must_use]
    pub fn new(gpu: GpuContext) -> Self {
        Self::for_proof(gpu, None)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn for_proof(gpu: GpuContext, domain_frame: Option<i64>) -> Self {
        let device = &gpu.device;
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Kinewright compositor layer layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // MO2 R14: the accumulator snapshot, its sampler, and the
                // sticky validity flag.
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(4),
                    },
                    count: None,
                },
                // MO5: the track matte's picture.
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                // The shape this layer is, or zeroes.
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(ShapeParams::BYTES as u64),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Kinewright compositor pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Kinewright compositor shader"),
            source: wgpu::ShaderSource::Wgsl(COMPOSITOR_SHADER_SOURCE.into()),
        });
        let build_pipeline = |label, fragment, blend| {
            layer_pipeline(
                device,
                &pipeline_layout,
                &shader,
                label,
                fragment,
                blend,
                domain_frame.is_some(),
            )
        };
        let over = Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        });
        let pipeline = build_pipeline("Kinewright compositor pipeline", "fragment_main", over);
        let linear_pipeline = build_pipeline("Kinewright linear SDR over", "linear_over", over);
        // MO3: inside a shot the shader blends against a backdrop that may be
        // transparent, and its result is stored as it is.
        let replace_pipeline = build_pipeline(
            "Kinewright compositor replace pipeline",
            "fragment_main",
            None,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Kinewright compositor sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let point_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Kinewright compositor 1:1 point sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let dummy_accumulator = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Kinewright compositor 1x1 accumulator placeholder"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_accumulator = (dummy_accumulator, gpu.ledger.charge((), 8));
        let dummy_validity = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright compositor unchecked validity slot"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let dummy_validity = gpu.charge_buffer(dummy_validity);
        // Never written, so it stays the zeroes it is made with.
        let no_shape = gpu.charge_buffer(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright compositor empty shape"),
            size: ShapeParams::BYTES as u64,
            usage: wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: false,
        }));
        let validity_stride = u64::from(device.limits().min_storage_buffer_offset_alignment).max(4);
        Self {
            gpu,
            bind_group_layout,
            sampler,
            point_sampler,
            domain_frame,
            pipeline,
            linear_pipeline,
            replace_pipeline,
            picture_pipelines: picture_passes::PicturePipelines::default(),
            model_pipelines: model::Pipelines::default(),
            particle_pipeline: OnceLock::new(),
            particle_tile_pipeline: OnceLock::new(),
            lut_cache: Mutex::new(HashMap::new()),
            identity_lut: Arc::new(CubeLut::identity()),
            lut_atlas_cache: Mutex::new(Vec::new()),
            texture_pool: Mutex::new(TexturePool::default()),
            upload_ring: Mutex::default(),
            dummy_accumulator,
            dummy_validity,
            no_shape,
            validity_stride,
            flag_pool: Mutex::new(None),
            accumulator_copies: AtomicU64::new(0),
            retired: Mutex::default(),
        }
    }

    /// Composite the supplied bottom-to-top layers into one monitor RGBA8
    /// frame using the CC1 default monitoring description.
    ///
    /// This is a thin wrapper over [`Self::render_monitor`]; callers that own
    /// project state should pass their document's monitoring description so
    /// CC1 2.2.6 target selection is never a compositor default.
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions or a GPU mapping failure.
    pub fn render<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
    ) -> Result<FrameTexture, MediaError> {
        self.render_monitor(resolution, layers, &ColorContext::sdr_rec709().monitoring)
    }

    /// Composite the supplied bottom-to-top layers and encode the result with
    /// the supplied monitoring description (CC1 3, monitoring branch).
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions, an unsupported
    /// monitoring transfer, or a GPU mapping failure.
    pub fn render_monitor<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        monitoring: &ColorDescription,
    ) -> Result<FrameTexture, MediaError> {
        self.render_monitor_with_luts(resolution, layers, monitoring, None)
    }

    /// [`Self::render_monitor`] with the verified CC4 LUT library the layers'
    /// `technical_lut` / `creative_look` nodes resolve against.
    ///
    /// `None` is the look-free path: a layer carrying an *active* LUT node
    /// then fails with `missing_lut_asset` rather than silently rendering the
    /// frame without the look (CC4 2.3).
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions, an unsupported
    /// monitoring transfer, an unresolvable LUT node, or a GPU mapping
    /// failure.
    pub fn render_monitor_with_luts<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        monitoring: &ColorDescription,
        library: Option<&LutLibrary>,
    ) -> Result<FrameTexture, MediaError> {
        let purpose = MonitorPurpose::Proof;
        self.render_monitor_for(resolution, layers, monitoring, library, purpose)
    }

    /// [`Self::render_monitor_with_luts`] for a stated [`MonitorPurpose`].
    pub(crate) fn render_monitor_for<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        monitoring: &ColorDescription,
        library: Option<&LutLibrary>,
        purpose: MonitorPurpose,
    ) -> Result<FrameTexture, MediaError> {
        let (width, height) = resolution;
        let (output, mut frame, encoder) = self.composite(width, height, layers, library, None)?;
        let readback = self.readback_for(
            width, height, &output, encoder, &mut frame, monitoring, purpose,
        );
        self.finish_frame(output, frame);
        readback
    }

    pub(crate) fn display_gpu(&self) -> GpuContext {
        self.gpu.clone()
    }
    #[cfg(test)]
    pub(crate) fn full_frame_readbacks(&self) -> u64 {
        self.gpu.full_frame_readbacks()
    }

    pub(crate) fn render_display<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        display: &crate::display::DisplayEncoder,
        slot: &mut crate::display::DisplaySlot,
    ) -> Result<(), MediaError> {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.render_display_inner(resolution, layers, library, display, slot)
        }));
        match result {
            Ok(result) => result,
            Err(_) if self.gpu.poll_device_loss() => {
                crate::display::complete(&self.gpu, self.gpu.queue.submit([]));
                Err(MediaError::Backend(
                    "display: device lost during encode".to_owned(),
                ))
            }
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
    fn render_display_inner<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        display: &crate::display::DisplayEncoder,
        slot: &mut crate::display::DisplaySlot,
    ) -> Result<(), MediaError> {
        if self.gpu.device_lost() {
            return Err(MediaError::Backend(
                "display: device lost before encode".to_owned(),
            ));
        }
        let (w, h) = resolution;
        let (output, mut frame, mut encoder) = self.composite(w, h, layers, library, None)?;
        display.encode(&mut encoder, &output, &slot.texture);
        let flags = frame.validity.as_ref().or(frame.pooled_flags.as_ref());
        let bytes = flags.map_or(4, |b| b.size());
        slot.flags(&self.gpu, bytes);
        if let Some(flags) = flags {
            encoder.copy_buffer_to_buffer(flags, 0, &slot.flags, 0, bytes);
        } else {
            encoder.clear_buffer(&slot.flags, 0, None);
        }
        let submitted = std::time::Instant::now();
        let (index, done) = self.submit_frame(encoder.finish(), &frame);
        let result = crate::display::mapped_bytes(&self.gpu, &slot.flags, index.clone());
        display.record_timing(index, submitted.elapsed());
        let result = result.and_then(|bytes| {
            let stride = usize::try_from(self.validity_stride).expect("validity stride fits usize");
            match bytes.chunks(stride).position(|b| b[..4] != [0; 4]) {
                Some(layer) => Err(MediaError::NonFiniteRender {
                    layer,
                    clip: None,
                    at: None,
                }),
                None => Ok(()),
            }
        });
        if !done.load(Ordering::Acquire) {
            frame.pending = Some(done);
        }
        self.finish_frame(output, frame);
        result
    }

    /// Composite the supplied bottom-to-top layers and encode the result with
    /// the supplied delivery description (CC1 3, delivery branch).
    ///
    /// The result is RGBA64LE: the BT.709 OETF is applied in f32 and the
    /// value is quantized exactly once, at 16 bits, so the only 8-bit
    /// quantization left in the export path is the YUV420P conversion.
    /// Nominal white is
    /// [`DELIVERY_INTERMEDIATE_WHITE`](crate::color_pipeline::DELIVERY_INTERMEDIATE_WHITE).
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions, an unsupported delivery
    /// transfer, or a GPU mapping failure.
    pub fn render_delivery<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        delivery: &ColorDescription,
    ) -> Result<DeliveryFrame, MediaError> {
        self.render_delivery_with_luts(resolution, layers, delivery, None)
    }

    /// [`Self::render_delivery`] with the verified CC4 LUT library. See
    /// [`Self::render_monitor_with_luts`] for the `None` contract.
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions, an unsupported delivery
    /// transfer, an unresolvable LUT node, or a GPU mapping failure.
    pub fn render_delivery_with_luts<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        delivery: &ColorDescription,
        library: Option<&LutLibrary>,
    ) -> Result<DeliveryFrame, MediaError> {
        let (width, height) = resolution;
        let (output, mut frame, encoder) = self.composite(width, height, layers, library, None)?;
        let readback = self.readback_rgba16(width, height, &output, encoder, &mut frame, delivery);
        self.finish_frame(output, frame);
        readback
    }

    /// [`Self::render_delivery_with_luts`] writing RGBA64LE rows directly into a
    /// pre-allocated destination plane (such as a reused `FFmpeg` frame) with no
    /// intermediate `Vec<u8>` allocation or second full-frame copy.
    ///
    /// # Errors
    ///
    /// Returns a media error for invalid dimensions, an unsupported delivery
    /// transfer, an unresolvable LUT node, or a GPU mapping failure.
    pub fn render_delivery_into_with_luts<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        delivery: &ColorDescription,
        library: Option<&LutLibrary>,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> Result<(), MediaError> {
        let (width, height) = resolution;
        let (output, mut frame, encoder) = self.composite(width, height, layers, library, None)?;
        let readback = self.readback_rgba16_into(
            width, height, &output, encoder, &mut frame, delivery, dst, dst_stride,
        );
        self.finish_frame(output, frame);
        readback
    }

    /// Render one layer's CC5 matte coverage instead of its colour.
    ///
    /// The named layer is composited **alone** into a cleared target, so no
    /// other layer can paint over the coverage, and its grade buffer carries
    /// the CC5 3.2 matte-debug selector: the shader returns
    /// `vec4(m, m, m, 1)` immediately after the node stack, before the legacy
    /// stage, the key, the fade, the crop, and the mask, so nothing downstream
    /// perturbs `m` and no alpha byte is consulted.
    ///
    /// The result is one coverage byte per pixel, `round(255 * clamp(m, 0, 1))`
    /// with **no transfer function at all** — an integer quantization of a
    /// coverage scalar, which is why it does not share the monitor readback.
    ///
    /// # Errors
    ///
    /// Returns the typed [`MatteProofError`] failures when the target effect
    /// is missing, is not a colour node, is inactive at this frame, or carries
    /// no matte, plus the ordinary composite and GPU mapping failures.
    pub fn render_matte<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        target: MatteRenderTarget,
    ) -> Result<Vec<u8>, MediaError> {
        self.render_matte_with_reference(
            resolution,
            layers,
            library,
            target,
            WorkingReference::default(),
        )
    }

    /// Raw coverage under the same working reference as the colour render.
    pub(crate) fn render_matte_with_reference<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        target: MatteRenderTarget,
        reference: WorkingReference,
    ) -> Result<Vec<u8>, MediaError> {
        let layer = layers.get(target.layer_index).ok_or_else(|| {
            MediaError::Backend(format!(
                "matte_proof_layer_not_found: layer {} was requested, {} were composited",
                target.layer_index,
                layers.len()
            ))
        })?;
        let view = clip_matte::coverage_view(layer.effects, target.clip, target.effect)?;
        let (width, height) = resolution;
        // The coverage replaces the colour, so the target draws `Normal`. A
        // pixel layer is isolated; an adjustment's qualifier reads the
        // composite below it (MO2 R18), so that composite stays.
        let below = match layer.mode.role {
            LayerRole::Pixels => &[][..],
            LayerRole::Adjustment => &layers[..target.layer_index],
        };
        let isolated = below
            .iter()
            .map(|below| CompositorLayer { ..*below })
            .chain([CompositorLayer {
                mode: LayerMode {
                    blend: BlendMode::Normal,
                    ..layer.mode
                },
                ..*layer
            }])
            .collect::<Vec<_>>();
        let (output, mut frame, encoder) = self.composite_on(
            Ground::Black,
            resolution,
            &isolated,
            library,
            Some(MatteDebugSelection {
                layer_index: below.len(),
                view,
            }),
            reference,
        )?;
        let readback = self.readback_matte(width, height, &output, encoder, &mut frame);
        self.finish_frame(output, frame);
        readback
    }

    /// Read one coverage byte per pixel off the `Rgba16Float` target.
    ///
    /// Deliberately not routed through the monitor or delivery readbacks: the
    /// coverage carries no transfer function, so applying one would report a
    /// display code where the contract requires `round(255 * m)`.
    fn readback_matte(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
    ) -> Result<Vec<u8>, MediaError> {
        let mut coverage = Vec::with_capacity(
            usize::try_from(width)
                .unwrap_or_default()
                .saturating_mul(usize::try_from(height).unwrap_or_default()),
        );
        self.for_each_linear_pixel(width, height, output, encoder, frame, |linear| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            coverage.push((linear[0].clamp(0.0, 1.0) * 255.0).round() as u8);
            Ok(())
        })?;
        Ok(coverage)
    }

    /// Record one composite into an `Rgba16Float` render target.
    ///
    /// MO2 R12: a frame of `Normal` pixel layers without an active Push is
    /// one pass, exactly today's draw sequence. Otherwise the pass splits at
    /// each accumulator snapshot (R13).
    ///
    /// The frame resources are returned alongside the encoder because the
    /// bind groups they own must outlive the queue submission performed by
    /// the readback, and their pooled textures are recycled afterwards.
    fn composite<F: CompositorInput>(
        &self,
        width: u32,
        height: u32,
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        matte_debug: Option<MatteDebugSelection>,
    ) -> Result<(HeldTexture, FrameResources, wgpu::CommandEncoder), MediaError> {
        self.composite_on(
            Ground::Black,
            (width, height),
            layers,
            library,
            matte_debug,
            WorkingReference::default(),
        )
    }

    /// [`Self::composite`] on a stated [`Ground`].
    fn composite_on<F: CompositorInput>(
        &self,
        ground: Ground,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        matte_debug: Option<MatteDebugSelection>,
        reference: WorkingReference,
    ) -> Result<(HeldTexture, FrameResources, wgpu::CommandEncoder), MediaError> {
        let (width, height) = resolution;
        let domain = GradeDomain::new(reference)?;
        if width == 0 || height == 0 {
            return Err(MediaError::Backend(
                "compositor output resolution must be non-zero".to_owned(),
            ));
        }
        let output = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kinewright compositor output"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let output = self.gpu.charge_texture(output);
        self.sweep_retired();
        let mut frame = FrameResources::default();
        // A transparent frame is drawn as a composite shot is.
        let raster = Raster {
            domain,
            shot_slot: (ground == Ground::Transparent).then_some(0),
            ..Raster::frame(width, height)
        };
        let staged = self.stage_frame(raster, layers, library, matte_debug, &mut frame);
        let (steps, sources) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                self.retire_failed(frame, frame_poll);
                return Err(error);
            }
        };
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Kinewright compositor commands"),
            });
        if let Some(flags) = &frame.pooled_flags {
            encoder.clear_buffer(flags, 0, None);
        }
        copy_uploads(&mut encoder, &frame);
        self.encode_particles(&mut encoder, &frame);
        for source in sources {
            match source {
                SourcePass::Shot { raster, steps } => self.encode_raster(
                    &mut encoder,
                    &frame,
                    &frame.snapshots[raster].1,
                    wgpu::Color::TRANSPARENT,
                    steps,
                    false,
                ),
                SourcePass::Model(index) => self.encode_model(&mut encoder, &frame.models[index]),
            }
        }
        // MO2 R12: no schedule is an all-Normal frame, drawn in order.
        let steps = if steps.is_empty() {
            (0..frame.layers.len()).map(Step::Draw).collect()
        } else {
            steps
        };
        let clear = match ground {
            Ground::Black => wgpu::Color::BLACK,
            Ground::Transparent => wgpu::Color::TRANSPARENT,
        };
        // A coverage render draws the layer it shows last.
        let alone = matte_debug.is_some();
        self.encode_raster(&mut encoder, &frame, &output, clear, steps, alone);
        Ok((output, frame, encoder))
    }

    /// Clear `target` to `clear` and play `steps` into it, splitting the pass
    /// at every snapshot. With `last_alone`, what the last snapshot holds is
    /// only there to be read: the target is cleared again, so where the last
    /// layer does not reach, nothing of the layers below it is left.
    fn encode_raster(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameResources,
        target: &wgpu::Texture,
        clear: wgpu::Color,
        steps: Vec<Step>,
        last_alone: bool,
    ) {
        let is_snapshot = |step: &Step| matches!(step, Step::Snapshot(_));
        let mut snapshots = steps.iter().filter(|step| is_snapshot(step)).count();
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut load = wgpu::LoadOp::Clear(clear);
        let mut steps = steps.into_iter().peekable();
        loop {
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Kinewright composite pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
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
                while let Some(step) =
                    steps.next_if(|step| !matches!(step, Step::Snapshot(_) | Step::Picture(_)))
                {
                    let (index, pipeline) = match step {
                        Step::Replace(index) => (index, &self.replace_pipeline),
                        Step::Draw(index) if frame.layers[index].plain_linear => {
                            (index, &self.linear_pipeline)
                        }
                        Step::Draw(index) => (index, &self.pipeline),
                        Step::Snapshot(_) | Step::Picture(_) => unreachable!(),
                    };
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &frame.layers[index].bind_group, &[]);
                    pass.draw(0..4, 0..1);
                }
            }
            load = wgpu::LoadOp::Load;
            if steps.peek().is_none() {
                break;
            }
            while let Some(step) =
                steps.next_if(|step| matches!(step, Step::Snapshot(_) | Step::Picture(_)))
            {
                if let Step::Picture(job) = step {
                    self.encode_picture(encoder, frame, job);
                } else if let Step::Snapshot(snapshot) = step {
                    encoder.copy_texture_to_texture(
                        target.as_image_copy(),
                        frame.snapshots[snapshot].1.as_image_copy(),
                        target.size(),
                    );
                    self.accumulator_copies.fetch_add(1, Ordering::Relaxed);
                    snapshots -= 1;
                    if last_alone && snapshots == 0 {
                        load = wgpu::LoadOp::Clear(clear);
                    }
                }
            }
        }
    }

    /// Accumulator snapshots taken so far (MO2 R12/R13 copy-count probes).
    #[cfg(test)]
    pub(crate) fn accumulator_copies(&self) -> u64 {
        self.accumulator_copies.load(Ordering::Relaxed)
    }

    /// Upload and bind every layer of a frame, returning its draw/snapshot
    /// schedule and the composite shots it draws first. An empty schedule is
    /// an all-`Normal` frame, drawn in order.
    fn stage_frame<F: CompositorInput>(
        &self,
        raster: Raster,
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        matte_debug: Option<MatteDebugSelection>,
        frame: &mut FrameResources,
    ) -> Result<(Vec<Step>, Vec<SourcePass>), MediaError> {
        self.maintain();
        // MO2 R10 (ME11): one sticky flag slot per layer, every layer. An
        // all-`Normal` frame recycles its slots instead of allocating them.
        let size = self.validity_stride * layers.len() as u64;
        let validity = layers
            .iter()
            .any(reads_below)
            .then(|| self.flags_buffer(size));
        frame.pooled_flags = validity.is_none().then(|| {
            let mut pool = self.flag_pool.lock().ok();
            let pooled = pool
                .as_mut()
                .and_then(|pool| pool.take_if(|b| b.size() >= size));
            pooled.unwrap_or_else(|| self.flags_buffer(size))
        });
        if self.domain_frame.is_some() && raster.domain.is_hdr() {
            frame.domains = Some(Box::default());
        }
        let mut staging = Staging {
            domains: frame.domains.as_deref_mut(),
            layers: &mut frame.layers,
            snapshots: &mut frame.snapshots,
            upload_batch: &mut frame.upload_batch,
            flags: validity
                .as_ref()
                .or(frame.pooled_flags.as_ref())
                .unwrap_or(&self.dummy_validity),
            sources: Vec::new(),
            pictures: &mut frame.pictures,
            particles: &mut frame.particles,
            models: &mut frame.models,
            buffers: &mut frame.buffers,
            scratch: Vec::new(),
        };
        let (steps, has_glow) =
            self.stage_layers(raster, layers, library, matte_debug, &mut staging)?;
        frame.has_glow = has_glow;
        let sources = staging.sources;
        frame.validity = validity;
        Ok((steps, sources))
    }

    /// Stage one raster's layers, returning its draw/snapshot schedule and
    /// whether the raster ends up with light that covers nothing.
    ///
    /// MO2 R13: snapshot A holds `D0` before each special layer; a Push draws
    /// the full-raster backdrop from it; a special entering layer then
    /// re-snapshots the shifted backdrop (into B for an adjustment, whose
    /// source stays `D0` in A).
    #[allow(
        clippy::too_many_lines,
        reason = "one pass over the layers stages each and schedules its draw"
    )]
    fn stage_layers<F: CompositorInput>(
        &self,
        raster: Raster,
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        matte_debug: Option<MatteDebugSelection>,
        staging: &mut Staging<'_>,
    ) -> Result<(Vec<Step>, bool), MediaError> {
        let Raster { width, height, .. } = raster;
        let inside_shot = raster.shot_slot.is_some();
        let hdr = raster.domain.is_hdr();
        let adjustment =
            |layer: &CompositorLayer<'_, F>| matches!(layer.mode.role, LayerRole::Adjustment);
        let snapshots = if layers
            .iter()
            .any(|layer| layer.transition.backdrop.is_some() && adjustment(layer))
        {
            2
        } else {
            usize::from((hdr && layers.len() > 1) || layers.iter().any(reads_below))
        };
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: false,
        };
        let mut views = Vec::with_capacity(snapshots);
        for slot in 0..snapshots {
            views.push(self.snapshot(key, staging, hdr.then_some(slot)));
        }
        // MO2 R12: an all-Normal SDR frame needs no schedule or snapshots.
        let backdrops = layers
            .iter()
            .filter(|layer| layer.transition.backdrop.is_some());
        let resources = layers.len() + backdrops.count();
        if inside_shot {
            staging.layers.reserve(resources);
        } else {
            staging.layers.reserve_exact(resources);
        }
        let scheduled = snapshots > 0
            || inside_shot
            || (layers.iter()).any(|layer| {
                shot_of(layer).is_some()
                    || layer.frame.matte().is_some()
                    || layer.frame.model_screen().is_some()
            })
            || (layers.iter()).any(|layer| picture_passes::has_picture_effects(layer.effects));
        let mut mattes = BTreeMap::new();
        let mut steps = Vec::new();
        let mut schedule = |step| {
            if scheduled {
                steps.push(step);
            }
        };
        let mut lit_below = false;
        for (index, layer) in layers.iter().enumerate() {
            let validity = raster
                .shot_slot
                .unwrap_or(self.validity_stride * index as u64);
            let source = if let Some(shot) = shot_of(layer) {
                Some(self.stage_shot(&shot, library, validity, raster.domain, staging)?)
            } else if !adjustment(layer)
                && let Some(model) = layer.frame.model()
            {
                let size = (layer.frame.width(), layer.frame.height());
                let screen = layer.frame.model_screen().map(|(key, shot)| {
                    let draw = move |staging: &mut Staging<'_>| {
                        self.stage_shot(&shot, library, validity, raster.domain, staging)
                            .map(|(view, _)| view)
                    };
                    (key, draw)
                });
                // The screen keeps the shot's light, including glow outside
                // alpha. Its black backing gives that light opaque coverage.
                Some((
                    self.stage_model(model, size, raster.domain, screen, staging)?,
                    false,
                ))
            } else if !adjustment(layer)
                && let Some(field) = layer.frame.particles()
            {
                Some((
                    self.stage_particles(layer, field, raster.domain, staging)?,
                    false,
                ))
            } else {
                None
            };
            let matte = (layer.frame.matte())
                .map(|matte| {
                    self.stage_matte(matte, raster, library, validity, &mut mattes, staging)
                })
                .transpose()?;
            // Light adds to what is below, and the sum has to be checked.
            let lit = !adjustment(layer)
                && (source.as_ref().is_some_and(|(_, lit)| *lit)
                    || picture_passes::has_glow(layer.effects));
            // A graded HDR source can exceed f16 even when its contribution
            // fits. Only the first draw knows the backdrop without reading it.
            let special = layer.mode.is_special() || lit || (hdr && index != 0);
            if special && views.is_empty() {
                views.push(self.snapshot(key, staging, hdr.then_some(0)));
            }
            if special || layer.transition.backdrop.is_some() {
                schedule(Step::Snapshot(views[0].0));
            }
            let mut accumulator = special.then(|| &views[0].1);
            if let Some(shift) = layer.transition.backdrop {
                staging
                    .layers
                    .push(self.backdrop_resources(&views[0].1, shift, raster)?);
                schedule(draw_step(staging.layers.len() - 1, true, inside_shot));
                // ME10: the opaque emission needs the true target below.
                if special {
                    let target = &views[usize::from(adjustment(layer))];
                    schedule(Step::Snapshot(target.0));
                    accumulator = Some(&target.1);
                }
            }
            let counters = if let Some(domains) = &mut staging.domains {
                let owner = usize::try_from(validity / self.validity_stride)
                    .map_err(|_| domains::overflow())?;
                domains.stage(&self.gpu, owner, layer)?
            } else {
                None
            };
            let bindings = LayerBindings {
                counters: counters.as_ref(),
                domain: raster.domain,
                mask: clip_matte::last(layer.effects, "mask").map(|mask| (mask, (width, height))),
                source: if adjustment(layer) {
                    Some(&views[0].1)
                } else if layer.frame.shape().is_some() {
                    Some(&self.dummy_accumulator.0)
                } else {
                    source.as_ref().map(|(view, _)| view)
                },
                lit: if adjustment(layer) {
                    lit_below && inside_shot
                } else {
                    source.as_ref().is_some_and(|(_, lit)| *lit)
                },
                part: None,
                premultiplied: source.is_some() || (inside_shot && adjustment(layer)),
                below: match (inside_shot, lit_below) {
                    (false, _) => Below::Opaque,
                    (true, false) => Below::Transparent,
                    (true, true) => Below::Lit,
                },
                accumulator,
                validity: (staging.flags, validity),
                matte: matte.as_ref().map(|(view, word)| (view, *word)),
            };
            let coverage_view = matte_debug
                .filter(|selection| selection.layer_index == index)
                .map(|selection| selection.view);
            let staged = if coverage_view.is_none() {
                self.stage_picture(layer, (width, height), library, &bindings, staging)?
            } else {
                None
            };
            if let Some(staged) = staged {
                lit_below |= staged.lit;
                schedule(staged.job);
                schedule(staged.draw);
                continue;
            }
            lit_below |= bindings.lit;
            staging.layers.push(self.layer_resources(
                layer,
                width,
                height,
                library,
                coverage_view,
                &bindings,
                staging.upload_batch,
            )?);
            schedule(bindings.step(staging.layers.len() - 1));
        }
        Ok((steps, lit_below))
    }

    /// A place for a copy of the raster, and its index among the frame's.
    fn snapshot(
        &self,
        key: TexturePoolKey,
        staging: &mut Staging<'_>,
        reuse: Option<usize>,
    ) -> (usize, wgpu::TextureView) {
        // Shots finish before their parent starts. Their copy targets can
        // serve the same slot again, unlike their drawn pictures.
        if let Some(slot) = reuse
            && let Some((index, (_, texture))) = staging
                .snapshots
                .iter()
                .enumerate()
                .filter(|(_, (shape, _))| *shape == key)
                .nth(slot)
        {
            return (
                index,
                texture.create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
        let texture = self.acquire_layer_texture(key);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        staging.snapshots.push((key, texture));
        (staging.snapshots.len() - 1, view)
    }

    /// MO3: stage a composite shot's layers into a transparent raster of their
    /// own, drawn before the layer that shows it. `validity` is that layer's
    /// validity slot. Returned with whether it has light that covers nothing.
    fn stage_shot<F: CompositorInput>(
        &self,
        shot: &CompositeSource<'_, F>,
        library: Option<&LutLibrary>,
        validity: u64,
        domain: GradeDomain,
        staging: &mut Staging<'_>,
    ) -> Result<(wgpu::TextureView, bool), MediaError> {
        let (width, height) = shot.resolution;
        if width == 0 || height == 0 {
            return Err(MediaError::Backend(
                "composite shot resolution must be non-zero".to_owned(),
            ));
        }
        if width.max(height) > self.gpu.device.limits().max_texture_dimension_2d {
            return Err(MediaError::Backend(format!(
                "Shot size {width}×{height} exceeds the GPU texture limit"
            )));
        }
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let texture = self.acquire_layer_texture(key);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let raster = staging.snapshots.len();
        staging.snapshots.push((key, texture));
        let (steps, lit) = self.stage_layers(
            Raster {
                width,
                height,
                domain,
                shot_slot: Some(validity),
            },
            &shot.layers,
            library,
            None,
            staging,
        )?;
        staging.sources.push(SourcePass::Shot { raster, steps });
        Ok((view, lit))
    }

    /// MO5: the picture that shapes a layer, drawn like a shot of one layer at
    /// the raster's own size, and the word telling the shader how to read it.
    /// `staged` holds the ones this raster already has.
    fn stage_matte<F: CompositorInput>(
        &self,
        matte: MatteSource<'_, F>,
        raster: Raster,
        library: Option<&LutLibrary>,
        validity: u64,
        staged: &mut BTreeMap<TrackId, (wgpu::TextureView, bool)>,
        staging: &mut Staging<'_>,
    ) -> Result<(wgpu::TextureView, f32), MediaError> {
        let mut word = TRACK_MATTE;
        if matte.channel == MatteChannel::Luma {
            word += TRACK_MATTE_LUMA;
        }
        if matte.invert {
            word += TRACK_MATTE_INVERT;
        }
        let read = |lit: bool| word + if lit { picture_passes::LIT_MATTE } else { 0.0 };
        if let Some((view, lit)) = staged.get(&matte.track) {
            return Ok((view.clone(), read(*lit)));
        }
        let Some(layer) = matte.layer else {
            // One transparent texel: reading past it gives nothing either.
            return Ok((self.dummy_accumulator.0.clone(), word));
        };
        let picture = CompositeSource {
            resolution: (raster.width, raster.height),
            layers: vec![layer],
        };
        let (view, lit) = self.stage_shot(&picture, library, validity, raster.domain, staging)?;
        staged.insert(matte.track, (view.clone(), lit));
        Ok((view, read(lit)))
    }

    fn flags_buffer(&self, size: u64) -> Ledgered<wgpu::Buffer> {
        let flags = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright compositor validity flags"),
            size: size.max(self.validity_stride),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.charge_buffer(flags)
    }

    /// MO2 R13: the full-raster opaque Push backdrop, sampling snapshot `D0`
    /// displaced by `shift` where that lands inside the raster and unshifted
    /// `D0` elsewhere. Never a translated quad, never a clamped edge sample.
    #[allow(clippy::cast_precision_loss)]
    fn backdrop_resources(
        &self,
        snapshot: &wgpu::TextureView,
        shift: [f32; 2],
        raster: Raster,
    ) -> Result<LayerResources, MediaError> {
        let Raster { width, height, .. } = raster;
        let transparent_below = raster.shot_slot.is_some();
        let vertical = shift[0] == 0.0 && shift[1] != 0.0;
        let params = LayerParams {
            input_linear: 1.0,
            frame_aspect: height as f32 / width as f32,
            blend_mode: PUSH_BACKDROP_WORD
                + if transparent_below {
                    TRANSPARENT_BELOW
                } else {
                    0.0
                },
            coverage_edge: if vertical { shift[1] } else { shift[0] },
            coverage_axis: f32::from(u8::from(vertical)),
            ..LayerParams::default()
        };
        let atlas = self.lut_binding(&[], None)?.atlas;
        let grade = grade_buffer_bytes_for(&[], None, (width, height), None)?;
        let bindings = LayerBindings {
            domain: raster.domain,
            mask: None,
            source: Some(snapshot),
            premultiplied: transparent_below,
            below: if transparent_below {
                Below::Transparent
            } else {
                Below::Opaque
            },
            accumulator: Some(snapshot),
            validity: (&*self.dummy_validity, 0),
            counters: None,
            matte: None,
            lit: false,
            part: None,
        };
        Ok(self.bind_layer(
            None,
            snapshot,
            &self.sampler,
            &params,
            None,
            atlas,
            &grade,
            &bindings,
        ))
    }

    /// Take a source texture of the requested shape from the recycling pool,
    /// creating one when the pool has none.
    fn acquire_layer_texture(&self, key: TexturePoolKey) -> HeldTexture {
        if let Ok(mut pool) = self.texture_pool.lock()
            && let Some(texture) = pool.take(key)
        {
            return texture;
        }
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kinewright compositor source"),
            size: wgpu::Extent3d {
                width: key.width,
                height: key.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: key.format,
            usage: if key.drawn {
                wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
            } else {
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
            },
            view_formats: &[],
        });
        self.gpu.charge_texture(texture)
    }

    /// Return this frame's source textures to the recycling pool.
    ///
    /// A poisoned lock or a full pool simply destroys the textures; recycling
    /// is an optimization and must never change rendered output.
    fn release_layer_textures(&self, frame: FrameResources) {
        if let (Some(flags), Ok(mut pool)) = (frame.pooled_flags, self.flag_pool.lock()) {
            *pool = Some(flags);
        }
        let Ok(mut pool) = self.texture_pool.lock() else {
            return;
        };
        let mut hot = Vec::new();
        let sources = frame
            .layers
            .into_iter()
            .filter_map(|layer| layer.source)
            .filter_map(|(key, texture)| {
                Arc::try_unwrap(texture).ok().map(|texture| (key, texture))
            });
        for (key, texture) in sources.chain(frame.snapshots) {
            if !hot.contains(&key) {
                hot.push(key);
            }
            pool.store(key, texture);
        }
        pool.evict(&hot);
    }

    /// Is this layer a pixel-exact 1:1 blit of its source raster?
    ///
    /// The full-screen quad maps output pixel centre `(x + 0.5, y + 0.5)` onto
    /// source texel centre `(x + 0.5, y + 0.5)` whenever the source raster has
    /// the output's shape and no geometric stage (`scale`, `offset`, or
    /// `reframe`) moves it, so in exact arithmetic bilinear filtering is the
    /// identity: every weight is 0 or 1.
    ///
    /// A sampler does not run in exact arithmetic. Vulkan only requires a few
    /// fractional bits of sub-texel precision, and a conformant
    /// implementation may reconstruct `uv * dimension - 0.5` in f32, so the
    /// weight that should be exactly zero can land one ULP of the *texel*
    /// coordinate away from it. Mesa lavapipe does exactly that: on the CC3
    /// parity raster it mixed `2^-15`--`2^-14` of the neighbouring block into
    /// 32 of 3072 pixels, while the NVIDIA adapter returned every texel
    /// exactly. That is a rounding difference no driver is obliged to avoid,
    /// and it is normally invisible -- but a managed colour node is allowed to
    /// be ill-conditioned (`color_wheels` with `power < 1` has an unbounded
    /// derivative at `y = 0`), so it can be amplified into a visible grade
    /// difference between two machines rendering the same project.
    ///
    /// Point sampling is the exact realization of the identity the bilinear
    /// path is only approximating here, so a 1:1 layer takes it and every
    /// resampling layer keeps the bilinear sampler.
    ///
    /// The float comparisons are exact on purpose: a scale of `1.0 + 1e-6` is
    /// a resample, and it must keep the bilinear sampler. An epsilon here
    /// would point-sample a layer that is genuinely being resized.
    #[allow(clippy::float_cmp)]
    /// Whether this layer takes the point sampler: exact only for a
    /// full-frame quad with the identity vertex map. `pub(crate)` so the
    /// push-in gate can pin which sampler path a ramp takes.
    pub(crate) fn is_pixel_exact_blit<F: CompositorInput>(
        layer: &CompositorLayer<'_, F>,
        params: &LayerParams,
        width: u32,
        height: u32,
    ) -> bool {
        // MO2 R18: an adjustment samples the output-sized snapshot.
        let source = match layer.mode.role {
            LayerRole::Pixels => (layer.frame.width(), layer.frame.height()),
            LayerRole::Adjustment => (width, height),
        };
        source == (width, height)
            // MO2 R14: coverage forces the filtering sampler (a transition
            // offset already fails the offset tests below).
            && params.coverage_on == 0.0
            && params.scale == 1.0
            && params.offset_x == 0.0
            && params.offset_y == 0.0
            && params.reframe_aspect <= 0.0
            // MO1 G1: the vertex map also scales by scale_x/scale_y and
            // rotates — a fine-only ramp or a squeeze is still a resample,
            // and the point sampler shimmers it. The folded scales cover
            // the fine lane (master/axis/fine multiply into them) and the
            // folded offsets cover basis points, so neutral folds stay
            // bit-exact on the fast path.
            && params.scale_x == 1.0
            && params.scale_y == 1.0
            && params.rotation == 0.0
            && params.carrier_on == 0.0
            && !params.pinned()
    }

    #[allow(clippy::too_many_arguments)]
    fn layer_resources<F: CompositorInput>(
        &self,
        layer: &CompositorLayer<'_, F>,
        width: u32,
        height: u32,
        library: Option<&LutLibrary>,
        coverage_view: Option<clip_matte::CoverageView>,
        bindings: &LayerBindings<'_>,
        batch: &mut Option<upload_ring::UploadLease>,
    ) -> Result<LayerResources, MediaError> {
        let input_linear = bindings.input_mode::<F>(layer.effects)?;
        let binding = self.lut_binding_in(layer.effects, library, bindings.domain)?;
        let mut params = params_for(layer.effects, layer.transition);
        external_lut_params(&mut params, &binding);
        params.input_linear = input_linear;
        params.legacy_stage_active =
            f32::from(!bindings.domain.is_hdr() && legacy_stage_active(layer.effects));
        // MO1 R2/R3: the rotation correction needs the render aspect. All
        // `render_*` entries funnel through here with the output resolution,
        // and zero resolutions are refused above, so the quotient is exact.
        #[allow(clippy::cast_precision_loss)]
        {
            params.frame_aspect = height as f32 / width as f32;
        }
        pixel_coverage_edge(&mut params, width, height);
        params.blend_mode = draw_word(layer.mode, bindings, bindings.lit)
            + bindings.matte.map_or(0.0, |(_, word)| word);
        let target =
            (bindings.part.as_ref()).map_or((width, height), |part| part.take(&mut params));
        // The source draw is a single, single-sampled quad. Each bin can
        // receive at most one increment per pixel of its actual canvas.
        if bindings.counters.is_some() && target.0.checked_mul(target.1).is_none() {
            return Err(domains::overflow());
        }
        let shape = (layer.frame.shape())
            .map(|kind| {
                let shape = if params.pinned() {
                    params.pin_frame = picture_place::single([f64::from(width), f64::from(height)]);
                    let unplaced = LayerParams {
                        reframe_aspect: params.reframe_aspect,
                        reframe_focus_x: params.reframe_focus_x,
                        reframe_focus_y: params.reframe_focus_y,
                        ..LayerParams::default()
                    };
                    ShapeParams::new(kind, layer.effects, &unplaced, (width, height))
                } else {
                    ShapeParams::new(kind, layer.effects, &params, (width, height))
                        .on_canvas((width, height), target)
                };
                shape.in_domain(bindings.domain)
            })
            .transpose()?;
        let mut grade_bytes = grade_buffer_bytes_for(
            layer.effects,
            library,
            (width, height),
            coverage_view.and_then(clip_matte::CoverageView::node),
        )?;
        clip_matte::write_mask_and_view(
            bindings.mask,
            coverage_view,
            &mut params,
            &mut grade_bytes,
        );
        let sampler = if Self::is_pixel_exact_blit(layer, &params, target.0, target.1) {
            &self.point_sampler
        } else {
            &self.sampler
        };
        let residency = bindings
            .source
            .is_none()
            .then(|| layer.frame.residency())
            .flatten();
        let (source, view, upload) = if let Some(snapshot) = bindings.source {
            (None, snapshot.clone(), None)
        } else if let Some(texture) = residency.as_ref().and_then(|(key, _)| {
            self.texture_pool
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .resident(key)
        }) {
            let key = layer_pool_key::<F>(layer.frame.width(), layer.frame.height());
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (Some((key, texture)), view, None)
        } else {
            if batch.is_none() {
                *batch = Some(
                    self.upload_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .acquire()?,
                );
            }
            let (key, texture, upload) =
                self.upload_layer(layer, batch.as_ref().expect("acquired batch"))?;
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (Some((key, Arc::new(texture))), view, Some(upload))
        };
        let mut resources = self.bind_layer(
            source,
            &view,
            sampler,
            &params,
            shape.as_ref(),
            binding.atlas,
            &grade_bytes,
            bindings,
        );
        resources.plain_linear = shape.is_none()
            && coverage_view.is_none()
            && bindings.can_use_linear_over(layer, &params);
        resources.upload = upload;
        resources.residency = residency;
        Ok(resources)
    }

    /// Stage one pixel layer for a pooled source texture: a mapped staging
    /// buffer, rows padded to `COPY_BYTES_PER_ROW_ALIGNMENT` (ME15), which the
    /// frame copies into the texture ahead of its passes.
    fn upload_layer<F: CompositorInput>(
        &self,
        layer: &CompositorLayer<'_, F>,
        batch: &upload_ring::UploadLease,
    ) -> Result<LayerUpload, MediaError> {
        if layer.frame.width() == 0 || layer.frame.height() == 0 {
            return Err(MediaError::Backend(
                "invalid compositor input frame".to_owned(),
            ));
        }
        let pool_key = layer_pool_key::<F>(layer.frame.width(), layer.frame.height());
        let (_, pitch, bytes) =
            upload_row_layout(pool_key.width, pool_key.height, F::BYTES_PER_PIXEL)
                .ok_or_else(|| MediaError::Backend("invalid compositor input frame".to_owned()))?;
        let buffer = batch.buffer(&self.gpu, bytes);
        layer
            .frame
            .write_upload(&mut buffer.get_mapped_range_mut(..), pitch as usize)?;
        batch.unmap_current();
        let upload = (buffer, pitch);
        let texture = self.acquire_layer_texture(pool_key);
        #[cfg(test)]
        s3b_tests::upload(&upload.0);
        Ok((pool_key, texture, upload))
    }

    /// MO2 R28 (ME15): release a failed frame once its queued writes are
    /// done, waiting at most [`FAILED_FRAME_WAIT`]; past that it stays
    /// charged in `retired` until a later poll completes its submission.
    fn retire_failed(
        &self,
        frame: FrameResources,
        poll: impl FnOnce(&wgpu::Device, wgpu::PollType) -> Result<wgpu::PollStatus, wgpu::PollError>,
    ) {
        let (index, done) = self.submit_tracked([]);
        let wait = wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: Some(FAILED_FRAME_WAIT),
        };
        let _ = poll(&self.gpu.device, wait);
        if done.load(Ordering::Acquire) {
            self.release_layer_textures(frame);
        } else {
            self.retain(done, frame);
        }
        self.sweep_retired();
        self.upload_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .advance();
    }

    pub(crate) fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.upload_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_wake(wake);
    }
    pub(crate) fn upload_available(&self) -> bool {
        self.upload_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .available()
    }
    pub(crate) fn maintain(&self) {
        for _ in 0..2 {
            let _ = frame_poll(&self.gpu.device, wgpu::PollType::Poll);
            self.upload_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .advance();
        }
        self.sweep_retired();
        self.texture_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .maintain(false);
    }
    pub(crate) fn maintenance_deadline(&self) -> Option<std::time::Instant> {
        let pool = self
            .texture_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let expiry = pool
            .residents
            .values()
            .map(|e| e.used + RESIDENT_EXPIRY)
            .chain(pool.models.expiry())
            .min();
        let pending = !pool.retiring.is_empty()
            || pool
                .residents
                .values()
                .any(|e| e.prefetched && e.pixels.strong_count() == 0)
            || !self
                .retired
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
            || self
                .upload_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending();
        let settle_at = pending.then(|| std::time::Instant::now() + Duration::from_millis(1));
        expiry.into_iter().chain(settle_at).min()
    }

    fn submit_frame(
        &self,
        command: wgpu::CommandBuffer,
        frame: &FrameResources,
    ) -> (wgpu::SubmissionIndex, Arc<AtomicBool>) {
        let mut pool = self
            .texture_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let submitted = self.submit_tracked([command]);
        if let Some(batch) = &frame.upload_batch {
            batch.submitted(submitted.1.clone());
        }
        #[cfg(test)]
        s3b_tests::submitted_uploads(frame);
        pool.publish(frame, &submitted.1);
        submitted
    }

    pub(crate) fn clear_residency(&self) {
        self.texture_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .maintain(true);
    }

    #[cfg(feature = "blood-smear")]
    pub(crate) fn prefetch_title(
        &mut self,
        key: &crate::render::TitleCacheKey,
        frame: &WorkingFrame,
    ) -> bool {
        let shape = layer_pool_key::<WorkingFrame>(frame.width, frame.height);
        let bytes = texture_pool_bytes(shape);
        if bytes == 0
            || bytes > RESIDENT_MAX_BYTES
            || bytes != frame.byte_len() as u64
            || self.gpu.device_lost()
        {
            return false;
        }
        let Some((row, _, staging_bytes)) =
            upload_row_layout(frame.width, frame.height, WorkingFrame::BYTES_PER_PIXEL)
        else {
            return false;
        };
        let id = ResidencyKey::new(
            ResidentContent::Generated(key.clone()),
            TimeCode::ZERO,
            frame,
        );
        let pool = self
            .texture_pool
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = pool.residents.get_mut(&id) {
            entry.used = std::time::Instant::now();
            return true;
        }
        if !pool.make_room(bytes, None) {
            return false;
        }
        let texture = self.acquire_layer_texture(shape);
        let staging = self.gpu.ledger.charge((), staging_bytes);
        #[cfg(target_endian = "little")]
        let data: &[u8] = bytemuck::cast_slice(&frame.pixels);
        #[cfg(target_endian = "big")]
        let owned = frame.upload_bytes();
        #[cfg(target_endian = "big")]
        let data: &[u8] = &owned;
        self.gpu.queue.write_texture(
            texture.as_image_copy(),
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(frame.height),
            },
            texture.size(),
        );
        let (_, done) = self.submit_tracked([]);
        let pool = self
            .texture_pool
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        pool.resident_bytes += bytes;
        pool.residents.insert(
            id,
            Resident {
                pixels: Arc::downgrade(&frame.pixels),
                texture: Arc::new(texture),
                shape,
                used: std::time::Instant::now(),
                done: done.clone(),
                prefetched: true,
            },
        );
        self.retain(
            done,
            FrameResources {
                _staging: Some(staging),
                ..FrameResources::default()
            },
        );
        true
    }

    /// MO2 R28 (ME16): submit, with a flag set once that work completes.
    fn submit_tracked(
        &self,
        commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
    ) -> (wgpu::SubmissionIndex, Arc<AtomicBool>) {
        let done = Arc::new(AtomicBool::new(false));
        let index = self.gpu.queue.submit(commands);
        let flag = Arc::clone(&done);
        let wake = self
            .upload_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wake();
        let callback = move || {
            flag.store(true, Ordering::Release);
            if let Some(wake) = wake {
                wake();
            }
        };
        #[cfg(test)]
        let callback = s3b_tests::complete_callback(callback);
        self.gpu.queue.on_submitted_work_done(callback);
        (index, done)
    }

    /// Keep `frame` charged until `done`; [`Self::sweep_retired`] drops it.
    fn retain(&self, done: Arc<AtomicBool>, frame: FrameResources) {
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.push((done, frame));
    }

    /// MO2 R28 (ME16): recycle a read-back frame, or retain it, output
    /// included, while its unfinished submission may still run.
    fn finish_frame(&self, output: HeldTexture, mut frame: FrameResources) {
        if let Some(done) = frame.pending.take() {
            frame.output = Some(output);
            self.retain(done, frame);
        } else {
            self.release_layer_textures(frame);
        }
        self.sweep_retired();
        self.upload_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .advance();
    }

    /// MO2 R28 (ME15): a charged, mapped-at-creation `MAP_WRITE | COPY_SRC`
    /// buffer of `count` rows, each padded from `row` to the 256-byte
    /// `copy_buffer_to_texture` pitch, which is returned with it.
    fn staging_rows(
        &self,
        label: &str,
        (row, count): (u32, u32),
        rows: impl Iterator<Item = impl AsRef<[u8]>>,
    ) -> (Ledgered<wgpu::Buffer>, u32) {
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let staging = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: u64::from(padded) * u64::from(count),
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        {
            let mut mapped = staging.get_mapped_range_mut(..);
            for (index, source) in rows.enumerate() {
                let (source, start) = (source.as_ref(), index * padded as usize);
                mapped
                    .slice(start..start + source.len())
                    .copy_from_slice(source);
            }
        }
        staging.unmap();
        (self.gpu.charge_buffer(staging), padded)
    }

    /// Drop every retired frame whose submission a poll has since completed.
    fn sweep_retired(&self) {
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.retain(|(done, _)| !done.load(Ordering::Acquire));
    }

    /// Create one draw's uniform, grade buffer and bind group.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn bind_layer(
        &self,
        source: Option<(TexturePoolKey, Arc<HeldTexture>)>,
        view: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
        params: &LayerParams,
        shape: Option<&ShapeParams>,
        atlas: Arc<LutAtlas>,
        grade_bytes: &[u8],
        bindings: &LayerBindings<'_>,
    ) -> LayerResources {
        let grade = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright managed colour nodes"),
            size: u64::try_from(grade_bytes.len()).unwrap_or(u64::MAX),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let grade = self.gpu.charge_buffer(grade);
        self.gpu.queue.write_buffer(&grade, 0, grade_bytes);
        let uniform = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright compositor layer parameters"),
            size: UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform = self.gpu.charge_buffer(uniform);
        let mut params = *params;
        if let GradeDomain::Hdr2020 { g_max, .. } = bindings.domain {
            params.grade_max = g_max;
        }
        self.gpu.queue.write_buffer(&uniform, 0, &params.as_bytes());
        let shape = shape.map(|shape| {
            let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Kinewright compositor shape"),
                size: ShapeParams::BYTES as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.gpu.queue.write_buffer(&buffer, 0, &shape.as_bytes());
            self.gpu.charge_buffer(buffer)
        });
        let staging = grade.size() + UNIFORM_SIZE + shape.as_ref().map_or(0, |it| it.size());
        let (validity, offset) = bindings.validity;
        let bind_group = self
            .gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Kinewright compositor layer bindings"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&atlas.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: grade.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(
                            bindings.accumulator.unwrap_or(&self.dummy_accumulator.0),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: match bindings.counters {
                            Some(counters) => counters.as_entire_binding(),
                            None => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: validity,
                                offset,
                                size: NonZeroU64::new(4),
                            }),
                        },
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(
                            (bindings.matte).map_or(&self.dummy_accumulator.0, |(view, _)| view),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: shape
                            .as_deref()
                            .unwrap_or(&self.no_shape)
                            .as_entire_binding(),
                    },
                ],
            });
        LayerResources {
            plain_linear: false,
            source,
            upload: None,
            residency: None,
            _lut_atlas: atlas,
            _uniform: uniform,
            _grade: grade,
            _shape: shape,
            _staging: self.gpu.ledger.charge((), staging),
            bind_group,
        }
    }

    /// Resolve one layer's LUT atlas (CC4 4.1), reusing a cached one whenever
    /// the ordered slot signature is unchanged.
    ///
    /// The slot order is the managed nodes in `clip.effects` order followed by
    /// the legacy `cube_lut` slot, which is why the legacy stage can never
    /// displace a managed one and why managed `z_origin`s are computable from
    /// the managed nodes alone. Only *bound* slots are allocated, so the
    /// atlas depth is the sum of the sizes actually in use, never
    /// `5 * Smax`.
    ///
    /// A layer that binds nothing still gets the shared `S = 2` identity as a
    /// placeholder, so binding 3 stays valid without a "no LUT" code path and
    /// the disabled legacy uniforms address an in-bounds slot.
    ///
    /// # Errors
    ///
    /// Propagates `too_many_lut_nodes` / `missing_lut_asset` from
    /// [`managed_lut_slots`], the legacy `.cube` load failure, and a poisoned
    /// cache lock.
    pub(crate) fn lut_binding(
        &self,
        effects: &[Effect],
        library: Option<&LutLibrary>,
    ) -> Result<LayerLutBinding, MediaError> {
        self.lut_binding_in(effects, library, GradeDomain::Sdr709)
    }

    fn lut_binding_in(
        &self,
        effects: &[Effect],
        library: Option<&LutLibrary>,
        domain: GradeDomain,
    ) -> Result<LayerLutBinding, MediaError> {
        let mut slots = managed_lut_slots(effects, library)?.slots;
        let legacy_z_origin = slots.iter().map(|slot| slot.lut.size).sum::<u32>();
        let (legacy_lut, legacy_enabled) =
            self.cube_lut(if domain.is_hdr() { &[] } else { effects })?;
        if legacy_enabled || slots.is_empty() {
            debug_assert!(slots.len() <= COMPOSITOR_LEGACY_LUT_SLOT);
            slots.push(LutAtlasSlot {
                z_origin: legacy_z_origin,
                lut: Arc::clone(&legacy_lut),
            });
        }
        let atlas = self.lut_atlas(&slots)?;
        Ok(LayerLutBinding {
            atlas,
            legacy_enabled,
            legacy_z_origin: if legacy_enabled { legacy_z_origin } else { 0 },
            legacy_lut,
        })
    }

    /// Build or reuse the atlas for an ordered slot list.
    fn lut_atlas(&self, slots: &[LutAtlasSlot]) -> Result<Arc<LutAtlas>, MediaError> {
        {
            let mut cache = self
                .lut_atlas_cache
                .lock()
                .map_err(|_| MediaError::Backend("LUT atlas cache lock was poisoned".to_owned()))?;
            if let Some(index) = cache.iter().position(|atlas| atlas.matches(slots)) {
                let atlas = cache.remove(index);
                cache.insert(0, Arc::clone(&atlas));
                return Ok(atlas);
            }
        }
        let atlas = Arc::new(self.build_lut_atlas(slots)?);
        let mut cache = self
            .lut_atlas_cache
            .lock()
            .map_err(|_| MediaError::Backend("LUT atlas cache lock was poisoned".to_owned()))?;
        cache.insert(0, Arc::clone(&atlas));
        cache.truncate(LUT_ATLAS_CACHE_ENTRIES);
        let sizes = cache.iter().map(|entry| entry.bytes()).collect::<Vec<_>>();
        cache.truncate(atlas_cache_kept_entries(&sizes, LUT_ATLAS_CACHE_MAX_BYTES));
        Ok(atlas)
    }

    /// Allocate the depth-packed atlas and upload one slot at a time.
    fn build_lut_atlas(&self, slots: &[LutAtlasSlot]) -> Result<LutAtlas, MediaError> {
        let edge = slots.iter().map(|slot| slot.lut.size).max().unwrap_or(1);
        let depth = slots.iter().map(|slot| slot.lut.size).sum::<u32>().max(1);
        if slots.len() > COMPOSITOR_LUT_ATLAS_SLOTS
            || depth > COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D
        {
            return Err(MediaError::Backend(format!(
                "lut_atlas_too_large: {} slots totalling {depth} texels of depth exceed the \
                 negotiated {COMPOSITOR_LUT_ATLAS_SLOTS} slots / \
                 {COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D} texels",
                slots.len()
            )));
        }
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kinewright 3D LUT atlas"),
            size: wgpu::Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: depth,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // MO2 R28 (ME16): one charged staging buffer at the widest slot's
        // pitch, copied by its own submission and retained until it is done.
        let rows = slots.iter().flat_map(|slot| {
            let texels = slot.lut.rgba.chunks_exact(slot.lut.size as usize * 4);
            texels.map(|row| row.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())
        });
        let count = slots.iter().map(|slot| slot.lut.size.pow(2)).sum();
        let label = "Kinewright 3D LUT atlas staging";
        let (staging, pitch) = self.staging_rows(label, (edge.saturating_mul(16), count), rows);
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut offset = 0;
        for slot in slots {
            let size = slot.lut.size;
            let layout = wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(size),
            };
            let target = wgpu::TexelCopyTextureInfo {
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: slot.z_origin,
                },
                ..texture.as_image_copy()
            };
            let extent = wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: size,
            };
            let source = wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout,
            };
            encoder.copy_buffer_to_texture(source, target, extent);
            offset += u64::from(pitch) * u64::from(size.pow(2));
        }
        let (_, done) = self.submit_tracked([encoder.finish()]);
        let buffers = vec![staging];
        self.retain(
            done,
            FrameResources {
                buffers,
                ..FrameResources::default()
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(LutAtlas {
            texture: self.gpu.charge_texture(texture),
            view,
            slots: slots
                .iter()
                .map(|slot| CachedLutSlot {
                    lut: Arc::clone(&slot.lut),
                    size: slot.lut.size,
                    z_origin: slot.z_origin,
                })
                .collect(),
        })
    }

    fn cube_lut(&self, effects: &[Effect]) -> Result<(Arc<CubeLut>, bool), MediaError> {
        let Some(effect) = effects
            .iter()
            .rev()
            .find(|effect| effect.enabled && effect.name == "cube_lut")
        else {
            return Ok((Arc::clone(&self.identity_lut), false));
        };
        let Some(ParamValue::Text(path)) = effect.parameters.get("path") else {
            return Err(MediaError::Backend(
                "cube_lut requires a non-empty text path parameter".to_owned(),
            ));
        };
        if path.trim().is_empty() {
            return Err(MediaError::Backend(
                "cube_lut requires a non-empty text path parameter".to_owned(),
            ));
        }
        self.load_cube_lut(Path::new(path)).map(|lut| (lut, true))
    }

    fn load_cube_lut(&self, path: &Path) -> Result<Arc<CubeLut>, MediaError> {
        crate::locator::before_file_open()?;
        let canonical = fs::canonicalize(path).map_err(|error| {
            MediaError::Backend(format!(
                "could not resolve .cube LUT {}: {error}",
                path.display()
            ))
        })?;
        let metadata = fs::metadata(&canonical).map_err(|error| {
            MediaError::Backend(format!(
                "could not inspect .cube LUT {}: {error}",
                canonical.display()
            ))
        })?;
        let modified = metadata.modified().ok();
        {
            let cache = self
                .lut_cache
                .lock()
                .map_err(|_| MediaError::Backend("3D LUT cache lock was poisoned".to_owned()))?;
            if let Some(cached) = cache.get(&canonical)
                && cached.modified == modified
                && cached.len == metadata.len()
            {
                return Ok(Arc::clone(&cached.lut));
            }
        }
        let source = fs::read_to_string(&canonical).map_err(|error| {
            MediaError::Backend(format!(
                "could not read .cube LUT {}: {error}",
                canonical.display()
            ))
        })?;
        let lut = Arc::new(parse_cube_lut(&source)?);
        self.lut_cache
            .lock()
            .map_err(|_| MediaError::Backend("3D LUT cache lock was poisoned".to_owned()))?
            .insert(
                canonical,
                CachedCubeLut {
                    modified,
                    len: metadata.len(),
                    lut: Arc::clone(&lut),
                },
            );
        Ok(lut)
    }

    /// Copy the `Rgba16Float` render target back and visit every pixel as
    /// linear f32 RGBA.
    ///
    /// The output transform is the caller's: this helper deliberately owns no
    /// colour policy, so monitoring and delivery encodings stay selected from
    /// their `ColorDescription`.
    fn for_each_linear_pixel(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        mut visit: impl FnMut([f32; 4]) -> Result<(), MediaError>,
    ) -> Result<(), MediaError> {
        self.for_each_pixel_bits(width, height, output, encoder, frame, |bits| {
            visit(bits.map(|channel| f16::from_bits(channel).to_f32()))
        })
    }

    /// Submit the composite and readback, verify per-layer non-finite
    /// validity flags, and pass the mapped pixel slice and row geometry to `f`.
    #[allow(clippy::too_many_lines)]
    fn with_mapped_readback<R>(
        &self,
        area: Readback,
        output: &wgpu::Texture,
        mut encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        f: impl FnOnce(&[u8], usize, usize, usize) -> Result<R, MediaError>,
    ) -> Result<R, MediaError> {
        let (width, height, origin) = match area {
            Readback::Frame(width, height) => {
                self.gpu
                    .full_frame_readbacks
                    .fetch_add(1, Ordering::Relaxed);
                (width, height, wgpu::Origin3d::ZERO)
            }
            Readback::Pixel(x, y) => (1, 1, wgpu::Origin3d { x, y, z: 0 }),
        };
        let row_bytes = width.saturating_mul(8);
        let padded_row_bytes = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let pixel_bytes = u64::from(padded_row_bytes).saturating_mul(u64::from(height));
        // MO2 R10: the validity flags ride the same readback, after the pixels.
        let flags = frame.validity.as_ref().or(frame.pooled_flags.as_ref());
        let flag_bytes = flags.map_or(0, |flags| flags.size());
        let counter_offset = pixel_bytes + flag_bytes;
        let size = if let Some(domains) = &frame.domains {
            let Some(size) = counter_offset
                .checked_add(domains.bytes)
                .filter(|&n| n <= self.gpu.device.limits().max_buffer_size)
            else {
                // Even before submission, staging may have queued uploads.
                self.retire_failed(std::mem::take(frame), frame_poll);
                return Err(domains::overflow());
            };
            size
        } else {
            counter_offset
        };
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright compositor readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let buffer = self.gpu.charge_buffer(buffer);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: output,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row_bytes),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        if let Some(flags) = flags {
            encoder.copy_buffer_to_buffer(flags, 0, &buffer, pixel_bytes, flag_bytes);
        }
        if let Some(domains) = &frame.domains {
            domains.copy_to(&mut encoder, &buffer, counter_offset);
        }
        let (index, done) = self.submit_frame(encoder.finish(), frame);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let callback = move |result| {
            let _ = sender.send(result);
        };
        #[cfg(test)]
        let callback = ledger_probes::review4_callback(callback);
        buffer.slice(..).map_async(wgpu::MapMode::Read, callback);
        let wait = wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        };
        let polled = frame_poll(&self.gpu.device, wait);
        let mapped = match polled {
            Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => {
                receiver.recv().ok()
            }
            _ => receiver.try_recv().ok(),
        };
        let Some(mapped) = mapped else {
            frame.buffers.push(buffer);
            frame.pending = Some(done);
            return Err(MediaError::Backend(match polled {
                Err(error) => format!("wgpu readback poll failed: {error}"),
                Ok(_) => "wgpu readback callback stopped".to_owned(),
            }));
        };
        mapped
            .map_err(|error| MediaError::Backend(format!("wgpu readback map failed: {error}")))?;
        let slice = buffer.slice(..);
        let mapped = slice.get_mapped_range();
        let stride = usize::try_from(self.validity_stride).unwrap_or(usize::MAX);
        let pixel_bytes_usize = usize::try_from(pixel_bytes).unwrap_or_default();
        let (pixels_and_flags, counters) =
            mapped.split_at(usize::try_from(counter_offset).expect("offset fits the mapped proof"));
        let invalid = pixels_and_flags[pixel_bytes_usize..]
            .chunks(stride)
            .position(|slot| slot[..4] != [0; 4]);
        let invalid = match (&mut frame.domains, self.domain_frame) {
            (Some(domains), Some(at)) => domains.read(at, counters, invalid),
            _ => Ok(invalid),
        };
        let outcome = invalid.and_then(|invalid| {
            if let Some(layer) = invalid {
                Err(MediaError::NonFiniteRender {
                    layer,
                    clip: None,
                    at: None,
                })
            } else {
                let src_stride = usize::try_from(padded_row_bytes).unwrap_or_default();
                let row_len = usize::try_from(row_bytes).unwrap_or_default();
                let rows = usize::try_from(height).unwrap_or_default();
                f(&mapped[..pixel_bytes_usize], src_stride, row_len, rows)
            }
        });
        drop(mapped);
        buffer.unmap();
        outcome
    }

    /// The readback behind [`Self::for_each_linear_pixel`], visiting each
    /// pixel's raw f16 bits (PF1 G-1 indexes its monitor table by them).
    fn for_each_pixel_bits(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        mut visit: impl FnMut([u16; 4]) -> Result<(), MediaError>,
    ) -> Result<(), MediaError> {
        self.with_mapped_readback(
            Readback::Frame(width, height),
            output,
            encoder,
            frame,
            |mapped, padded_row_bytes, row_bytes, rows| {
                for row in 0..rows {
                    let start = row.saturating_mul(padded_row_bytes);
                    let end = start.saturating_add(row_bytes);
                    for pixel in mapped[start..end].as_chunks::<8>().0 {
                        let bits = [
                            u16::from_le_bytes([pixel[0], pixel[1]]),
                            u16::from_le_bytes([pixel[2], pixel[3]]),
                            u16::from_le_bytes([pixel[4], pixel[5]]),
                            u16::from_le_bytes([pixel[6], pixel[7]]),
                        ];
                        visit(bits)?;
                    }
                }
                Ok(())
            },
        )
    }

    /// Encode the composited working surface for the supplied monitoring
    /// description (CC1 2.2.6).
    ///
    /// The BT.709 OETF is applied in f32 and RGB is clamped and quantized
    /// exactly once, here, at the display boundary.
    ///
    /// A 4096-entry *interpolated* LUT was rejected because interpolation
    /// error near black, where the OETF slope is 4.5, does not provably stay
    /// inside the CC1 6.2 monitor gate. PF1 G-1's BT.709 table is different:
    /// one entry per f16 bit pattern, each computed by that exact f32 math, no
    /// interpolation, and exhaustively equal to `encode_monitor_rgba8`.
    #[allow(clippy::too_many_arguments)]
    fn readback_for(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        monitoring: &ColorDescription,
        purpose: MonitorPurpose,
    ) -> Result<FrameTexture, MediaError> {
        if purpose == MonitorPurpose::LiveMonitor && monitoring.transfer == ColorTransfer::Bt709 {
            #[cfg(test)]
            LIVE_TABLE_FRAMES.with(|frames| frames.set(frames.get() + 1));
            let out_row_bytes = usize::try_from(width).unwrap_or_default().saturating_mul(4);
            let total_rows = usize::try_from(height).unwrap_or_default();
            let mut rgba = vec![0_u8; out_row_bytes.saturating_mul(total_rows)];
            self.with_mapped_readback(
                Readback::Frame(width, height),
                output,
                encoder,
                frame,
                |mapped, src_stride, src_row_bytes, rows| {
                    let workers = readback_worker_count(rows.saturating_mul(out_row_bytes / 4));
                    let encode_band = |row_start: usize, dst_band: &mut [u8]| {
                        for (local_row, dst_row) in
                            dst_band.chunks_exact_mut(out_row_bytes).enumerate()
                        {
                            let start = (row_start + local_row) * src_stride;
                            let src_row = &mapped[start..start + src_row_bytes];
                            for (pixel, out) in src_row
                                .as_chunks::<8>()
                                .0
                                .iter()
                                .zip(dst_row.as_chunks_mut::<4>().0)
                            {
                                let bits = [
                                    u16::from_le_bytes([pixel[0], pixel[1]]),
                                    u16::from_le_bytes([pixel[2], pixel[3]]),
                                    u16::from_le_bytes([pixel[4], pixel[5]]),
                                    u16::from_le_bytes([pixel[6], pixel[7]]),
                                ];
                                *out = monitor_rgba8(bits);
                            }
                        }
                    };
                    if workers <= 1 || out_row_bytes == 0 {
                        encode_band(0, &mut rgba);
                    } else {
                        let rows_per_chunk = rows.div_ceil(workers).max(1);
                        let chunk_bytes = rows_per_chunk * out_row_bytes;
                        std::thread::scope(|scope| {
                            for (idx, dst_band) in rgba.chunks_mut(chunk_bytes).enumerate() {
                                let row_start = idx * rows_per_chunk;
                                scope.spawn(move || encode_band(row_start, dst_band));
                            }
                        });
                    }
                    Ok(())
                },
            )?;
            return Ok(FrameTexture {
                width,
                height,
                rgba: Arc::new(rgba),
            });
        }
        let mut rgba = Vec::with_capacity(
            usize::try_from(width)
                .unwrap_or_default()
                .saturating_mul(usize::try_from(height).unwrap_or_default())
                .saturating_mul(4),
        );
        self.for_each_linear_pixel(width, height, output, encoder, frame, |linear| {
            let monitor_code =
                encode_monitor_rgba8_for_description(linear, monitoring).map_err(|error| {
                    MediaError::Backend(format!(
                        "managed monitoring encode rejected (transfer={:?}): {error}",
                        monitoring.transfer
                    ))
                })?;
            rgba.extend_from_slice(&monitor_code);
            Ok(())
        })?;
        Ok(FrameTexture {
            width,
            height,
            rgba: Arc::new(rgba),
        })
    }

    /// Encode the composited working surface for the supplied delivery
    /// description as RGBA64LE (CC1 3, delivery branch).
    ///
    /// Nominal white is
    /// [`DELIVERY_INTERMEDIATE_WHITE`](crate::color_pipeline::DELIVERY_INTERMEDIATE_WHITE),
    /// so the export filter graph reads the intermediate on the scale
    /// `libswscale` expects for 16-bit RGB.
    fn readback_rgba16(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        delivery: &ColorDescription,
    ) -> Result<DeliveryFrame, MediaError> {
        let row_bytes = usize::try_from(width).unwrap_or_default().saturating_mul(8);
        let rows = usize::try_from(height).unwrap_or_default();
        let mut rgba64le = vec![0_u8; row_bytes.saturating_mul(rows)];
        self.readback_rgba16_into(
            width,
            height,
            output,
            encoder,
            frame,
            delivery,
            &mut rgba64le,
            row_bytes,
        )?;
        Ok(DeliveryFrame {
            width,
            height,
            rgba64le,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn readback_rgba16_into(
        &self,
        width: u32,
        height: u32,
        output: &wgpu::Texture,
        encoder: wgpu::CommandEncoder,
        frame: &mut FrameResources,
        delivery: &ColorDescription,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> Result<(), MediaError> {
        let out_row_bytes = usize::try_from(width).unwrap_or_default().saturating_mul(8);
        let total_rows = usize::try_from(height).unwrap_or_default();
        if dst_stride < out_row_bytes
            || (total_rows > 0
                && dst.len()
                    < (total_rows - 1)
                        .saturating_mul(dst_stride)
                        .saturating_add(out_row_bytes))
        {
            return Err(MediaError::Backend(
                "compositor delivery destination buffer is too small".to_owned(),
            ));
        }
        if delivery.transfer == ColorTransfer::Bt709 {
            return self.with_mapped_readback(
                Readback::Frame(width, height),
                output,
                encoder,
                frame,
                |mapped, src_stride, src_row_bytes, rows| {
                    let workers = readback_worker_count(rows.saturating_mul(out_row_bytes / 8));
                    let encode_band = |row_start: usize, band_rows: usize, dst_band: &mut [u8]| {
                        for local_row in 0..band_rows {
                            let s0 = (row_start + local_row) * src_stride;
                            let d0 = local_row * dst_stride;
                            let src_row = &mapped[s0..s0 + src_row_bytes];
                            let dst_row = &mut dst_band[d0..d0 + out_row_bytes];
                            for (pixel, out) in src_row
                                .as_chunks::<8>()
                                .0
                                .iter()
                                .zip(dst_row.as_chunks_mut::<8>().0)
                            {
                                let bits = [
                                    u16::from_le_bytes([pixel[0], pixel[1]]),
                                    u16::from_le_bytes([pixel[2], pixel[3]]),
                                    u16::from_le_bytes([pixel[4], pixel[5]]),
                                    u16::from_le_bytes([pixel[6], pixel[7]]),
                                ];
                                let [r, g, b, a] = delivery_rgba16(bits);
                                let rb = r.to_le_bytes();
                                let gb = g.to_le_bytes();
                                let bb = b.to_le_bytes();
                                let ab = a.to_le_bytes();
                                *out = [rb[0], rb[1], gb[0], gb[1], bb[0], bb[1], ab[0], ab[1]];
                            }
                        }
                    };
                    if workers <= 1 || out_row_bytes == 0 || total_rows == 0 {
                        encode_band(0, rows, dst);
                    } else {
                        let rows_per_chunk = rows.div_ceil(workers).max(1);
                        let chunk_bytes = rows_per_chunk * dst_stride;
                        let used = total_rows.saturating_mul(dst_stride).min(dst.len());
                        std::thread::scope(|scope| {
                            for (idx, dst_band) in dst[..used].chunks_mut(chunk_bytes).enumerate() {
                                let row_start = idx * rows_per_chunk;
                                if row_start < rows {
                                    let band_rows = (rows - row_start).min(rows_per_chunk);
                                    scope
                                        .spawn(move || encode_band(row_start, band_rows, dst_band));
                                }
                            }
                        });
                    }
                    Ok(())
                },
            );
        }
        let mut row = 0_usize;
        let mut col = 0_usize;
        let width_px = usize::try_from(width).unwrap_or_default();
        self.for_each_linear_pixel(width, height, output, encoder, frame, |linear| {
            let delivery_code =
                encode_delivery_for_description(linear, delivery).map_err(|error| {
                    MediaError::Backend(format!(
                        "managed delivery encode rejected (transfer={:?}): {error}",
                        delivery.transfer
                    ))
                })?;
            let off = row * dst_stride + col * 8;
            let [r, g, b, a] = delivery_code;
            let rb = r.to_le_bytes();
            let gb = g.to_le_bytes();
            let bb = b.to_le_bytes();
            let ab = a.to_le_bytes();
            dst[off..off + 8]
                .copy_from_slice(&[rb[0], rb[1], gb[0], gb[1], bb[0], bb[1], ab[0], ab[1]]);
            col += 1;
            if col == width_px {
                col = 0;
                row += 1;
            }
            Ok(())
        })
    }

    /// Render and read back the production working surface (CC6 §2.2).
    ///
    /// This is the composited scene-linear `Rgba16Float` render target read
    /// back verbatim: **no transfer and no clamp**, so values may be negative
    /// and may exceed `1.0`. The delivery clamp is the only clamp in the
    /// managed pipeline and nothing downstream of it can count what it ate,
    /// which is exactly why CC6 names this surface.
    ///
    /// # Errors
    ///
    /// Returns a media error when the composite or the GPU readback fails.
    pub fn render_working<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
    ) -> Result<LinearRgbaImage, MediaError> {
        self.render_working_with_luts(resolution, layers, None)
    }

    /// [`Self::render_working`] with the verified CC4 LUT library.
    ///
    /// # Errors
    ///
    /// Returns a media error when the composite or the GPU readback fails.
    pub fn render_working_with_luts<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
    ) -> Result<LinearRgbaImage, MediaError> {
        self.render_working_with_reference(resolution, layers, library, WorkingReference::default())
    }

    /// Supply HDR pixel layers in linear Rec.2020 working units.
    pub(crate) fn render_working_with_reference<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        reference: WorkingReference,
    ) -> Result<LinearRgbaImage, MediaError> {
        self.render_working_report(resolution, layers, library, reference)
            .map(|(image, _)| image)
    }

    pub(crate) fn render_working_report<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        reference: WorkingReference,
    ) -> Result<(LinearRgbaImage, Vec<NodeDomainReport>), MediaError> {
        self.render_linear(Ground::Black, resolution, layers, library, reference)
            .map(|(frame, rows)| (frame.image, rows))
    }

    pub(crate) fn layer_covers_pixel<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layer: CompositorLayer<'_, F>,
        library: &LutLibrary,
        reference: WorkingReference,
        (x, y): (u32, u32),
    ) -> Result<bool, MediaError> {
        let (output, mut frame, encoder) = self.composite_on(
            Ground::Transparent,
            resolution,
            &[layer],
            Some(library),
            None,
            reference,
        )?;
        let result = self.with_mapped_readback(
            Readback::Pixel(x, y),
            &output,
            encoder,
            &mut frame,
            |bytes, _, _, _| {
                let alpha = f16::from_le_bytes([bytes[6], bytes[7]]);
                Ok(alpha > f16::ZERO)
            },
        );
        self.finish_frame(output, frame);
        result
    }

    /// [`Self::render_working_with_luts`] on nothing instead of black.
    /// Colour is multiplied by coverage, with any glow added on top.
    pub(crate) fn render_transparent<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
    ) -> Result<LayerImage, MediaError> {
        self.render_transparent_with_reference(
            resolution,
            layers,
            library,
            WorkingReference::default(),
        )
    }

    /// Like [`Self::render_working_with_reference`] over transparent black.
    pub(crate) fn render_transparent_with_reference<F: CompositorInput>(
        &self,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        reference: WorkingReference,
    ) -> Result<LayerImage, MediaError> {
        self.render_linear(Ground::Transparent, resolution, layers, library, reference)
            .map(|(frame, _)| frame)
    }

    fn render_linear<F: CompositorInput>(
        &self,
        ground: Ground,
        resolution: (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        library: Option<&LutLibrary>,
        reference: WorkingReference,
    ) -> Result<(LayerImage, Vec<NodeDomainReport>), MediaError> {
        let (width, height) = resolution;
        let (output, mut frame, encoder) =
            self.composite_on(ground, resolution, layers, library, None, reference)?;
        let mut values = Vec::with_capacity(
            usize::try_from(width)
                .unwrap_or_default()
                .saturating_mul(usize::try_from(height).unwrap_or_default())
                .saturating_mul(4),
        );
        let readback = self
            .for_each_linear_pixel(width, height, &output, encoder, &mut frame, |linear| {
                values.extend(linear);
                Ok(())
            })
            .map(|()| {
                (
                    LayerImage {
                        image: LinearRgbaImage {
                            width,
                            height,
                            pixels: values,
                        },
                        has_glow: frame.has_glow,
                    },
                    frame
                        .domains
                        .as_mut()
                        .map(|domains| std::mem::take(&mut domains.rows))
                        .unwrap_or_default(),
                )
            });
        self.finish_frame(output, frame);
        readback
    }
}

/// The interval of one source axis that fills the layer. The other axis
/// stays whole.
#[derive(Clone, Copy)]
pub(crate) struct Reframe {
    pub axis: usize,
    pub start: f32,
    pub visible: f32,
}

impl LayerParams {
    /// The same cover crop as `fragment_main`, for sources drawn without a texture.
    pub(crate) fn reframe(&self, source: (u32, u32)) -> Option<Reframe> {
        let target = self.reframe_aspect;
        if target <= 0.0 {
            return None;
        }
        let aspect = raster_aspect_of(source);
        let (axis, focus, visible) = if aspect > target {
            (0, self.reframe_focus_x, target / aspect)
        } else if aspect < target {
            (1, self.reframe_focus_y, aspect / target)
        } else {
            return None;
        };
        let start = (focus - visible * 0.5).clamp(0.0, 1.0 - visible);
        Some(Reframe {
            axis,
            start,
            visible,
        })
    }

    /// Approximate the opening of a rectangular wipe for choosing a timing
    /// reference. Only a rendered comparison can tell whether any ink shows.
    pub(crate) fn mask_area_for_timing(
        &self,
        effects: &[Effect],
        local: Option<kinewright_core::TimeCode>,
    ) -> f32 {
        if self.mask_shape <= 0.5 || self.mask_shape > 1.5 {
            return 1.0;
        }
        // Window masks replace the single rectangle at draw time. Its
        // default dimensions say nothing about their combined coverage.
        let at = local.unwrap_or(kinewright_core::TimeCode(0));
        if let Some(mask) = effects
            .iter()
            .rfind(|fx| fx.name == "mask" && local.map_or(fx.enabled, |at| fx.is_enabled_at(at)))
            && (mask
                .integer_parameter_at(kinewright_core::MASK_WINDOW_COUNT_PARAMETER, at)
                .unwrap_or_default()
                > 0
                || kinewright_core::mask_motion(&mask.evaluated_at(at))
                    != kinewright_core::MASK_MOTION_IDENTITY)
        {
            return 1.0;
        }
        let inverted = self.mask_invert > 0.5;
        let extent = |center: f32, size: f32| {
            let half = size
                * 0.5
                * if inverted {
                    1.0 - self.mask_feather * 0.5
                } else {
                    1.0
                };
            ((center + half).min(1.0) - (center - half).max(0.0)).max(0.0)
        };
        let area = extent(self.mask_center_x, self.mask_width)
            * extent(self.mask_center_y, self.mask_height);
        if inverted { 1.0 - area } else { area }
    }

    /// The left, right, top and bottom crop, as fractions of the layer.
    pub(crate) const fn crop_insets(&self) -> [f32; 4] {
        [
            self.crop_left,
            self.crop_right,
            self.crop_top,
            self.crop_bottom,
        ]
    }

    pub(crate) fn pinned(&self) -> bool {
        self.pin[2].iter().any(|&v| v != 0.0)
    }

    fn as_bytes(self) -> [u8; UNIFORM_BYTES] {
        let values = [
            self.brightness,
            self.contrast,
            self.saturation,
            self.opacity,
            self.scale,
            self.offset_x,
            self.offset_y,
            self.fade_mix,
            self.fade_white,
            self.crop_left,
            self.crop_right,
            self.crop_top,
            self.crop_bottom,
            self.reframe_aspect,
            self.reframe_focus_x,
            self.reframe_focus_y,
            self.exposure,
            self.temperature,
            self.tint,
            self.lut_preset,
            self.lut_intensity,
            self.mask_shape,
            self.mask_center_x,
            self.mask_center_y,
            self.mask_width,
            self.mask_height,
            self.mask_feather,
            self.mask_invert,
            self.key_red,
            self.key_green,
            self.key_blue,
            self.key_threshold,
            self.key_softness,
            self.key_spill,
            self.external_lut_enabled,
            self.external_lut_intensity,
            self.external_domain_min_r,
            self.external_domain_min_g,
            self.external_domain_min_b,
            self.external_domain_max_r,
            self.external_domain_max_g,
            self.external_domain_max_b,
            self.input_linear,
            self.legacy_stage_active,
            self.external_lut_z_origin,
            self.external_lut_size,
            self.scale_x,
            self.scale_y,
            self.rotation,
            self.frame_aspect,
            self.anchor_x,
            self.anchor_y,
            self.blend_mode,
            self.coverage_edge,
            self.coverage_axis,
            self.coverage_on,
            self.mask_block,
            self.key_method,
            self.key_screen_removal,
            self.key_screen_softness,
            self.key_screen_spill,
            self.key_screen_balance,
            self.carrier[0],
            self.carrier[1],
            self.carrier[2],
            self.carrier[3],
            self.carrier[4],
            self.carrier[5],
            self.carrier_on,
            self.grade_max,
            self.pin[0][0],
            self.pin[0][1],
            self.pin[0][2],
            self.pin[1][0],
            self.pin[1][1],
            self.pin[1][2],
            self.pin[2][0],
            self.pin[2][1],
            self.pin[2][2],
            self.pin_frame[0],
            self.pin_frame[1],
        ];
        // Compile-forced: the word list and the uniform size agree, so a
        // field added to one side cannot silently desync the other.
        let values: [f32; UNIFORM_FLOATS] = values;
        let mut bytes = [0_u8; UNIFORM_BYTES];
        for (index, value) in values.into_iter().enumerate() {
            let start = index * 4;
            bytes[start..start + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

/// How many leading atlas-cache entries fit inside the retained-byte budget.
///
/// `sizes` is most-recently-used first, so this is a prefix decision: keep
/// entries until adding one more would exceed `max_bytes`, then drop the whole
/// tail. The head is *never* dropped — an atlas that alone exceeds the budget
/// still stays cached, because it is the one the current frame just built and
/// evicting it would guarantee a rebuild on the very next frame while freeing
/// nothing that is not already alive through the caller's `Arc`.
///
/// Split out from the cache write so the budget is testable without a GPU:
/// building a real [`LutAtlas`] needs a device, and the sizes that make the
/// trim interesting are hundreds of megabytes of texture.
fn atlas_cache_kept_entries(sizes: &[u64], max_bytes: u64) -> usize {
    let mut retained = 0_u64;
    for (index, bytes) in sizes.iter().enumerate() {
        retained = retained.saturating_add(*bytes);
        if retained > max_bytes && index > 0 {
            return index;
        }
    }
    sizes.len()
}

/// One bound slot: which lattice, where it starts in the atlas depth.
#[derive(Clone)]
struct LutAtlasSlot {
    z_origin: u32,
    lut: Arc<CubeLut>,
}

/// The retained identity of one lattice bound to a cached atlas (CC4 4.1).
///
/// The contract keys the atlas cache on the ordered `(sha256, size)` list of
/// bound slots. A [`LutLibrary`] is looked up by
/// [`kinewright_core::LutAssetId`], and the hash it retains per entry is not
/// carried down to a bound slot, so this uses the identity of the verified
/// lattice instead — and *retains a strong `Arc` to it*. Retention is what makes the
/// comparison sound: a cached atlas keeps its own sources alive, so no other
/// allocation can ever occupy those addresses while the atlas is cached, and
/// `Arc::ptr_eq` therefore proves the very same verified samples rather than
/// merely the same address. Comparing an unretained raw pointer would be an
/// ABA bug: an edited LUT reparsed into a freed allocation's address would
/// have hit a stale atlas and rendered the old look.
///
/// This is *stricter* than the contract's hash key, never looser: two distinct
/// allocations of identical bytes miss the cache and rebuild.
#[derive(Clone)]
struct CachedLutSlot {
    lut: Arc<CubeLut>,
    size: u32,
    z_origin: u32,
}

impl CachedLutSlot {
    /// Whether this cached slot is the same lattice bound the same way.
    fn matches(&self, slot: &LutAtlasSlot) -> bool {
        Arc::ptr_eq(&self.lut, &slot.lut)
            && self.size == slot.lut.size
            && self.z_origin == slot.z_origin
    }
}

/// CC4 4.1's single depth-packed `Rgba32Float` 3D atlas at binding 3.
///
/// Dimensions are `(Smax, Smax, sum of the bound slot sizes)`; a slot smaller
/// than `Smax` simply leaves the trailing texels of its `x`/`y` rows unused.
/// WGSL has no `texture_3d_array` and separate bindings are capped at sixteen
/// sampled textures per stage, so depth packing is what keeps the binding
/// count unchanged.
pub(crate) struct LutAtlas {
    /// The owning handle for `view`, and the source of the cache's size
    /// accounting.
    texture: HeldTexture,
    view: wgpu::TextureView,
    /// The bound slots in slot order: managed slots `0..n`, then the legacy
    /// `cube_lut` slot. This vector *is* the cache key, and it holds a strong
    /// `Arc` to every lattice it was built from, so a cached atlas pins its
    /// own sources for as long as it can be served.
    slots: Vec<CachedLutSlot>,
}

impl LutAtlas {
    /// Whether this atlas was built from exactly this ordered slot list.
    fn matches(&self, slots: &[LutAtlasSlot]) -> bool {
        self.slots.len() == slots.len()
            && self
                .slots
                .iter()
                .zip(slots)
                .all(|(cached, slot)| cached.matches(slot))
    }

    /// The `(size, z_origin)` of each bound slot, in slot order.
    #[cfg(test)]
    pub(crate) fn slot_layout(&self) -> Vec<(u32, u32)> {
        self.slots
            .iter()
            .map(|slot| (slot.size, slot.z_origin))
            .collect()
    }

    /// The lattices this atlas retains, in slot order.
    #[cfg(test)]
    pub(crate) fn retained_slots(&self) -> Vec<Arc<CubeLut>> {
        self.slots
            .iter()
            .map(|slot| Arc::clone(&slot.lut))
            .collect()
    }

    /// The allocated atlas extent, `(width, height, depth)`.
    #[cfg(test)]
    pub(crate) fn extent(&self) -> (u32, u32, u32) {
        let size = self.texture.size();
        (size.width, size.height, size.depth_or_array_layers)
    }

    /// The GPU memory this atlas occupies, for the cache's byte budget.
    fn bytes(&self) -> u64 {
        let size = self.texture.size();
        u64::from(size.width)
            .saturating_mul(u64::from(size.height))
            .saturating_mul(u64::from(size.depth_or_array_layers))
            .saturating_mul(16)
    }
}

/// Everything one layer needs from the LUT atlas: the texture its bind group
/// reads, and where the legacy stage's slot lives inside it.
pub(crate) struct LayerLutBinding {
    atlas: Arc<LutAtlas>,
    legacy_enabled: bool,
    legacy_lut: Arc<CubeLut>,
    legacy_z_origin: u32,
}

/// How many *active* LUT nodes a layer carries (CC4 3.6: an inactive node is
/// the exact identity, is never written, and occupies no atlas slot).
fn active_lut_node_count(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| {
            effect.enabled
                && classify_color_node(effect).is_some_and(ColorNodeKind::is_lut)
                && color_node_inactive_reason(effect).is_none()
        })
        .count()
}

/// Two assets can use identical cached samples in different authored spaces.
struct ManagedLutSlots {
    slots: Vec<LutAtlasSlot>,
    spaces: [WorkingSpace; COMPOSITOR_LUT_SLOTS_PER_LAYER],
}

/// Assign atlas slots to the layer's active LUT nodes, in record order.
///
/// Slot `k` is the `k`-th active LUT node in `clip.effects` order and starts at
/// the running depth sum, so the ordered stack keeps its serialized order and
/// the legacy slot that follows can never displace a managed one.
///
/// # Errors
///
/// * `too_many_lut_nodes:` when more than [`COMPOSITOR_LUT_SLOTS_PER_LAYER`]
///   LUT nodes are active. Core rejects this on the edit path
///   (`LUT_NODE_LIMIT_PER_LAYER`); this is the defensive gate.
/// * `missing_lut_asset:` when an active node's asset is not in the verified
///   library. CC4 2.3 forbids silently dropping the node, so the render fails.
fn managed_lut_slots(
    effects: &[Effect],
    library: Option<&LutLibrary>,
) -> Result<ManagedLutSlots, MediaError> {
    let active = active_lut_node_count(effects);
    if active > COMPOSITOR_LUT_SLOTS_PER_LAYER {
        return Err(MediaError::Backend(format!(
            "too_many_lut_nodes: layer carries {active} active LUT nodes, \
             at most {COMPOSITOR_LUT_SLOTS_PER_LAYER} are allowed"
        )));
    }
    let mut slots: Vec<LutAtlasSlot> = Vec::with_capacity(active);
    let mut spaces = [WorkingSpace::Sdr709; COMPOSITOR_LUT_SLOTS_PER_LAYER];
    let mut z_origin = 0_u32;
    for effect in effects {
        let Some(kind) = classify_color_node(effect) else {
            continue;
        };
        if !effect.enabled || !kind.is_lut() || color_node_inactive_reason(effect).is_some() {
            continue;
        }
        let params = LutNodeParams::from_effect(effect);
        let asset = params.lut_asset_id;
        let (lut, authored_space) = library
            .and_then(|library| library.get_with_space(asset))
            .ok_or_else(|| {
                MediaError::Backend(format!(
                    "missing_lut_asset: {} node {} references LUT asset {}, which is not in the \
                 verified LUT library; restore or relink the asset before rendering",
                    kind.effect_name(),
                    effect.id.0,
                    asset.0
                ))
            })?;
        spaces[slots.len()] = authored_space;
        slots.push(LutAtlasSlot {
            z_origin,
            lut: Arc::clone(lut),
        });
        z_origin = z_origin.saturating_add(lut.size);
    }
    Ok(ManagedLutSlots { slots, spaces })
}

/// One managed colour node resolved to the words the shader reads.
struct GradeNodeRecord {
    hdr_lut: bool,
    kind: ColorNodeKind,
    /// `v0 .. v11` of the node record. Primary uses `v0..v9` exactly as CC1
    /// wrote them; wheels use `v0..v2` slope, `v3..v5` offset, `v6..v8` power;
    /// curves leave the whole block zero and carry a payload instead.
    ///
    /// CC5 3.1: `v11` is overwritten with the matte payload word offset by the
    /// serializer, so no kind may use it for a value.
    values: [f32; GRADE_NODE_VALUE_WORDS],
    /// The `4 * 49` curve payload words, empty for every other kind.
    payload: Vec<f32>,
    /// CC5 3.1: the 64-word matte block, `None` for a node whose matte is
    /// inactive.  An inactive matte writes no block at all and leaves `v11`
    /// zero, which is what makes a pre-CC5 project render bit-identically.
    matte: Option<[f32; MATTE_BLOCK_WORDS]>,
}

/// CC5 3.1: build one node's 64-word matte block.
///
/// Every stored integer is converted here, once, so the shader consumes plain
/// floats and never re-derives a unit.  `cosT` / `sinT` are solved in `f64`
/// and rounded once to `f32`, so the CPU reference and the shader consume
/// *identical* constants rather than two independently rounded rotations
/// (CC5 2.3).
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn matte_block_words(matte: &MatteParams, raster_aspect: f32) -> [f32; MATTE_BLOCK_WORDS] {
    let basis_points = |value: i64| (value as f64 / 10_000.0) as f32;
    // Hundredths of a degree to degrees.
    let centidegrees = |value: i64| (value as f64 / 100.0) as f32;

    let mut words = [0.0_f32; MATTE_BLOCK_WORDS];
    words[0] = matte.window_count as f32;
    words[1] = if matte.intersects() { 1.0 } else { 0.0 };
    words[2] = if matte.qualifier.is_enabled() {
        1.0
    } else {
        0.0
    };
    words[3] = if matte.is_inverted() { 1.0 } else { 0.0 };
    words[4] = matte.mix();
    words[5] = raster_aspect;
    words[6] = centidegrees(matte.qualifier.hue_center_cd);
    words[7] = centidegrees(matte.qualifier.hue_width_cd);
    words[8] = centidegrees(matte.qualifier.hue_softness_cd);
    words[9] = basis_points(matte.qualifier.sat_low_bp);
    words[10] = basis_points(matte.qualifier.sat_high_bp);
    words[11] = basis_points(matte.qualifier.sat_softness_bp);
    words[12] = basis_points(matte.qualifier.luma_low_bp);
    words[13] = basis_points(matte.qualifier.luma_high_bp);
    words[14] = basis_points(matte.qualifier.luma_softness_bp);
    // word 15 stays the reserved 0.0.
    for (index, window) in matte.active_windows().enumerate() {
        let base = MATTE_WINDOW_BASE_WORD + index * MATTE_WINDOW_WORDS;
        let theta = (window.rotation_cd as f64 / 100.0).to_radians();
        words[base] = window.shape_token as f32;
        words[base + 1] = basis_points(window.center_x_bp);
        words[base + 2] = basis_points(window.center_y_bp);
        words[base + 3] = basis_points(window.half_width_bp);
        words[base + 4] = basis_points(window.half_height_bp);
        words[base + 5] = theta.cos() as f32;
        words[base + 6] = theta.sin() as f32;
        words[base + 7] = basis_points(window.feather_bp);
        words[base + 8] = if window.is_inverted() { 1.0 } else { 0.0 };
    }
    words
}

/// Serialize the ordered managed colour-node stack into one storage buffer
/// (CC3 3.2).
///
/// Nodes are never collapsed, reordered, or merged: the order in the
/// document's effect vector is the execution order in the shader. Inactive
/// nodes — bypassed or neutral — are not written at all (CC3 3.3), which is
/// what makes the identity gate bit-identical rather than tolerance-bounded.
/// A single zeroed node record keeps the storage binding valid when the stack
/// resolves to nothing.
///
/// The layout, little-endian throughout:
///
/// ```text
/// byte 0    header: [active_count, payload_word_offset, abi_version, 0] as u32
/// byte 16   words[0]: node record 0, then record 1, ... stride 64 bytes
///           record = [kind, payload_word_offset, bypass, hdr_lut, v0 .. v11] as f32
/// byte 16 + 64 * active_count
///           payload region, in node-record order; for one node the curve
///           payload comes first, then its CC5 matte block
///           curve payload = 196 words,
///             slot = [count, x0, y0, m0, ... x15, y15, m15],
///             ordered red, green, blue, master
///           matte block  = 64 words (CC5 3.1), addressed by the record's v11
/// ```
///
/// Every stored word offset is an index into `words` (that is, into the buffer
/// with its 16-byte header removed), because that is what the shader's
/// `curve_eval` consumes directly.
///
/// # Errors
///
/// Returns `too_many_color_nodes` when the layer carries more than
/// [`COLOR_NODE_LIMIT_PER_LAYER`] managed nodes — Core rejects that on the
/// edit path, so this is a defensive gate — and a backend error when a
/// `primary_correction` node cannot be resolved.
///
/// A layer with an active LUT node is rejected here, because no library was
/// supplied and CC4 2.3 forbids rendering a look-free frame in place of a look
/// the project asked for. Callers that can carry looks use
/// [`grade_buffer_bytes_with_luts`].
///
/// Test-only: the production layer path always has a library handle, so this
/// arity exists for the CC1/CC3 fixtures, whose stacks predate LUT nodes.
#[cfg(test)]
pub(crate) fn grade_buffer_bytes(effects: &[Effect]) -> Result<Vec<u8>, MediaError> {
    grade_buffer_bytes_with_luts(effects, None)
}

/// The output raster aspect `a = W / H` the matte block carries (CC5 2.3).
///
/// Host-supplied rather than sniffed from `textureDimensions`, and computed
/// once per render from the resolution the compositor already owns, so the
/// shader and the CPU reference consume the same value.
#[allow(clippy::cast_precision_loss)]
fn raster_aspect_of(resolution: (u32, u32)) -> f32 {
    let (width, height) = resolution;
    if height == 0 {
        return 1.0;
    }
    width as f32 / height as f32
}

/// Serialize the ordered managed colour-node stack, resolving CC4 LUT nodes
/// against the verified library.
///
/// The LUT record (CC4 4.2) carries no payload: `payload_word_offset` stays
/// `0` and the twelve value words are
/// `[slot, mix, encoding, dmin rgb, dmax rgb, S, z_origin, 0]`. `slot` and
/// `z_origin` are assigned by [`managed_lut_slots`], so the buffer and the
/// atlas agree by construction.
///
/// # Errors
///
/// As [`grade_buffer_bytes`], plus `too_many_lut_nodes` and
/// `missing_lut_asset` from [`managed_lut_slots`], and
/// `matte_requires_raster_aspect` when any node carries an active matte:
/// matte serialization needs the raster aspect, so such stacks must go
/// through [`grade_buffer_bytes_with_matte`] / [`grade_buffer_bytes_for`].
#[cfg(test)]
pub(crate) fn grade_buffer_bytes_with_luts(
    effects: &[Effect],
    library: Option<&LutLibrary>,
) -> Result<Vec<u8>, MediaError> {
    if effects.iter().any(|effect| {
        classify_color_node(effect).is_some()
            && color_node_inactive_reason(effect).is_none()
            && MatteParams::from_effect(effect).has_matte()
    }) {
        return Err(MediaError::Backend(
            "matte_requires_raster_aspect: a matte-carrying stack must be serialized through \
             grade_buffer_bytes_for, which supplies the output raster aspect (CC5 3.2)"
                .to_owned(),
        ));
    }
    grade_buffer_bytes_with_matte(effects, library, 1.0, None)
}

/// [`grade_buffer_bytes_with_matte`] with the raster aspect derived from the
/// output resolution the compositor already owns (CC5 3.2).
pub(crate) fn grade_buffer_bytes_for(
    effects: &[Effect],
    library: Option<&LutLibrary>,
    resolution: (u32, u32),
    matte_debug_node: Option<usize>,
) -> Result<Vec<u8>, MediaError> {
    grade_buffer_bytes_with_matte(
        effects,
        library,
        raster_aspect_of(resolution),
        matte_debug_node,
    )
}

fn validate_grade_count(effects: &[Effect]) -> Result<(), MediaError> {
    let managed = managed_color_node_count(effects);
    if managed > COLOR_NODE_LIMIT_PER_LAYER {
        return Err(MediaError::Backend(format!(
            "too_many_color_nodes: layer carries {managed} managed colour nodes, \
             at most {COLOR_NODE_LIMIT_PER_LAYER} are allowed"
        )));
    }
    Ok(())
}

/// The same evaluated order drives both the shader records and proof identities.
fn active_grade_nodes(effects: &[Effect]) -> impl Iterator<Item = (&Effect, ColorNodeKind)> {
    effects.iter().filter_map(|effect| {
        let kind = classify_color_node(effect)?;
        (effect.enabled && color_node_inactive_reason(effect).is_none()).then_some((effect, kind))
    })
}

/// Serialize the ordered managed colour-node stack with CC5 matte blocks.
///
/// `raster_aspect` is `W / H` of the *output* raster and is written into every
/// matte block's word 5; `matte_debug_node` is the zero-based index of an
/// **active** node whose coverage the shader should return instead of colour,
/// stored as `header.w = index + 1` (CC5 3.2). The index is resolved against
/// the records this call actually writes, so an inactive node earlier in the
/// stack shifts it — which is why callers resolve it from the same evaluated
/// effects.
///
/// A node whose matte is inactive (CC5 2.6) gets no block and keeps `v11 = 0`,
/// so the buffer, and therefore the render, is byte-identical to CC4.
///
/// # Errors
///
/// As [`grade_buffer_bytes_with_luts`], plus `matte_debug_node_out_of_range`
/// when the selector names a node this stack did not write.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(crate) fn grade_buffer_bytes_with_matte(
    effects: &[Effect],
    library: Option<&LutLibrary>,
    raster_aspect: f32,
    matte_debug_node: Option<usize>,
) -> Result<Vec<u8>, MediaError> {
    validate_grade_count(effects)?;
    let lut_slots = managed_lut_slots(effects, library)?;
    let mut next_lut_slot = 0_usize;
    let mut records = Vec::new();
    for (effect, kind) in active_grade_nodes(effects) {
        let matte = MatteParams::from_effect(effect);
        let matte_block = matte
            .has_matte()
            .then(|| matte_block_words(&matte, raster_aspect));
        records.push(match kind {
            ColorNodeKind::Primary => GradeNodeRecord {
                hdr_lut: false,
                kind,
                values: primary_node_values(effect)?,
                payload: Vec::new(),
                matte: matte_block,
            },
            ColorNodeKind::Wheels => GradeNodeRecord {
                hdr_lut: false,
                kind,
                values: wheels_node_values(&ColorWheelsParams::from_effect(effect)),
                payload: Vec::new(),
                matte: matte_block,
            },
            ColorNodeKind::Curves => GradeNodeRecord {
                hdr_lut: false,
                kind,
                values: [0.0; GRADE_NODE_VALUE_WORDS],
                payload: curve_payload_words(&ResolvedCurves::from_effect(effect)),
                matte: matte_block,
            },
            ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => {
                let slot_index = next_lut_slot;
                next_lut_slot += 1;
                let slot = lut_slots.slots.get(slot_index).ok_or_else(|| {
                    MediaError::Backend(
                        "LUT slot assignment disagreed with the node record order".to_owned(),
                    )
                })?;
                GradeNodeRecord {
                    hdr_lut: lut_slots.spaces[slot_index] == WorkingSpace::Hdr2020,
                    kind,
                    values: lut_node_values(&LutNodeParams::from_effect(effect), slot_index, slot),
                    payload: Vec::new(),
                    matte: matte_block,
                }
            }
        });
    }

    let count = records.len();
    if let Some(node) = matte_debug_node
        && node >= count
    {
        return Err(MediaError::Backend(format!(
            "matte_debug_node_out_of_range: active node {node} was requested, \
             the layer wrote {count} active colour nodes"
        )));
    }
    let payload_word_offset = count.saturating_mul(GRADE_NODE_WORDS);
    let record_words = count.max(1).saturating_mul(GRADE_NODE_WORDS);
    let payload_words: usize = records
        .iter()
        .map(|record| {
            record.payload.len()
                + if record.matte.is_some() {
                    MATTE_BLOCK_WORDS
                } else {
                    0
                }
        })
        .sum();
    let mut words = vec![0.0_f32; record_words.saturating_add(payload_words)];
    let mut next_payload = payload_word_offset;
    for (index, record) in records.iter().enumerate() {
        let base = index * GRADE_NODE_WORDS;
        words[base] = record.kind.storage_buffer_tag() as f32;
        words[base + 1] = if record.payload.is_empty() {
            0.0
        } else {
            next_payload as f32
        };
        words[base + 2] = 0.0;
        words[base + 3] = f32::from(record.hdr_lut);
        let values = base + GRADE_NODE_VALUE_OFFSET;
        words[values..values + GRADE_NODE_VALUE_WORDS].copy_from_slice(&record.values);
        if !record.payload.is_empty() {
            let end = next_payload.saturating_add(record.payload.len());
            words[next_payload..end].copy_from_slice(&record.payload);
            next_payload = end;
        }
        if let Some(block) = record.matte.as_ref() {
            let end = next_payload.saturating_add(MATTE_BLOCK_WORDS);
            words[next_payload..end].copy_from_slice(block);
            words[base + GRADE_NODE_MATTE_OFFSET_WORD] = next_payload as f32;
            next_payload = end;
        }
    }

    let mut bytes = Vec::with_capacity(GRADE_HEADER_BYTES + words.len() * 4);
    let header = [
        u32::try_from(count).unwrap_or(u32::MAX),
        u32::try_from(payload_word_offset).unwrap_or(u32::MAX),
        GRADE_ABI_VERSION,
        matte_debug_node.map_or(0, |node| u32::try_from(node + 1).unwrap_or(u32::MAX)),
    ];
    for value in header {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    debug_assert!(
        bytes.len() <= GRADE_BUFFER_WORST_CASE_BYTES,
        "grade buffer exceeded the CC3 worst case"
    );
    Ok(bytes)
}

/// CC4 4.2 LUT node values, `v0 .. v11`.
///
/// The domain and edge length come from the *verified bytes* the library
/// admitted, never from the document's informational mirrors (CC4 2.1), so a
/// hand-edited record can never change what is rendered.
#[allow(clippy::cast_precision_loss)]
fn lut_node_values(
    params: &LutNodeParams,
    slot_index: usize,
    slot: &LutAtlasSlot,
) -> [f32; GRADE_NODE_VALUE_WORDS] {
    let lut = &slot.lut;
    [
        // `slot_index <= 3` and `z_origin <= 4 * 65`, both exact in f32.
        slot_index as f32,
        params.mix(),
        params.input_encoding_token as f32,
        lut.domain_min[0],
        lut.domain_min[1],
        lut.domain_min[2],
        lut.domain_max[0],
        lut.domain_max[1],
        lut.domain_max[2],
        lut.size as f32,
        slot.z_origin as f32,
        0.0,
    ]
}

/// CC1 primary values, `v0 .. v9`, byte-identical to the pre-CC3 serializer.
#[allow(clippy::cast_precision_loss)]
fn primary_node_values(effect: &Effect) -> Result<[f32; GRADE_NODE_VALUE_WORDS], MediaError> {
    let correction = PrimaryCorrection::from_effect(effect).map_err(|error| {
        MediaError::Backend(format!("managed primary correction failed: {error}"))
    })?;
    Ok([
        correction.exposure_milli_stops as f32 / 1_000.0,
        correction.temperature_percent as f32 / 100.0,
        correction.tint_percent as f32 / 100.0,
        correction.contrast_percent as f32 / 100.0,
        correction.contrast_pivot_basis_points as f32 / 10_000.0,
        correction.blacks_percent as f32 / 100.0,
        correction.shadows_percent as f32 / 100.0,
        correction.highlights_percent as f32 / 100.0,
        correction.whites_percent as f32 / 100.0,
        correction.saturation_percent as f32 / 100.0,
        0.0,
        0.0,
    ])
}

/// CC3 2.2 slope/offset/power, resolved per channel:
/// `slope = (gain_c / 1000) * (gain_master / 1000)`,
/// `offset = (lift_c + lift_master) / 10000`,
/// `power = (gamma_c / 1000) * (gamma_master / 1000)`.
///
/// Master composes multiplicatively for gain and power — exponents compose by
/// multiplication, so `(x^a)^b = x^(a*b)` is exact — and additively for lift.
#[allow(clippy::cast_precision_loss)]
fn wheels_node_values(params: &ColorWheelsParams) -> [f32; GRADE_NODE_VALUE_WORDS] {
    let master_gain = params.gain_thousandths.master as f32 / 1_000.0;
    let master_gamma = params.gamma_thousandths.master as f32 / 1_000.0;
    let master_lift = params.lift_basis_points.master;
    let mut values = [0.0; GRADE_NODE_VALUE_WORDS];
    for (index, channel) in [
        ColorWheelChannel::Red,
        ColorWheelChannel::Green,
        ColorWheelChannel::Blue,
    ]
    .into_iter()
    .enumerate()
    {
        values[index] = params.gain_thousandths.channel(channel) as f32 / 1_000.0 * master_gain;
        values[index + 3] =
            (params.lift_basis_points.channel(channel) + master_lift) as f32 / 10_000.0;
        values[index + 6] =
            params.gamma_thousandths.channel(channel) as f32 / 1_000.0 * master_gamma;
    }
    values
}

/// The four `[count, x, y, m ...]` slots of a curve node, ordered red, green,
/// blue, master (CC3 3.2). Unused point slots stay zero.
fn curve_payload_words(curves: &ResolvedCurves) -> Vec<f32> {
    let mut payload = Vec::with_capacity(GRADE_CURVE_PAYLOAD_WORDS);
    for channel in [
        ColorCurveChannel::Red,
        ColorCurveChannel::Green,
        ColorCurveChannel::Blue,
        ColorCurveChannel::Master,
    ] {
        payload.extend_from_slice(&curve_slot_words(curves.curve(channel)));
    }
    payload
}

/// One curve slot: the point count, then `x`, `y`, and the host-solved tangent
/// of each point, in `grade709` units.
#[allow(clippy::cast_precision_loss)]
fn curve_slot_words(points: &CurvePoints) -> [f32; GRADE_CURVE_SLOT_WORDS] {
    let mut slot = [0.0; GRADE_CURVE_SLOT_WORDS];
    let xs = points
        .points
        .iter()
        .map(|(x, _)| *x as f32 / CURVE_BASIS_POINT_SCALE)
        .collect::<Vec<_>>();
    let ys = points
        .points
        .iter()
        .map(|(_, y)| *y as f32 / CURVE_BASIS_POINT_SCALE)
        .collect::<Vec<_>>();
    let tangents = fritsch_carlson_tangents(&xs, &ys);
    slot[0] = xs.len() as f32;
    for (index, ((x, y), tangent)) in xs.iter().zip(&ys).zip(&tangents).enumerate() {
        let base = 1 + index * 3;
        slot[base] = *x;
        slot[base + 1] = *y;
        slot[base + 2] = *tangent;
    }
    slot
}

/// Solve monotone cubic Hermite tangents with Fritsch-Carlson limiting
/// (CC3 2.3 steps 1-3), on the host, once per curve.
///
/// The forward, in-place ordering of the limiting pass is part of the
/// contract: a different visitation order produces different tangents for some
/// inputs, because step `i` reads the `m[i]` that step `i - 1` may have
/// rewritten. The arithmetic is f32 for the same reason the shader's is —
/// the buffer stores f32 and the fixture gate compares the two.
///
/// This is production code. The CPU reference in `color_pipeline.rs`
/// implements the same written algorithm independently and must not call this
/// function, so parity fixtures compare two implementations of the contract
/// rather than one implementation with itself.
fn fritsch_carlson_tangents(xs: &[f32], ys: &[f32]) -> Vec<f32> {
    let count = xs.len().min(ys.len());
    if count < 2 {
        return vec![0.0; count];
    }
    // Core guarantees strictly increasing `x` (CC3 3.4), so the span is always positive in production.
    let deltas = (0..count - 1)
        .map(|index| {
            let span = xs[index + 1] - xs[index];
            if span > 0.0 {
                (ys[index + 1] - ys[index]) / span
            } else {
                0.0
            }
        })
        .collect::<Vec<_>>();
    let mut tangents = Vec::with_capacity(count);
    tangents.push(deltas[0]);
    for index in 1..count - 1 {
        #[allow(clippy::manual_midpoint)]
        tangents.push((deltas[index - 1] + deltas[index]) / 2.0);
    }
    tangents.push(deltas[count - 2]);
    for index in 0..count - 1 {
        let delta = deltas[index];
        if delta == 0.0 {
            tangents[index] = 0.0;
            tangents[index + 1] = 0.0;
            continue;
        }
        let a = tangents[index] / delta;
        let b = tangents[index + 1] / delta;
        if a < 0.0 {
            tangents[index] = 0.0;
        }
        if b < 0.0 {
            tangents[index + 1] = 0.0;
        }
        if a >= 0.0 && b >= 0.0 && a * a + b * b > 9.0 {
            let tau = 3.0 / (a * a + b * b).sqrt();
            tangents[index] = tau * a * delta;
            tangents[index + 1] = tau * b * delta;
        }
    }
    tangents
}

/// Report whether a layer needs the display-coded legacy compatibility branch.
///
/// `chroma_key` is deliberately absent: CC1 2.2.4 makes alpha and keying
/// independent of colour correction, and the legacy branch clamps RGB to
/// 0..1, which 2.2.5 forbids for a colour stage. Keying has its own shader
/// branch that never encodes, clamps, or decodes the colour that continues
/// down the pipeline.
///
/// Does this layer need the shader's legacy display-coded branch?
///
/// Both compatibility stages run there: the historical display-coded controls
/// and the post-primary LUTs. Core owns the classification, so the routing
/// here cannot drift from what QA, delivery conformance, and the inspector
/// report about the same effect.
fn legacy_stage_active(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| {
        // MO1 R4: a disabled effect is absent — it must not light the stage.
        effect.enabled && kinewright_core::effect_compatibility_stage(&effect.name).is_some()
    })
}

pub(crate) fn params_for(effects: &[Effect], transition: TransitionRenderParams) -> LayerParams {
    params_for_at(effects, transition, None)
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub(crate) fn params_for_at(
    effects: &[Effect],
    transition: TransitionRenderParams,
    local: Option<kinewright_core::TimeCode>,
) -> LayerParams {
    let mut params = LayerParams {
        opacity: transition.alpha.clamp(0.0, 1.0),
        fade_mix: transition.fade_mix.clamp(0.0, 1.0),
        fade_white: transition.fade_white.clamp(0.0, 1.0),
        ..Default::default()
    };
    for effect in effects {
        // MO1 R4: callers pass keyframe-evaluated effects, whose `enabled`
        // is the resolved flag (`Effect::evaluated_at` snapshots it), so a
        // static-flag test is the whole skip. `evaluated_effects` filters
        // first; direct compositor callers can also supply disabled effects.
        if !local.map_or(effect.enabled, |at| effect.is_enabled_at(at)) {
            continue;
        }
        let Some(descriptor) = effect_descriptor(&effect.name) else {
            continue;
        };
        if effect.name == "corner_pin" {
            let points = match local {
                Some(at) => kinewright_core::corner_pin(&effect.evaluated_at(at)),
                None => kinewright_core::corner_pin(effect),
            };
            params.pin = if points == kinewright_core::PIN_IDENTITY {
                [[0.; 3]; 3]
            } else {
                kinewright_core::pin_matrix(points).unwrap_or([[0.; 3], [0.; 3], [0., 0., 1.]])
            };
            continue;
        }
        for parameter in descriptor.parameters {
            let keyed = local.and_then(|at| effect.keyframes.get(parameter.name)?.value_at(at));
            let value = keyed.map_or_else(|| parameter_value(effect, parameter), |v| v as f32);
            match parameter.uniform {
                EffectUniform::Brightness => params.brightness += value / 100.0,
                EffectUniform::Contrast => params.contrast *= 1.0 + value / 100.0,
                EffectUniform::Saturation => params.saturation *= 1.0 + value / 100.0,
                EffectUniform::Opacity => params.opacity *= value / 100.0,
                // MO1 R2: the master multiplies both effective axes (and the
                // legacy `scale` word, which the shader no longer reads).
                EffectUniform::Scale => {
                    params.scale *= value / 100.0;
                    params.scale_x *= value / 100.0;
                    params.scale_y *= value / 100.0;
                }
                EffectUniform::OffsetX => params.offset_x += value / 50.0,
                EffectUniform::OffsetY => params.offset_y += value / 50.0,
                // MO1 R2: per-axis scales multiply their axis; the shared
                // fine multiplies both; basis-point offsets add at 1/5000
                // NDC per unit (100 bp = 1% = the coarse 1/50 arm).
                EffectUniform::ScaleX => params.scale_x *= value / 100.0,
                EffectUniform::ScaleY => params.scale_y *= value / 100.0,
                EffectUniform::ScaleFine => {
                    params.scale_x *= value / 10_000.0;
                    params.scale_y *= value / 10_000.0;
                }
                EffectUniform::OffsetXBasisPoints => params.offset_x += value / 5000.0,
                EffectUniform::OffsetYBasisPoints => params.offset_y += value / 5000.0,
                // MO1 R2: centidegrees → radians (36000 = one full turn);
                // rotations from stacked effects add. Anchors are positions:
                // last wins, like the other position uniforms.
                EffectUniform::Rotation => {
                    params.rotation += value * std::f32::consts::PI / 18_000.0;
                }
                EffectUniform::AnchorX => params.anchor_x = value / 10_000.0,
                EffectUniform::AnchorY => params.anchor_y = value / 10_000.0,
                EffectUniform::CropLeft => params.crop_left += value / 100.0,
                EffectUniform::CropRight => params.crop_right += value / 100.0,
                EffectUniform::CropTop => params.crop_top += value / 100.0,
                EffectUniform::CropBottom => params.crop_bottom += value / 100.0,
                EffectUniform::ReframeAspect => params.reframe_aspect = value / 10_000.0,
                EffectUniform::ReframeFocusX => params.reframe_focus_x = value / 100.0,
                EffectUniform::ReframeFocusY => params.reframe_focus_y = value / 100.0,
                EffectUniform::ReframeFocusXBasisPoints => {
                    if keyed.is_some() || effect.parameters.contains_key(parameter.name) {
                        params.reframe_focus_x = value / 10_000.0;
                    }
                }
                EffectUniform::ReframeFocusYBasisPoints => {
                    if keyed.is_some() || effect.parameters.contains_key(parameter.name) {
                        params.reframe_focus_y = value / 10_000.0;
                    }
                }
                EffectUniform::PrimaryExposure
                | EffectUniform::PrimaryTemperature
                | EffectUniform::PrimaryTint
                | EffectUniform::PrimaryContrast
                | EffectUniform::PrimaryPivot
                | EffectUniform::Blacks
                | EffectUniform::Shadows
                | EffectUniform::Highlights
                | EffectUniform::Whites
                | EffectUniform::PrimarySaturation
                | EffectUniform::AudioGain
                | EffectUniform::EqLowGain
                | EffectUniform::EqMidGain
                | EffectUniform::EqHighGain
                | EffectUniform::CompressorThreshold
                | EffectUniform::CompressorRatio
                | EffectUniform::CompressorAttack
                | EffectUniform::CompressorRelease
                | EffectUniform::CompressorMakeup
                | EffectUniform::LimiterCeiling
                | EffectUniform::DuckThreshold
                | EffectUniform::DuckReduction
                | EffectUniform::DuckAttack
                | EffectUniform::DuckRelease
                | EffectUniform::AudioBypass
                | EffectUniform::CompressorKnee
                | EffectUniform::CompressorDetector
                | EffectUniform::CompressorRmsWindow
                | EffectUniform::CompressorLookahead
                | EffectUniform::ParametricEqHighPassHertz
                | EffectUniform::ParametricEqLowShelfHertz
                | EffectUniform::ParametricEqLowShelfGain
                | EffectUniform::ParametricEqBand1Hertz
                | EffectUniform::ParametricEqBand1Gain
                | EffectUniform::ParametricEqBand1Q
                | EffectUniform::ParametricEqBand2Hertz
                | EffectUniform::ParametricEqBand2Gain
                | EffectUniform::ParametricEqBand2Q
                | EffectUniform::ParametricEqBand3Hertz
                | EffectUniform::ParametricEqBand3Gain
                | EffectUniform::ParametricEqBand3Q
                | EffectUniform::ParametricEqBand4Hertz
                | EffectUniform::ParametricEqBand4Gain
                | EffectUniform::ParametricEqBand4Q
                | EffectUniform::ParametricEqHighShelfHertz
                | EffectUniform::ParametricEqHighShelfGain
                | EffectUniform::ParametricEqOutputGain
                | EffectUniform::GateThreshold
                | EffectUniform::GateRatio
                | EffectUniform::GateRange
                | EffectUniform::GateAttack
                | EffectUniform::GateHold
                | EffectUniform::GateRelease
                | EffectUniform::TruePeakCeiling
                | EffectUniform::TruePeakLookahead
                | EffectUniform::TruePeakRelease
                | EffectUniform::TruePeakDetector
                | EffectUniform::DenoiseReduction
                | EffectUniform::DenoiseFloorOffset
                | EffectUniform::DenoiseSmoothing
                | EffectUniform::DenoiseLookahead
                | EffectUniform::DenoiseProfileBand
                | EffectUniform::HumFundamental
                | EffectUniform::HumHarmonicCount
                | EffectUniform::HumDepth
                | EffectUniform::HumNotchQ
                | EffectUniform::DeclickMaxClick
                | EffectUniform::DeclickThreshold
                | EffectUniform::DeclickLookahead
                | EffectUniform::ColorNode
                // `ShapeParams` carries a shape's look.
                | EffectUniform::Shape
                | EffectUniform::Particles
                | EffectUniform::Model
                | EffectUniform::CornerPin
                | EffectUniform::MaskWindow
                | EffectUniform::PictureEffect => {}
                EffectUniform::LutPreset => params.lut_preset = value,
                EffectUniform::LutIntensity => params.lut_intensity = value / 100.0,
                EffectUniform::ExternalLutIntensity => {
                    params.external_lut_intensity = value / 100.0;
                }
                EffectUniform::MaskShape => params.mask_shape = value,
                EffectUniform::MaskCenterX => params.mask_center_x = value / 100.0,
                EffectUniform::MaskCenterY => params.mask_center_y = value / 100.0,
                EffectUniform::MaskWidth => params.mask_width = value / 100.0,
                EffectUniform::MaskHeight => params.mask_height = value / 100.0,
                EffectUniform::MaskFeather => params.mask_feather = value / 100.0,
                EffectUniform::MaskInvert => params.mask_invert = value,
                EffectUniform::KeyRed => params.key_red = value / 255.0,
                EffectUniform::KeyGreen => params.key_green = value / 255.0,
                EffectUniform::KeyBlue => params.key_blue = value / 255.0,
                EffectUniform::KeyThreshold => params.key_threshold = value / 100.0,
                EffectUniform::KeySoftness => params.key_softness = value / 200.0,
                EffectUniform::KeySpill => params.key_spill = value / 100.0,
                EffectUniform::KeyMethod => params.key_method = value,
                EffectUniform::KeyScreenRemoval => params.key_screen_removal = value / 100.0,
                EffectUniform::KeyScreenSoftness => params.key_screen_softness = value / 100.0,
                EffectUniform::KeyScreenSpill => params.key_screen_spill = value / 100.0,
                EffectUniform::KeyScreenBalance => params.key_screen_balance = value / 100.0,
            }
        }
    }
    params.crop_left = params.crop_left.clamp(0.0, 0.45);
    params.crop_right = params.crop_right.clamp(0.0, 0.45);
    params.crop_top = params.crop_top.clamp(0.0, 0.45);
    params.crop_bottom = params.crop_bottom.clamp(0.0, 0.45);
    params.reframe_focus_x = params.reframe_focus_x.clamp(0.0, 1.0);
    params.reframe_focus_y = params.reframe_focus_y.clamp(0.0, 1.0);
    params.lut_intensity = params.lut_intensity.clamp(0.0, 1.0);
    params.external_lut_intensity = params.external_lut_intensity.clamp(0.0, 1.0);
    params.mask_center_x = params.mask_center_x.clamp(0.0, 1.0);
    params.mask_center_y = params.mask_center_y.clamp(0.0, 1.0);
    params.mask_width = params.mask_width.clamp(0.01, 2.0);
    params.mask_height = params.mask_height.clamp(0.01, 2.0);
    params.mask_feather = params.mask_feather.clamp(0.0, 1.0);
    // MO2 R20/R21: the entering offset is a screen fraction (y down), which
    // is two NDC units per raster; coverage keeps one side of the edge.
    if let Some(carrier) = transition.carrier {
        // The layer enters across the screen, however its parents turn it.
        params.carrier = carrier.shifted(transition.offset).rows;
        params.carrier_on = 1.0;
    } else {
        params.offset_x += 2.0 * transition.offset[0];
        params.offset_y += 2.0 * transition.offset[1];
    }
    if let Some(coverage) = transition.coverage {
        params.coverage_on = if coverage.below_edge { 1.0 } else { 2.0 };
        params.coverage_edge = coverage.edge;
        params.coverage_axis = f32::from(u8::from(coverage.axis == TransitionAxis::Vertical));
    }
    params
}

fn external_lut_params(params: &mut LayerParams, binding: &LayerLutBinding) {
    let cube_lut = &binding.legacy_lut;
    params.external_lut_enabled = if binding.legacy_enabled { 1.0 } else { 0.0 };
    params.external_domain_min_r = cube_lut.domain_min[0];
    params.external_domain_min_g = cube_lut.domain_min[1];
    params.external_domain_min_b = cube_lut.domain_min[2];
    params.external_domain_max_r = cube_lut.domain_max[0];
    params.external_domain_max_g = cube_lut.domain_max[1];
    params.external_domain_max_b = cube_lut.domain_max[2];
    #[allow(clippy::cast_precision_loss)]
    {
        params.external_lut_z_origin = binding.legacy_z_origin as f32;
        params.external_lut_size = cube_lut.size as f32;
    }
}

/// MO2 R21 (ME8): move the coverage edge from a screen fraction to output
/// pixels, rounded up to the next pixel centre, so both lanes compare the
/// exact centre `i + 0.5` and keep `< edge` exactly when `(i + 0.5) / n <
/// edge`. Fragment positions are exact pixel centres; an interpolated NDC
/// is not.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn pixel_coverage_edge(params: &mut LayerParams, width: u32, height: u32) {
    if params.coverage_on != 0.0 {
        let n = if params.coverage_axis > 0.5 {
            height
        } else {
            width
        };
        let edge = f64::from(params.coverage_edge) * f64::from(n);
        params.coverage_edge = ((edge - 0.5).ceil() + 0.5) as f32;
    }
}

#[allow(clippy::cast_precision_loss)]
fn parameter_value(effect: &Effect, descriptor: &EffectParameterDescriptor) -> f32 {
    match effect.parameters.get(descriptor.name) {
        Some(ParamValue::Integer(value)) => *value as f32,
        _ => descriptor.neutral as f32,
    }
}

#[cfg(test)]
#[path = "screen_key_twin.rs"]
pub(crate) mod screen_key_twin;
#[cfg(test)]
#[path = "mo2_twin.rs"]
pub(crate) mod twin;

#[cfg(test)]
#[path = "picture_twin.rs"]
pub(crate) mod picture_twin;

#[cfg(test)]
mod tests {
    mod cc8;

    use std::collections::BTreeMap;

    use std::fmt::Write as _;

    use kinewright_core::{
        EFFECT_DESCRIPTORS, EffectId, LUT_NODE_LIMIT_PER_LAYER, LutAssetId, LutAvailabilityKind,
        ParamValue, Title,
    };

    use super::*;
    use crate::{
        cc1_fixtures::LINEAR_CPU_GPU_MAX, gpu_test_support::fixture_gpu_or_skip,
        lut::MAX_CUBE_SIZE, lut_store::LutStore, test_support::TempDirectory,
    };

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> FrameTexture {
        FrameTexture {
            width,
            height,
            rgba: Arc::new(
                std::iter::repeat_n(rgba, usize::try_from(width * height).unwrap())
                    .flatten()
                    .collect(),
            ),
        }
    }

    /// Prefer the deterministic software fallback adapter (WARP on CI); use a
    /// real adapter when the operator opts in (developer machines). The pixel
    /// assertions carry tolerances, so hardware adapters remain valid test
    /// targets. Missing every adapter fails loudly unless skipping was
    /// explicitly permitted; see [`fixture_gpu_or_skip`].
    fn fallback() -> Option<Compositor> {
        Some(Compositor::new(fixture_gpu_or_skip()?))
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn compositor_limit_contract_requires_its_fragment_storage_buffer() {
        let limits = compositor_required_limits(wgpu::Limits::downlevel_webgl2_defaults());
        assert_eq!(
            limits.max_storage_buffers_per_shader_stage,
            COMPOSITOR_REQUIRED_STORAGE_BUFFERS_PER_SHADER_STAGE
        );
        // MO2 R14: the grade buffer plus the per-layer validity flags.
        assert_eq!(COMPOSITOR_REQUIRED_STORAGE_BUFFERS_PER_SHADER_STAGE, 2);
        assert_eq!(
            limits.max_storage_buffer_binding_size,
            COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE
        );
        assert_eq!(COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE, 32_768);

        assert_eq!(COMPOSITOR_LUT_SLOTS_PER_LAYER, LUT_NODE_LIMIT_PER_LAYER);
        assert_eq!(COMPOSITOR_LEGACY_LUT_SLOT, COMPOSITOR_LUT_SLOTS_PER_LAYER);
        assert_eq!(
            COMPOSITOR_LUT_ATLAS_SLOTS,
            COMPOSITOR_LUT_SLOTS_PER_LAYER + 1
        );
        assert_eq!(COMPOSITOR_LUT_ATLAS_SLOTS, 5);
        let worst_case_depth = COMPOSITOR_LUT_ATLAS_SLOTS as u32 * MAX_CUBE_SIZE;
        assert_eq!(worst_case_depth, 325);
        assert!(worst_case_depth <= COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D);
        assert_eq!(COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D, 512);
        assert!(
            wgpu::Limits::downlevel_webgl2_defaults().max_texture_dimension_3d < worst_case_depth
        );
        assert!(wgpu::Limits::downlevel_defaults().max_texture_dimension_3d < worst_case_depth);
        assert_eq!(
            limits.max_texture_dimension_3d,
            COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D
        );
        assert!(
            wgpu::Limits::default().max_texture_dimension_3d
                >= COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D
        );
        assert_eq!(GRADE_ABI_VERSION, 3);
    }

    #[test]
    fn every_color_node_kind_has_a_shader_branch() {
        // CC4 4.2: `apply_color_nodes` treats an unrecognized kind as the identity
        for kind in ColorNodeKind::ALL {
            let tag = kind.storage_buffer_tag();
            assert!(
                COMPOSITOR_SHADER_SOURCE.contains(&format!("kind == {tag}u")),
                "compositor.wgsl has no dispatch for {kind:?} (storage tag {tag})"
            );
        }
        // Tags 1..=5 are exactly the tags in use; nothing else is dispatched.
        let tags = ColorNodeKind::ALL.map(ColorNodeKind::storage_buffer_tag);
        assert_eq!(tags.len(), 5);
        for tag in 1..=5_u32 {
            assert!(tags.contains(&tag), "storage tag {tag} is unassigned");
        }
        assert!(!COMPOSITOR_SHADER_SOURCE.contains("kind == 6u"));
        assert!(!COMPOSITOR_SHADER_SOURCE.contains("textureSample(lut_texture"));
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    #[allow(clippy::float_cmp)]
    fn grade_buffer_worst_case_fits_the_negotiated_binding_size() {
        assert_eq!(16 + 16 * 64 + 16 * (4 * 49 * 4) + 16 * (64 * 4), 17_680);
        assert_eq!(GRADE_BUFFER_WORST_CASE_BYTES, 17_680);
        assert_eq!(MATTE_BLOCK_WORDS, 64);
        assert_eq!(MATTE_WINDOW_WORDS, 12);
        assert_eq!(MATTE_WINDOW_BASE_WORD, 16);
        assert!(
            GRADE_BUFFER_WORST_CASE_BYTES as u64 <= COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE
        );
        let matte_free = (0..COLOR_NODE_LIMIT_PER_LAYER)
            .map(|index| {
                curves(
                    index as u64 + 1,
                    "master",
                    &[(0, 0), (5_000, 6_000), (10_000, 10_000)],
                )
            })
            .collect::<Vec<_>>();
        let matte_free_bytes =
            grade_buffer_bytes(&matte_free).expect("sixteen curve nodes fit the buffer");
        assert_eq!(matte_free_bytes.len(), 13_584);

        let stack = matte_free
            .iter()
            .cloned()
            .map(|effect| with_matte(effect, &[("matte_window_count", 1)]))
            .collect::<Vec<_>>();
        let bytes = grade_buffer_bytes_for(&stack, None, (64, 36), None)
            .expect("sixteen curve-plus-matte nodes fit the buffer");
        assert_eq!(bytes.len(), GRADE_BUFFER_WORST_CASE_BYTES);
        assert_eq!(grade_header(&bytes, 0), 16);
        assert_eq!(grade_header(&bytes, 1), 256);
        assert_eq!(grade_header(&bytes, 2), 3);
        assert_eq!(grade_header(&bytes, 3), 0);
        let mut regions: Vec<(usize, usize)> = Vec::new();
        for index in 0..COLOR_NODE_LIMIT_PER_LAYER {
            let base = index * GRADE_NODE_WORDS;
            assert!((grade_word(&bytes, base) - 3.0).abs() < 1e-6);
            let expected_payload = 256 + index * (GRADE_CURVE_PAYLOAD_WORDS + MATTE_BLOCK_WORDS);
            let payload = grade_word(&bytes, base + 1);
            let matte = grade_word(&bytes, base + GRADE_NODE_MATTE_OFFSET_WORD);
            assert!(
                (payload - expected_payload as f32).abs() < 1e-6,
                "node {index} payload offset"
            );
            assert!(
                (matte - (expected_payload + GRADE_CURVE_PAYLOAD_WORDS) as f32).abs() < 1e-6,
                "node {index} matte offset"
            );
            regions.push((
                expected_payload,
                expected_payload + GRADE_CURVE_PAYLOAD_WORDS,
            ));
            regions.push((
                expected_payload + GRADE_CURVE_PAYLOAD_WORDS,
                expected_payload + GRADE_CURVE_PAYLOAD_WORDS + MATTE_BLOCK_WORDS,
            ));
        }
        regions.sort_unstable();
        for pair in regions.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "payload regions overlap: {pair:?}");
        }
        let (_, last_end) = *regions.last().expect("sixteen nodes wrote regions");
        assert_eq!(
            GRADE_HEADER_BYTES + last_end * 4,
            GRADE_BUFFER_WORST_CASE_BYTES
        );
    }

    #[test]
    fn grade_buffer_rejects_more_than_sixteen_managed_nodes() {
        let stack = (0..=COLOR_NODE_LIMIT_PER_LAYER)
            .map(|index| {
                effect_with(
                    index as u64 + 1,
                    "primary_correction",
                    &[("exposure_milli_stops", 100)],
                )
            })
            .collect::<Vec<_>>();
        let error = grade_buffer_bytes(&stack).expect_err("seventeen nodes are rejected");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("too_many_color_nodes:"),
            "unexpected message: {message}"
        );
        assert!(message.contains("17"), "unexpected message: {message}");
        assert!(message.contains("16"), "unexpected message: {message}");
        let mut bypassed = stack.clone();
        for effect in &mut bypassed {
            effect.name = "color_wheels".to_owned();
            effect.parameters.clear();
            effect
                .parameters
                .insert("bypass".to_owned(), ParamValue::Integer(1));
        }
        assert!(grade_buffer_bytes(&bypassed).is_err());
        assert!(grade_buffer_bytes(&stack[..COLOR_NODE_LIMIT_PER_LAYER]).is_ok());
    }

    #[test]
    fn inactive_color_nodes_are_never_written_to_the_grade_buffer() {
        let stack = [
            wheels(1, &[]),
            curves(2, "master", &[(0, 0), (10_000, 10_000)]),
            wheels(3, &[("gain_red_thousandths", 1_200), ("bypass", 1)]),
            curves(4, "master", &[(0, 0), (5_000, 6_000), (10_000, 10_000)]),
        ];
        let mut bypassed_curves = stack[3].clone();
        bypassed_curves
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        let stack = [
            stack[0].clone(),
            stack[1].clone(),
            stack[2].clone(),
            bypassed_curves,
        ];
        let bytes = grade_buffer_bytes(&stack).expect("inactive nodes serialize");
        assert_eq!(grade_header(&bytes, 0), 0);
        assert_eq!(grade_header(&bytes, 1), 0);
        // One zeroed record keeps the runtime-sized storage binding valid.
        assert_eq!(bytes.len(), GRADE_HEADER_BYTES + GRADE_NODE_BYTES);
        assert!(bytes[GRADE_HEADER_BYTES..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn inactive_color_nodes_render_bit_identically_to_an_empty_stack() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = linear_frame([0.18, 0.18, 0.18]);
        let primary = effect_with(1, "primary_correction", &[("exposure_milli_stops", 1_000)]);
        let baseline = render_linear(&compositor, &frame, std::slice::from_ref(&primary));
        let mut bypassed_curves = curves(5, "master", &[(0, 0), (5_000, 6_000), (10_000, 10_000)]);
        bypassed_curves
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        let padded = render_linear(
            &compositor,
            &frame,
            &[
                primary,
                wheels(2, &[]),
                curves(3, "master", &[(0, 0), (10_000, 10_000)]),
                wheels(4, &[("gain_red_thousandths", 1_200), ("bypass", 1)]),
                bypassed_curves,
            ],
        );
        assert_eq!(baseline.len(), padded.len());
        for (index, (expected, actual)) in baseline.iter().zip(&padded).enumerate() {
            assert_eq!(
                expected.to_bits(),
                actual.to_bits(),
                "channel {index}: {expected} != {actual}"
            );
        }
    }

    #[test]
    fn primary_only_stack_keeps_its_cc1_analytic_anchor() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = linear_frame([0.18, 0.18, 0.18]);
        let expected = f32::from(f16::from_f32(0.18)) * 2.0;
        let linear = render_linear(
            &compositor,
            &frame,
            &[effect_with(
                1,
                "primary_correction",
                &[("exposure_milli_stops", 1_000)],
            )],
        );
        for (channel, value) in linear.iter().take(3).enumerate() {
            assert!(
                (value - expected).abs() < 1.5e-3,
                "primary channel {channel} is {value} not {expected}"
            );
        }
    }

    #[test]
    fn wheels_node_matches_the_cc3_gain_anchor() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = linear_frame([0.18, 0.18, 0.18]);
        let linear = render_linear(
            &compositor,
            &frame,
            &[wheels(1, &[("gain_red_thousandths", 1_200)])],
        );
        assert!(
            (linear[0] - 0.250_771).abs() < 1.5e-3,
            "red is {} not 0.250771",
            linear[0]
        );
        for (channel, value) in linear.iter().take(3).enumerate().skip(1) {
            assert!(
                (value - 0.18).abs() < 1.5e-3,
                "channel {channel} is {value} not 0.18"
            );
        }
    }

    #[test]
    fn curves_node_matches_the_cc3_master_anchor() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = linear_frame([0.18, 0.18, 0.18]);
        let linear = render_linear(
            &compositor,
            &frame,
            &[curves(
                1,
                "master",
                &[(0, 0), (5_000, 6_000), (10_000, 10_000)],
            )],
        );
        for (channel, value) in linear.iter().take(3).enumerate() {
            assert!(
                (value - 0.262_441).abs() < 1.5e-3,
                "channel {channel} is {value} not 0.262441"
            );
        }
    }

    #[test]
    fn wheels_and_curves_are_order_dependent() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = linear_frame([0.18, 0.18, 0.18]);
        let wheels_node = wheels(1, &[("gain_red_thousandths", 1_200)]);
        let curves_node = curves(2, "master", &[(0, 0), (5_000, 6_000), (10_000, 10_000)]);
        let wheels_first = render_linear(
            &compositor,
            &frame,
            &[wheels_node.clone(), curves_node.clone()],
        );
        let curves_first = render_linear(&compositor, &frame, &[curves_node, wheels_node]);
        assert!(
            (wheels_first[0] - curves_first[0]).abs() > 1e-2,
            "orders should differ: {} vs {}",
            wheels_first[0],
            curves_first[0]
        );
        // Green is untouched by the red-only slope, so both orders agree there.
        assert!((wheels_first[1] - curves_first[1]).abs() < 1.5e-3);
    }

    #[test]
    fn fritsch_carlson_limits_a_steep_tangent() {
        let tangents = fritsch_carlson_tangents(&[0.0, 1.0, 2.0], &[0.0, 0.1, 10.1]);
        assert!((tangents[0] - 0.005_939_42).abs() < 1e-7, "{tangents:?}");
        assert!((tangents[1] - 0.299_940_86).abs() < 1e-6, "{tangents:?}");
        assert!((tangents[2] - 10.0).abs() < 1e-6, "{tangents:?}");
    }

    #[test]
    fn fritsch_carlson_flattens_a_plateau_in_forward_order() {
        let tangents = fritsch_carlson_tangents(&[0.0, 1.0, 2.0, 3.0], &[0.0, 1.0, 1.0, 2.0]);
        assert_eq!(tangents, vec![1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn fritsch_carlson_reproduces_the_identity_curve_exactly() {
        assert_eq!(
            fritsch_carlson_tangents(&[0.0, 1.0], &[0.0, 1.0]),
            vec![1.0, 1.0]
        );
        let tangents = fritsch_carlson_tangents(&[0.0, 1.0, 2.0], &[0.0, 1.0, 0.5]);
        assert!((tangents[0] - 1.0).abs() < 1e-6, "{tangents:?}");
        assert!(tangents[1].abs() < 1e-6, "{tangents:?}");
        assert!((tangents[2] + 0.5).abs() < 1e-6, "{tangents:?}");
    }

    #[test]
    fn headless_context_preserves_adapter_provenance() {
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let metadata = gpu.monitor_proof_metadata();
        assert_ne!(metadata.backend, "unknown");
        assert_ne!(metadata.adapter, "unknown");
        assert!(!metadata.gpu_claim || !metadata.software_fallback);
    }

    #[test]
    fn test_ledger_view_retires_only_its_own_allocations() {
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let buffer = |context: &GpuContext, size| {
            context.charge_buffer(context.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("isolated test ledger"),
                size,
                usage: wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        };
        let original = buffer(&gpu, 4);
        let view = gpu.test_ledger_view();
        assert_eq!(view.observed_adapter(), gpu.observed_adapter());
        assert_eq!(view.device, gpu.device);
        assert_eq!(view.queue, gpu.queue);
        assert_eq!(view.ledger().live_bytes(), 0);
        let isolated = buffer(&view, 8);
        let retained = view.clone();
        assert_eq!(gpu.ledger().live_bytes(), 4);
        assert_eq!(retained.ledger().live_bytes(), 8);
        drop(isolated);
        assert_eq!(retained.ledger().live_bytes(), 0);
        assert_eq!(gpu.ledger().live_bytes(), 4);
        drop(original);
        assert_eq!(gpu.ledger().live_bytes(), 0);
    }

    fn assert_pixel_close(actual: &[u8], expected: [u8; 4], tolerance: u8) {
        for (channel, expected) in actual.iter().zip(expected) {
            assert!(
                channel.abs_diff(expected) <= tolerance,
                "pixel {actual:?} differs from expected {expected:?}"
            );
        }
    }

    fn effect(id: u64, name: &str, parameter: &str, value: i64) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: name.to_owned(),
            parameters: BTreeMap::from([(parameter.to_owned(), ParamValue::Integer(value))]),
            keyframes: BTreeMap::new(),
        }
    }

    fn effect_with(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: name.to_owned(),
            parameters: parameters
                .iter()
                .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: BTreeMap::new(),
        }
    }

    fn grade_word(bytes: &[u8], word: usize) -> f32 {
        let offset = GRADE_HEADER_BYTES + word * 4;
        let end = offset.saturating_add(std::mem::size_of::<f32>());
        f32::from_le_bytes(bytes[offset..end].try_into().expect("f32-aligned bytes"))
    }

    fn grade_header(bytes: &[u8], index: usize) -> u32 {
        let offset = index * 4;
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("header word"))
    }

    fn wheels(id: u64, parameters: &[(&str, i64)]) -> Effect {
        effect_with(id, "color_wheels", parameters)
    }

    /// Turn the master switch on and merge the supplied `matte_*` overrides
    /// into an existing colour node, leaving every other parameter alone.
    fn with_matte(mut effect: Effect, parameters: &[(&str, i64)]) -> Effect {
        effect
            .parameters
            .insert("matte_enabled".to_owned(), ParamValue::Integer(1));
        for (name, value) in parameters {
            effect
                .parameters
                .insert((*name).to_owned(), ParamValue::Integer(*value));
        }
        effect
    }

    /// The word index of node `index`'s matte block, read from its own `v11`.
    fn matte_base(bytes: &[u8], index: usize) -> usize {
        let word = grade_word(
            bytes,
            index * GRADE_NODE_WORDS + GRADE_NODE_MATTE_OFFSET_WORD,
        );
        assert!(word >= 0.0, "a matte offset is never negative");
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let base = word.round() as usize;
        base
    }

    /// One word of node `index`'s matte block.
    fn matte_word(bytes: &[u8], index: usize, word: usize) -> f32 {
        grade_word(bytes, matte_base(bytes, index) + word)
    }

    /// The CC5 9.1 containment raster: 64 x 36, `a = 16/9`, every channel in
    /// `[0.05, 0.95]` and strictly varying, with no channel ever exactly 0 —
    /// a zero would let "exactly 0 outside changed" pass for the wrong reason
    /// under a gain node.
    #[allow(clippy::cast_precision_loss)]
    fn cc5_field_raster() -> WorkingFrame {
        let (width, height) = (64_u32, 36_u32);
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let fx = x as f32 / 63.0;
                let fy = y as f32 / 35.0;
                pixels.push(f16::from_f32(0.05 + 0.9 * fx));
                pixels.push(f16::from_f32(0.05 + 0.9 * fy));
                pixels.push(f16::from_f32(0.05 + 0.45 * (fx + fy)));
                pixels.push(f16::from_f32(1.0));
            }
        }
        WorkingFrame {
            width,
            height,
            pixels: Arc::new(pixels),
        }
    }

    /// A uniform scene-linear frame of an arbitrary shape.
    fn uniform_frame(width: u32, height: u32, rgb: [f32; 3]) -> WorkingFrame {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend(rgb.map(f16::from_f32));
            pixels.push(f16::from_f32(1.0));
        }
        WorkingFrame {
            width,
            height,
            pixels: Arc::new(pixels),
        }
    }

    /// CC3 2.1's `grade709` decode, transcribed here in f64 rather than
    /// called, so a qualifier fixture's input is its own statement.
    #[allow(clippy::cast_possible_truncation)]
    fn cc5_grade709_decode(v: f64) -> f32 {
        let (s, a) = (v.signum(), v.abs());
        if a < 0.081_242_86 {
            (s * a / 4.5) as f32
        } else {
            (s * ((a + 0.099_296_8) / 1.099_296_8).powf(2.222_222_3)) as f32
        }
    }

    /// Render one layer's matte coverage through the production path.
    fn render_coverage(
        compositor: &Compositor,
        frame: &WorkingFrame,
        effects: &[Effect],
        effect_id: u64,
    ) -> Result<Vec<u8>, MediaError> {
        compositor.render_matte(
            (frame.width, frame.height),
            &[CompositorLayer {
                frame,
                effects,
                transition: TransitionRenderParams::default(),
                mode: LayerMode::NORMAL,
            }],
            None,
            MatteRenderTarget {
                layer_index: 0,
                clip: ClipId(1),
                effect: EffectId(effect_id),
            },
        )
    }

    /// A `color_curves` effect with one channel's point list expanded into the
    /// integer parameters CC3 4.2 defines.
    fn curves(id: u64, channel: &str, points: &[(i64, i64)]) -> Effect {
        let count = i64::try_from(points.len()).expect("curve point count");
        let mut parameters = vec![(format!("{channel}_point_count"), count)];
        for (index, (x, y)) in points.iter().enumerate() {
            parameters.push((format!("{channel}_x{index}"), *x));
            parameters.push((format!("{channel}_y{index}"), *y));
        }
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: "color_curves".to_owned(),
            parameters: parameters
                .into_iter()
                .map(|(name, value)| (name, ParamValue::Integer(value)))
                .collect(),
            keyframes: BTreeMap::new(),
        }
    }

    /// A solid scene-linear working frame, so a rendered value can be compared
    /// against a hand-derived CC3 anchor without a transfer round trip on the
    /// input side.  `f16` storage is the normative working surface, so the
    /// anchors below are evaluated at the quantized input, not at the literal.
    fn linear_frame(rgb: [f32; 3]) -> WorkingFrame {
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            pixels.extend(rgb.map(f16::from_f32));
            pixels.push(f16::from_f32(1.0));
        }
        WorkingFrame {
            width: 4,
            height: 4,
            pixels: Arc::new(pixels),
        }
    }

    fn render_linear(
        compositor: &Compositor,
        frame: &WorkingFrame,
        effects: &[Effect],
    ) -> Vec<f32> {
        compositor
            .render_working(
                (frame.width, frame.height),
                &[CompositorLayer {
                    frame,
                    effects,
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("production GPU working-surface readback")
            .pixels
    }

    fn crop(id: u64, left: i64, right: i64, top: i64, bottom: i64) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: "crop".to_owned(),
            parameters: BTreeMap::from([
                ("left_percent".to_owned(), ParamValue::Integer(left)),
                ("right_percent".to_owned(), ParamValue::Integer(right)),
                ("top_percent".to_owned(), ParamValue::Integer(top)),
                ("bottom_percent".to_owned(), ParamValue::Integer(bottom)),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    fn reframe(id: u64, aspect_basis_points: i64, focus_x: i64, focus_y: i64) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: "reframe".to_owned(),
            parameters: BTreeMap::from([
                (
                    "target_aspect_basis_points".to_owned(),
                    ParamValue::Integer(aspect_basis_points),
                ),
                ("focus_x_percent".to_owned(), ParamValue::Integer(focus_x)),
                ("focus_y_percent".to_owned(), ParamValue::Integer(focus_y)),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    fn pixel(frame: &FrameTexture, x: u32, y: u32) -> &[u8] {
        let index = usize::try_from((y * frame.width + x) * 4).unwrap();
        &frame.rgba[index..index + 4]
    }

    /// A 1:1 layer must read every source texel exactly, on every adapter.
    ///
    /// The full-screen quad maps output pixel centre `(x + 0.5, y + 0.5)` onto
    /// source texel centre `(x + 0.5, y + 0.5)`, so bilinear filtering is the
    /// identity in exact arithmetic, but not in a driver's arithmetic. Mesa
    /// lavapipe reconstructs the sub-texel coordinate in f32 and lands one ULP
    /// of the *texel* coordinate off zero, mixing `2^-15`--`2^-14` of the
    /// neighbouring texel into the sample at block edges. NVIDIA does not.
    ///
    /// That leak is invisible through a well-conditioned node and fatal
    /// through an ill-conditioned one: `color_wheels` with `power = 0.1` has an
    /// unbounded derivative at `y = 0`, and it turned a `3.05e-5` leak into a
    /// `0.18` linear difference, 105 monitor codes, on the CC3 §10.2 raster.
    /// The raster below is deliberately the shape that exposed it: 8-pixel
    /// blocks alternating with black across a wide frame, so a return to
    /// bilinear 1:1 sampling fails here instead of inside a colour fixture.
    #[test]
    fn a_one_to_one_layer_samples_every_source_texel_exactly() {
        let Some(context) = crate::gpu_test_support::fixture_gpu_or_skip() else {
            return;
        };
        let compositor = Compositor::new(context);
        let width = 1_536_u32;
        let height = 2_u32;
        let block = 8_u32;
        let texel = |x: u32| -> [f32; 3] {
            if (x / block).is_multiple_of(2) {
                [0.0, 0.0, 0.0]
            } else {
                [0.5, -0.25, 2.5]
            }
        };
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for index in 0..width * height {
            pixels.extend(texel(index % width).map(f16::from_f32));
            pixels.push(f16::from_f32(1.0));
        }
        let frame = WorkingFrame {
            width,
            height,
            pixels: Arc::new(pixels),
        };
        let rendered = render_linear(&compositor, &frame, &[]);
        let mismatches = rendered
            .as_chunks::<4>()
            .0
            .iter()
            .zip(frame.pixels.as_chunks::<4>().0.iter())
            .enumerate()
            .filter(|(_, (rendered, stored))| {
                (0..3).any(|channel| {
                    rendered[channel].to_bits() != stored[channel].to_f32().to_bits()
                })
            })
            .map(|(index, (rendered, stored))| {
                let position = u32::try_from(index).unwrap_or(u32::MAX);
                format!(
                    "pixel {index} (x={}, y={}): stored {:?}, sampled {:?}",
                    position % width,
                    position / width,
                    stored[..3].iter().map(|v| v.to_f32()).collect::<Vec<_>>(),
                    &rendered[..3],
                )
            })
            .collect::<Vec<_>>();
        assert!(
            mismatches.is_empty(),
            "a 1:1 composite must sample each texel exactly; {} of {} pixels differ. First: {}",
            mismatches.len(),
            width * height,
            mismatches[0],
        );
    }

    #[test]
    fn grade_buffer_matches_wgsl_header_and_node_record_stride() {
        let first = effect_with(
            1,
            "primary_correction",
            &[
                ("exposure_milli_stops", 1_000),
                ("temperature_percent", 25),
                ("tint_percent", -10),
                ("contrast_percent", -20),
                ("contrast_pivot_basis_points", 4_200),
                ("blacks_percent", 30),
                ("shadows_percent", -40),
                ("highlights_percent", 50),
                ("whites_percent", -60),
                ("saturation_percent", 70),
            ],
        );
        let second = effect_with(
            2,
            "primary_correction",
            &[
                ("exposure_milli_stops", -1_000),
                ("saturation_percent", -70),
            ],
        );
        let bytes = grade_buffer_bytes(&[first, second]).expect("valid primary nodes");

        assert_eq!(bytes.len(), GRADE_HEADER_BYTES + 2 * GRADE_NODE_BYTES);
        assert_eq!(grade_header(&bytes, 0), 2);
        assert_eq!(grade_header(&bytes, 1), 32);
        assert_eq!(grade_header(&bytes, 2), GRADE_ABI_VERSION);
        assert_eq!(grade_header(&bytes, 3), 0);

        let first_values = [
            1.0, 0.25, -0.1, -0.2, 0.42, 0.3, -0.4, 0.5, -0.6, 0.7, 0.0, 0.0,
        ];
        let second_values = [-1.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, -0.7, 0.0, 0.0];
        for (record, expected) in [first_values, second_values].into_iter().enumerate() {
            let base = record * GRADE_NODE_WORDS;
            assert!((grade_word(&bytes, base) - 1.0).abs() < 1e-6, "kind tag");
            assert!(grade_word(&bytes, base + 1).abs() < 1e-6, "payload offset");
            assert!(grade_word(&bytes, base + 2).abs() < 1e-6, "bypass");
            assert!(grade_word(&bytes, base + 3).abs() < 1e-6, "reserved");
            for (index, expected) in expected.into_iter().enumerate() {
                let word = base + GRADE_NODE_VALUE_OFFSET + index;
                assert!(
                    (grade_word(&bytes, word) - expected).abs() < 1e-6,
                    "word {word} is {} not {expected}",
                    grade_word(&bytes, word)
                );
            }
        }
    }

    #[test]
    fn grade_buffer_lays_out_a_wheels_then_curves_stack_word_for_word() {
        let bytes = grade_buffer_bytes(&[
            wheels(1, &[("gain_red_thousandths", 1_200)]),
            curves(2, "master", &[(0, 0), (5_000, 6_000), (10_000, 10_000)]),
        ])
        .expect("valid two-node stack");

        // Two records plus one 196-word curve payload.
        assert_eq!(
            bytes.len(),
            GRADE_HEADER_BYTES + 2 * GRADE_NODE_BYTES + GRADE_CURVE_PAYLOAD_WORDS * 4
        );
        assert_eq!(grade_header(&bytes, 0), 2);
        assert_eq!(grade_header(&bytes, 1), 32);
        assert_eq!(grade_header(&bytes, 2), GRADE_ABI_VERSION);

        let wheels_words = [
            2.0, 0.0, 0.0, 0.0, // kind, payload offset, bypass, reserved
            1.2, 1.0, 1.0, // slope
            0.0, 0.0, 0.0, // offset
            1.0, 1.0, 1.0, // power
            0.0, 0.0, 0.0, // unused v9 .. v11
        ];
        for (word, expected) in wheels_words.into_iter().enumerate() {
            assert!(
                (grade_word(&bytes, word) - expected).abs() < 1e-6,
                "wheels word {word} is {} not {expected}",
                grade_word(&bytes, word)
            );
        }

        // Record 1: curves, pointing at the first payload word.
        assert!((grade_word(&bytes, 16) - 3.0).abs() < 1e-6);
        assert!((grade_word(&bytes, 17) - 32.0).abs() < 1e-6);
        assert!(grade_word(&bytes, 18).abs() < 1e-6);
        for word in 19..32 {
            assert!(grade_word(&bytes, word).abs() < 1e-6, "word {word}");
        }

        let mut identity = vec![0.0; GRADE_CURVE_SLOT_WORDS];
        identity[0] = 2.0;
        identity[3] = 1.0;
        identity[4] = 1.0;
        identity[5] = 1.0;
        identity[6] = 1.0;
        let mut master = vec![0.0; GRADE_CURVE_SLOT_WORDS];
        master[0] = 3.0;
        master[3] = 1.2;
        master[4] = 0.5;
        master[5] = 0.6;
        master[6] = 1.0;
        master[7] = 1.0;
        master[8] = 1.0;
        master[9] = 0.8;
        for (slot, expected) in [&identity, &identity, &identity, &master]
            .into_iter()
            .enumerate()
        {
            let base = 32 + slot * GRADE_CURVE_SLOT_WORDS;
            for (index, expected) in expected.iter().enumerate() {
                assert!(
                    (grade_word(&bytes, base + index) - expected).abs() < 1e-6,
                    "curve slot {slot} word {index} is {} not {expected}",
                    grade_word(&bytes, base + index)
                );
            }
        }
    }

    #[test]
    fn primary_correction_nodes_execute_in_order_on_gpu() {
        let Some(compositor) = fallback() else {
            return;
        };
        let input = solid(4, 4, [64, 128, 192, 255]);
        let effects = [
            effect_with(1, "primary_correction", &[("exposure_milli_stops", 1_000)]),
            effect_with(2, "primary_correction", &[("exposure_milli_stops", -1_000)]),
        ];
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &input,
                    effects: &effects,
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("primary nodes should render");

        assert_pixel_close(&output.rgba[0..4], [64, 128, 192, 255], 3);
    }

    #[test]
    fn solid_color_effects_are_deterministic_on_fallback_adapter() {
        let Some(compositor) = fallback() else {
            return;
        };
        let input = solid(4, 4, [64, 128, 192, 255]);
        let brightness = effect(1, "brightness", "percent", 25);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &input,
                    effects: &[brightness],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [128, 192, 255, 255], 2);
    }

    #[test]
    fn contrast_saturation_opacity_and_transform_are_deterministic() {
        let Some(compositor) = fallback() else {
            return;
        };

        let contrast_input = solid(4, 4, [96, 128, 160, 255]);
        let contrast = effect(1, "contrast", "percent", 100);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &contrast_input,
                    effects: &[contrast],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [64, 128, 192, 255], 2);

        let saturated_input = solid(4, 4, [64, 128, 192, 255]);
        let saturation = effect(2, "saturation", "percent", -100);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &saturated_input,
                    effects: &[saturation],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [119, 119, 119, 255], 2);

        let red = solid(4, 4, [255, 0, 0, 255]);
        let opacity = effect(3, "opacity", "percent", 50);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[opacity],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [180, 0, 0, 255], 3);

        let transform = effect(4, "transform", "scale_percent", 50);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[transform],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [0, 0, 0, 255], 2);
        let center = (2 * 4 + 2) * 4;
        assert_pixel_close(&output.rgba[center..center + 4], [255, 0, 0, 255], 2);
    }

    #[test]
    fn crop_top_uses_uv_zero_as_the_top_row() {
        let Some(compositor) = fallback() else {
            return;
        };
        let red = solid(8, 8, [255, 0, 0, 255]);
        let output = compositor
            .render(
                (8, 8),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[crop(1, 0, 0, 25, 0)],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();

        for y in 0..2 {
            assert_pixel_close(pixel(&output, 4, y), [0, 0, 0, 255], 2);
        }
        for y in 2..8 {
            assert_pixel_close(pixel(&output, 4, y), [255, 0, 0, 255], 2);
        }
    }

    #[test]
    fn reframe_cover_crop_tracks_an_explicit_horizontal_focal_point() {
        let Some(compositor) = fallback() else {
            return;
        };
        let mut pixels = Vec::new();
        for _y in 0..4 {
            for x in 0..12 {
                let color = if x < 4 {
                    [255, 0, 0, 255]
                } else if x < 8 {
                    [0, 255, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                pixels.extend_from_slice(&color);
            }
        }
        let input = FrameTexture {
            width: 12,
            height: 4,
            rgba: Arc::new(pixels),
        };
        let left = reframe(1, 10_000, 0, 50);
        let right = reframe(2, 10_000, 100, 50);
        let render = |effect: &Effect| {
            compositor
                .render(
                    (4, 4),
                    &[CompositorLayer {
                        frame: &input,
                        effects: std::slice::from_ref(effect),
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    }],
                )
                .unwrap()
        };
        assert_pixel_close(pixel(&render(&left), 2, 2), [255, 0, 0, 255], 4);
        assert_pixel_close(pixel(&render(&right), 2, 2), [0, 0, 255, 255], 4);
    }

    #[test]
    fn reframe_basis_points_override_legacy_percent_without_quantizing_motion() {
        let legacy = reframe(1, 10_000, 37, 63);
        let legacy_params = params_for(
            std::slice::from_ref(&legacy),
            TransitionRenderParams::default(),
        );
        assert!((legacy_params.reframe_focus_x - 0.37).abs() < f32::EPSILON);
        assert!((legacy_params.reframe_focus_y - 0.63).abs() < f32::EPSILON);

        let precise = effect_with(
            2,
            "reframe",
            &[
                ("target_aspect_basis_points", 10_000),
                ("focus_x_percent", 37),
                ("focus_y_percent", 63),
                ("focus_x_basis_points", 3_742),
                ("focus_y_basis_points", 6_319),
            ],
        );
        let one_basis_point_right = effect_with(
            3,
            "reframe",
            &[
                ("target_aspect_basis_points", 10_000),
                ("focus_x_basis_points", 3_743),
                ("focus_y_basis_points", 6_319),
            ],
        );
        let precise_params = params_for(
            std::slice::from_ref(&precise),
            TransitionRenderParams::default(),
        );
        let moved_params = params_for(
            std::slice::from_ref(&one_basis_point_right),
            TransitionRenderParams::default(),
        );

        assert!((precise_params.reframe_focus_x - 0.3742).abs() < 1e-6);
        assert!((precise_params.reframe_focus_y - 0.6319).abs() < 1e-6);
        let movement = moved_params.reframe_focus_x - precise_params.reframe_focus_x;
        assert!(movement > 0.0);
        assert!(movement < 0.001);
    }

    #[test]
    fn crop_all_edges_keeps_only_the_center_rectangle() {
        let Some(compositor) = fallback() else {
            return;
        };
        let red = solid(8, 8, [255, 0, 0, 255]);
        let output = compositor
            .render(
                (8, 8),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[crop(1, 25, 25, 25, 25)],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();

        for y in 0..8 {
            for x in 0..8 {
                let expected = if (2..6).contains(&x) && (2..6).contains(&y) {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 0, 255]
                };
                assert_pixel_close(pixel(&output, x, y), expected, 2);
            }
        }
    }

    #[test]
    fn crop_transparency_wins_over_mid_fade_alpha_forcing() {
        let Some(compositor) = fallback() else {
            return;
        };
        let green = solid(8, 8, [0, 255, 0, 255]);
        let blue = solid(8, 8, [0, 0, 255, 255]);
        let crop = crop(1, 0, 0, 25, 0);
        let output = compositor
            .render(
                (8, 8),
                &[
                    CompositorLayer {
                        frame: &green,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &blue,
                        effects: &[crop],
                        transition: TransitionRenderParams {
                            alpha: 1.0,
                            fade_mix: 0.5,
                            fade_white: 0.0,
                            ..TransitionRenderParams::default()
                        },
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();

        assert_pixel_close(pixel(&output, 4, 0), [0, 255, 0, 255], 2);
        assert_pixel_close(pixel(&output, 4, 4), [0, 0, 180, 255], 3);
    }

    #[test]
    fn crop_then_transform_composes_on_the_transformed_quad() {
        let Some(compositor) = fallback() else {
            return;
        };
        let red = solid(8, 8, [255, 0, 0, 255]);
        let effects = [
            crop(1, 25, 0, 0, 0),
            effect(2, "transform", "scale_percent", 50),
        ];
        let output = compositor
            .render(
                (8, 8),
                &[CompositorLayer {
                    frame: &red,
                    effects: &effects,
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();

        assert_pixel_close(pixel(&output, 1, 4), [0, 0, 0, 255], 2);
        assert_pixel_close(pixel(&output, 2, 4), [0, 0, 0, 255], 2);
        assert_pixel_close(pixel(&output, 3, 4), [255, 0, 0, 255], 2);
        assert_pixel_close(pixel(&output, 5, 4), [255, 0, 0, 255], 2);
        assert_pixel_close(pixel(&output, 6, 4), [0, 0, 0, 255], 2);
    }

    #[test]
    fn duplicate_crop_effects_add_then_clamp_each_inset() {
        let effects = [crop(1, 45, 0, 0, 0), crop(2, 45, 0, 0, 0)];
        let params = params_for(&effects, TransitionRenderParams::default());
        assert!((params.crop_left - 0.45).abs() < f32::EPSILON);
        assert!(params.crop_right.abs() < f32::EPSILON);
    }

    mod corner_pin;

    /// MO1 R4: `params_for` skips disabled effects — a disabled 200% scale
    /// folds exactly as no effect at all.
    #[test]
    fn params_for_skips_disabled_effects() {
        let mut scaled = effect(1, "transform", "scale_percent", 200);
        scaled.enabled = false;
        let off = params_for(
            std::slice::from_ref(&scaled),
            TransitionRenderParams::default(),
        );
        let gone = params_for(&[], TransitionRenderParams::default());
        assert!((off.scale - gone.scale).abs() < f32::EPSILON);
        assert!((off.scale - 1.0).abs() < f32::EPSILON);

        let on = params_for(
            std::slice::from_ref(&effect(1, "transform", "scale_percent", 200)),
            TransitionRenderParams::default(),
        );
        assert!((on.scale - 2.0).abs() < f32::EPSILON);
    }

    /// MO1 R4: a disabled legacy look must not light the legacy stage.
    #[test]
    fn legacy_stage_ignores_disabled_effects() {
        let mut legacy = effect_with(1, "brightness", &[("percent", 10)]);
        assert!(legacy_stage_active(std::slice::from_ref(&legacy)));
        legacy.enabled = false;
        assert!(!legacy_stage_active(std::slice::from_ref(&legacy)));
    }

    /// MO1 R2: effective axis scale = master/100 × axis/100 × fine/10000,
    /// with absent params resolving to descriptor neutral.
    #[test]
    fn params_for_folds_master_axis_and_fine_into_effective_scale() {
        // Master 200% × X 50% × fine 10050 (×1.005) = 1.005 on X; Y sees
        // the master and the shared fine.
        let transform = effect_with(
            1,
            "transform",
            &[
                ("scale_percent", 200),
                ("scale_x_percent", 50),
                ("scale_fine_hundredths", 10_050),
            ],
        );
        let params = params_for(
            std::slice::from_ref(&transform),
            TransitionRenderParams::default(),
        );
        assert!((params.scale_x - 1.005).abs() < 1e-6);
        assert!((params.scale_y - 2.01).abs() < 1e-6);
        // The legacy word still folds the master alone.
        assert!((params.scale - 2.0).abs() < 1e-6);

        // Absent params resolve neutral: a bare transform is the identity.
        let bare = effect_with(1, "transform", &[]);
        let params = params_for(
            std::slice::from_ref(&bare),
            TransitionRenderParams::default(),
        );
        assert!((params.scale_x - 1.0).abs() < f32::EPSILON);
        assert!((params.scale_y - 1.0).abs() < f32::EPSILON);
    }

    /// MO1 R2: NDC offset = coarse/50 + basis-points/5000; rotation =
    /// centidegrees × π/18000; anchor = basis-points/10000.
    #[test]
    fn params_for_folds_fine_position_rotation_and_anchor() {
        let transform = effect_with(
            1,
            "transform",
            &[
                ("x_percent", 10),
                ("x_basis_points", 500),
                ("y_basis_points", -250),
                ("rotation_centidegrees", 9_000),
                ("anchor_x_basis_points", 0),
                ("anchor_y_basis_points", 10_000),
            ],
        );
        let params = params_for(
            std::slice::from_ref(&transform),
            TransitionRenderParams::default(),
        );
        // 10/50 + 500/5000 = 0.3; the coarse arm is preserved exactly.
        assert!((params.offset_x - 0.3).abs() < 1e-6);
        assert!((params.offset_y + 0.05).abs() < 1e-6);
        // 90° clockwise = π/2.
        assert!((params.rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert!((params.anchor_x - 0.0).abs() < f32::EPSILON);
        assert!((params.anchor_y - 1.0).abs() < f32::EPSILON);

        // Neutrals: zero offset/rotation, centre anchor.
        let bare = effect_with(1, "transform", &[]);
        let params = params_for(
            std::slice::from_ref(&bare),
            TransitionRenderParams::default(),
        );
        assert!(params.offset_x.abs() < f32::EPSILON);
        assert!(params.offset_y.abs() < f32::EPSILON);
        assert!(params.rotation.abs() < f32::EPSILON);
        assert!((params.anchor_x - 0.5).abs() < f32::EPSILON);
        assert!((params.anchor_y - 0.5).abs() < f32::EPSILON);
    }

    /// MO1 R2: the six transform words serialize after the historical 46 in
    /// `as_bytes` order — a swapped uniform would silently misrender.
    #[test]
    fn uniform_bytes_carry_the_transform_words_after_the_historical_ones() {
        let params = LayerParams {
            scale_x: 46.0,
            scale_y: 47.0,
            rotation: 48.0,
            frame_aspect: 49.0,
            anchor_x: 50.0,
            anchor_y: 51.0,
            ..LayerParams::default()
        };
        let bytes = params.as_bytes();
        assert_eq!(bytes.len(), UNIFORM_BYTES);
        for (word, expected) in [46.0_f32, 47.0, 48.0, 49.0, 50.0, 51.0]
            .into_iter()
            .enumerate()
        {
            let offset = (46 + word) * 4;
            let actual = f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            // Bit-exact on purpose: a rounding-tolerant uniform is a
            // miscompiled shader waiting to happen.
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "uniform word {} is misplaced",
                46 + word
            );
        }
    }

    /// MO1 R2/R3: the WGSL `LayerParams` block declares the six transform
    /// fields after `external_lut_size`, in `as_bytes` order, so the host
    /// words land on the fields the vertex stage reads.
    #[test]
    fn wgsl_layer_params_declare_the_transform_words_in_host_order() {
        let block = COMPOSITOR_SHADER_SOURCE
            .split_once("struct LayerParams {")
            .expect("the shader declares LayerParams")
            .1
            .split_once("};")
            .expect("the LayerParams block ends")
            .0;
        let mut cursor = 0;
        for field in [
            "external_lut_size: f32,",
            "scale_x: f32,",
            "scale_y: f32,",
            "rotation: f32,",
            "frame_aspect: f32,",
            "anchor_x: f32,",
            "anchor_y: f32,",
        ] {
            let at = block[cursor..]
                .find(field)
                .unwrap_or_else(|| panic!("{field} must follow in WGSL order"));
            cursor += at + field.len();
        }
    }

    /// MO2 R12 (G8, review-1 S2): an all-Normal frame stages exactly today's
    /// storage — the layer resources in one exact allocation and no
    /// schedule, snapshot or validity storage (a zero-capacity `Vec` never
    /// touched the heap). A special layer does schedule.
    #[test]
    fn mo2_all_normal_frame_stages_no_schedule_storage() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = crate::frame::WorkingFrame::from_display_frame(&solid(4, 4, [90; 4])).unwrap();
        let layer = |blend| CompositorLayer {
            frame: &frame,
            effects: &[],
            transition: TransitionRenderParams::default(),
            mode: LayerMode {
                blend,
                role: LayerRole::Pixels,
            },
        };
        let (normal, screen) = (BlendMode::Normal, BlendMode::Screen);
        for (stack, scheduled) in [([normal; 3], false), ([normal, screen, normal], true)] {
            let layers = stack.map(layer);
            let mut staged = FrameResources::default();
            let (steps, _) = compositor
                .stage_frame(Raster::frame(4, 4), &layers, None, None, &mut staged)
                .unwrap();
            assert_eq!(steps.capacity() > 0, scheduled, "{stack:?}: schedule");
            assert_eq!(staged.snapshots.capacity() > 0, scheduled);
            assert_eq!(staged.validity.is_some(), scheduled);
            assert_eq!(staged.layers.capacity(), 3, "one exact allocation");
            for (draw, blend) in staged.layers.iter().zip(stack) {
                assert_eq!(draw.plain_linear, blend == normal);
            }
            compositor.release_layer_textures(staged);
        }
    }

    #[test]
    fn mo2_uniform_appends_blend_and_coverage_words_exactly() {
        let params = LayerParams {
            blend_mode: 52.0,
            coverage_edge: 53.0,
            coverage_axis: 54.0,
            coverage_on: 55.0,
            mask_block: 56.0,
            key_method: 57.0,
            key_screen_removal: 58.0,
            key_screen_softness: 59.0,
            key_screen_spill: 60.0,
            key_screen_balance: 61.0,
            carrier: [62.0, 63.0, 64.0, 65.0, 66.0, 67.0],
            carrier_on: 68.0,
            grade_max: 69.0,
            pin: [[70., 71., 72.], [73., 74., 75.], [76., 77., 78.]],
            pin_frame: [79., 80.],
            ..LayerParams::default()
        };
        let bytes = params.as_bytes();
        assert_eq!((UNIFORM_BYTES, bytes.len()), (324, 324));
        let words = bytes.as_chunks::<4>().0.iter().enumerate();
        for (word, value) in words.skip(52) {
            assert_eq!(
                f32::from_le_bytes(*value).to_bits(),
                f32::from(u16::try_from(word).unwrap()).to_bits()
            );
        }
        let block = COMPOSITOR_SHADER_SOURCE.replace("\r\n", "\n");
        let block = block.split_once("struct LayerParams {").unwrap().1;
        let lines = block.split_once("};").unwrap().0.lines();
        let fields: Vec<_> = lines
            .filter_map(|line| line.trim().strip_suffix(": f32,"))
            .collect();
        assert_eq!(fields.len(), 81);
        let tail = [
            "blend_mode",
            "coverage_edge",
            "coverage_axis",
            "coverage_on",
            "mask_block",
            "key_method",
            "key_screen_removal",
            "key_screen_softness",
            "key_screen_spill",
            "key_screen_balance",
            "carrier_xx",
            "carrier_xy",
            "carrier_x",
            "carrier_yx",
            "carrier_yy",
            "carrier_y",
            "carrier_on",
            "grade_max",
            "pin_xx",
            "pin_xy",
            "pin_x",
            "pin_yx",
            "pin_yy",
            "pin_y",
            "pin_px",
            "pin_py",
            "pin_w",
            "pin_width",
            "pin_height",
        ];
        assert_eq!(fields[52..], tail);
    }

    #[test]
    fn primary_exposure_and_look_lut_execute_in_the_shared_compositor() {
        let Some(compositor) = fallback() else {
            return;
        };
        let gray = solid(4, 4, [64, 64, 64, 255]);
        let exposure = effect_with(1, "primary_correction", &[("exposure_milli_stops", 1_000)]);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &gray,
                    effects: &[exposure],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 0, 0), [97, 97, 97, 255], 3);

        let red = solid(4, 4, [255, 0, 0, 255]);
        let monochrome = effect_with(
            2,
            "look_lut",
            &[("preset_token", 3), ("intensity_percent", 100)],
        );
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[monochrome],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 0, 0), [54, 54, 54, 255], 3);
    }

    #[test]
    fn external_cube_lut_is_sampled_in_red_fastest_order() {
        let Some(compositor) = fallback() else {
            return;
        };
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "kinewright-swap-red-blue-{}-{unique}.cube",
            std::process::id()
        ));
        fs::write(
            &path,
            "LUT_3D_SIZE 2\n\
             0 0 0\n\
             0 0 1\n\
             0 1 0\n\
             0 1 1\n\
             1 0 0\n\
             1 0 1\n\
             1 1 0\n\
             1 1 1\n",
        )
        .unwrap();
        let cube_lut = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "cube_lut".to_owned(),
            parameters: BTreeMap::from([
                (
                    "path".to_owned(),
                    ParamValue::Text(path.to_string_lossy().into_owned()),
                ),
                ("intensity_percent".to_owned(), ParamValue::Integer(100)),
            ]),
            keyframes: BTreeMap::new(),
        };
        let red = solid(4, 4, [255, 0, 0, 255]);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[cube_lut],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        let _ = fs::remove_file(path);

        assert_pixel_close(pixel(&output, 0, 0), [0, 0, 255, 255], 3);
    }

    /// A verified [`LutLibrary`] built the way production builds one: import
    /// real `.cube` bytes into a real project store, then admit them by hash.
    ///
    /// The library deliberately has no constructor that takes samples
    /// directly — CC4 2.4's whole point is that the renderer consumes
    /// hash-verified bytes — so these fixtures go through the store. The
    /// temporary directory is dropped with the fixture.
    struct TestLuts {
        _directory: TempDirectory,
        library: LutLibrary,
    }

    impl TestLuts {
        /// Import each `.cube` text in order, allocating ids `1 ..= n`.
        fn build(label: &str, sources: &[String]) -> Self {
            Self::build_in(label, sources, WorkingSpace::Sdr709)
        }

        #[allow(clippy::cast_possible_truncation)]
        fn build_in(label: &str, sources: &[String], space: WorkingSpace) -> Self {
            let directory = TempDirectory::new(label);
            let store = LutStore::for_project(&directory.path("project.kinewright"))
                .expect("a temporary project path derives a store root");
            let mut assets = Vec::with_capacity(sources.len());
            for (index, text) in sources.iter().enumerate() {
                let source = directory.path(&format!("lut-{index}.cube"));
                fs::write(&source, text).expect("the fixture LUT is written");
                let import = store
                    .import_lut_asset(&source)
                    .expect("the fixture LUT imports");
                let mut asset = import.into_lut_asset(LutAssetId(index as u64 + 1));
                asset.authored_space = space;
                assets.push(asset);
            }
            let (library, statuses) = LutLibrary::build(&assets, Some(&store));
            for (id, status) in &statuses {
                assert_eq!(
                    status.kind,
                    LutAvailabilityKind::Verified,
                    "fixture asset {} was not verified",
                    id.0
                );
            }
            assert_eq!(library.len(), sources.len());
            Self {
                _directory: directory,
                library,
            }
        }

        fn library(&self) -> &LutLibrary {
            &self.library
        }
    }

    /// Serialize a lattice as `.cube` text. `sample` receives lattice
    /// *indices* and returns the RGB triple stored there, red-fastest.
    fn cube_text(
        size: u32,
        domain: (f32, f32),
        sample: impl Fn(u32, u32, u32) -> [f32; 3],
    ) -> String {
        let (minimum, maximum) = domain;
        let mut text = format!(
            "LUT_3D_SIZE {size}\n\
             DOMAIN_MIN {minimum:.6} {minimum:.6} {minimum:.6}\n\
             DOMAIN_MAX {maximum:.6} {maximum:.6} {maximum:.6}\n"
        );
        for blue in 0..size {
            for green in 0..size {
                for red in 0..size {
                    let [r, g, b] = sample(red, green, blue);
                    let _ = writeln!(text, "{r:.6} {g:.6} {b:.6}");
                }
            }
        }
        text
    }

    /// A lattice whose value is `map` applied to the identity coordinate, over
    /// `[0, 1]`. Every `map` used below is affine, and tetrahedral
    /// interpolation reproduces an affine function exactly on every simplex,
    /// so the expected values are the closed form (CC4 3.5).
    #[allow(clippy::cast_precision_loss)]
    fn mapped_cube(size: u32, map: impl Fn([f32; 3]) -> [f32; 3]) -> String {
        let last = (size - 1) as f32;
        cube_text(size, (0.0, 1.0), |r, g, b| {
            map([r as f32 / last, g as f32 / last, b as f32 / last])
        })
    }

    /// An identity lattice over `[0, 1]`.
    fn identity_cube(size: u32) -> String {
        mapped_cube(size, |rgb| rgb)
    }

    /// CC4 10.3.3's LUT B: `S = 2`, domain `[0, 1]`, the eight pinned lattice
    /// values. Deliberately NOT affine, so tetrahedral and trilinear disagree
    /// at the anchor and the fixture can prove which one runs.
    fn lut_b_cube() -> String {
        cube_text(2, (0.0, 1.0), |r, g, b| {
            if r == 1 && g == 1 && b == 1 {
                [1.0, 1.0, 1.0]
            } else {
                [
                    if r == 1 { 0.5 } else { 0.0 },
                    if g == 1 { 0.5 } else { 0.0 },
                    if b == 1 { 0.5 } else { 0.0 },
                ]
            }
        })
    }

    /// CC4 10.3.3's LUT D: the separable `f = (0, 0.25, 1.0)` lattice over
    /// `DOMAIN_MIN = -0.5`, `DOMAIN_MAX = 1.5`. The domain-mapping and
    /// out-of-domain anchor.
    fn lut_d_cube() -> String {
        let f = [0.0_f32, 0.25, 1.0];
        cube_text(3, (-0.5, 1.5), |r, g, b| {
            [f[r as usize], f[g as usize], f[b as usize]]
        })
    }

    /// One `technical_lut` / `creative_look` effect bound to an asset id.
    fn lut_node(id: u64, name: &str, asset: i64, parameters: &[(&str, i64)]) -> Effect {
        let mut effect = effect_with(id, name, parameters);
        effect
            .parameters
            .insert("lut_asset_id".to_owned(), ParamValue::Integer(asset));
        effect
    }

    /// A `creative_look` with an explicit encoding token and mix.
    fn creative_look(id: u64, asset: i64, encoding: i64, mix: i64) -> Effect {
        lut_node(
            id,
            "creative_look",
            asset,
            &[
                ("input_encoding_token", encoding),
                ("mix_basis_points", mix),
            ],
        )
    }

    fn render_luts(
        compositor: &Compositor,
        frame: &WorkingFrame,
        effects: &[Effect],
        luts: &TestLuts,
    ) -> Vec<f32> {
        compositor
            .render_working_with_luts(
                (frame.width, frame.height),
                &[CompositorLayer {
                    frame,
                    effects,
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
                Some(luts.library()),
            )
            .expect("production GPU working-surface readback")
            .pixels
    }

    /// Every pixel of a solid readback equals `expected` within `tolerance`.
    fn assert_solid_linear(actual: &[f32], expected: [f32; 3], tolerance: f32) {
        assert_eq!(actual.len() % 4, 0);
        assert!(!actual.is_empty());
        for pixel in actual.as_chunks::<4>().0 {
            for (channel, (observed, want)) in pixel.iter().zip(&expected).enumerate() {
                assert!(
                    (observed - want).abs() <= tolerance,
                    "channel {channel}: {observed} != {want} (tolerance {tolerance})"
                );
            }
        }
    }

    /// The first pixel's linear RGB.
    fn first_rgb(values: &[f32]) -> [f32; 3] {
        [values[0], values[1], values[2]]
    }

    #[test]
    fn lut_nodes_lay_out_a_technical_then_creative_stack_word_for_word() {
        let luts = TestLuts::build("cc4-record-layout", &[lut_b_cube(), lut_d_cube()]);
        let stack = [
            lut_node(1, "technical_lut", 1, &[("input_encoding_token", 1)]),
            creative_look(2, 2, 1, 5_000),
        ];
        let bytes = grade_buffer_bytes_with_luts(&stack, Some(luts.library()))
            .expect("a two-node LUT stack serializes");
        assert_eq!(bytes.len(), GRADE_HEADER_BYTES + 2 * GRADE_NODE_BYTES);
        assert_eq!(grade_header(&bytes, 0), 2);
        assert_eq!(
            grade_header(&bytes, 1),
            u32::try_from(2 * GRADE_NODE_WORDS).expect("record words fit a u32")
        );
        assert_eq!(grade_header(&bytes, 2), GRADE_ABI_VERSION);
        assert_eq!(grade_header(&bytes, 3), 0);
        let expected: [f32; 32] = [
            // technical_lut: kind 4, no payload, not bypassed, reserved
            4.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0, 0.0, //
            // creative_look: kind 5
            5.0, 0.0, 0.0, 0.0, //
            1.0, 0.5, 1.0, -0.5, -0.5, -0.5, 1.5, 1.5, 1.5, 3.0, 2.0, 0.0,
        ];
        for (word, want) in expected.into_iter().enumerate() {
            let observed = grade_word(&bytes, word);
            assert_eq!(
                observed.to_bits(),
                want.to_bits(),
                "word {word}: {observed} != {want}"
            );
        }
    }

    #[test]
    fn a_mixed_size_lut_stack_packs_one_atlas_and_each_node_reads_its_own_slot() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build(
            "cc4-mixed-slots",
            &[
                mapped_cube(2, |[r, g, b]| [r * 0.5, g * 0.5, b * 0.5]),
                mapped_cube(17, |[r, g, b]| [r, b, g]),
                mapped_cube(33, |[r, g, b]| [r * 4.0, g, b]),
                mapped_cube(65, |[r, g, b]| [r, g, b * 0.5]),
            ],
        );
        let stack = [
            creative_look(1, 1, 1, 10_000),
            creative_look(2, 2, 1, 10_000),
            creative_look(3, 3, 1, 10_000),
            creative_look(4, 4, 1, 10_000),
        ];

        let binding = compositor
            .lut_binding(&stack, Some(luts.library()))
            .expect("four bound LUT nodes fit the atlas");
        assert_eq!(binding.atlas.extent(), (65, 65, 2 + 17 + 33 + 65));
        assert_eq!(binding.atlas.extent().2, 117);
        assert_eq!(
            binding.atlas.slot_layout(),
            vec![(2, 0), (17, 2), (33, 19), (65, 52)]
        );

        let bytes = grade_buffer_bytes_with_luts(&stack, Some(luts.library()))
            .expect("four LUT nodes serialize");
        assert_eq!(grade_header(&bytes, 0), 4);
        let expected_slots: [(f32, f32); 4] = [(2.0, 0.0), (17.0, 2.0), (33.0, 19.0), (65.0, 52.0)];
        for (index, (size, z_origin)) in expected_slots.into_iter().enumerate() {
            let values = index * GRADE_NODE_WORDS + GRADE_NODE_VALUE_OFFSET;
            #[allow(clippy::cast_precision_loss)]
            let slot = index as f32;
            assert_eq!(grade_word(&bytes, values).to_bits(), slot.to_bits());
            assert_eq!(grade_word(&bytes, values + 9).to_bits(), size.to_bits());
            assert_eq!(
                grade_word(&bytes, values + 10).to_bits(),
                z_origin.to_bits()
            );
        }

        let frame = linear_frame([0.25, 0.75, 0.5]);
        let rendered = render_luts(&compositor, &frame, &stack, &luts);
        assert_solid_linear(&rendered, [0.5, 0.25, 0.1875], LINEAR_CPU_GPU_MAX);
        // A shader that read slot 0 four times would produce this instead.
        let all_slot_zero = [0.25 * 0.0625, 0.75 * 0.0625, 0.5 * 0.0625];
        for (observed, wrong) in first_rgb(&rendered).iter().zip(&all_slot_zero) {
            assert!(
                (observed - wrong).abs() > LINEAR_CPU_GPU_MAX,
                "the stack collapsed onto a single atlas slot"
            );
        }
    }

    #[test]
    fn the_lut_atlas_is_reused_until_the_slot_signature_changes() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-atlas-cache", &[lut_b_cube(), lut_d_cube()]);
        let stack = [creative_look(1, 1, 1, 10_000)];
        let first = compositor
            .lut_binding(&stack, Some(luts.library()))
            .expect("one bound node");
        let second = compositor
            .lut_binding(&stack, Some(luts.library()))
            .expect("one bound node");
        assert!(
            Arc::ptr_eq(&first.atlas, &second.atlas),
            "an unchanged slot signature must reuse the uploaded atlas"
        );

        let grown = [stack[0].clone(), creative_look(2, 2, 1, 10_000)];
        let rebuilt = compositor
            .lut_binding(&grown, Some(luts.library()))
            .expect("two bound nodes");
        assert!(
            !Arc::ptr_eq(&first.atlas, &rebuilt.atlas),
            "a changed slot signature must rebuild the atlas"
        );
        assert_eq!(first.atlas.slot_layout(), vec![(2, 0)]);
        assert_eq!(rebuilt.atlas.slot_layout(), vec![(2, 0), (3, 2)]);

        let again = compositor
            .lut_binding(&stack, Some(luts.library()))
            .expect("one bound node");
        assert!(Arc::ptr_eq(&first.atlas, &again.atlas));
    }

    #[test]
    fn the_atlas_cache_byte_budget_keeps_the_head_and_holds_the_bound() {
        const MIB: u64 = 1024 * 1024;

        // Exactly at the budget is kept; one byte over drops the tail.
        assert_eq!(atlas_cache_kept_entries(&[4 * MIB; 4], 16 * MIB), 4);
        assert_eq!(atlas_cache_kept_entries(&[4 * MIB; 4], 16 * MIB - 1), 3);

        let worst = u64::from(65_u32) * 65 * 325 * 16;
        let kept =
            atlas_cache_kept_entries(&[worst; LUT_ATLAS_CACHE_ENTRIES], LUT_ATLAS_CACHE_MAX_BYTES);
        assert_eq!(kept, 3);
        assert!(
            u64::try_from(kept).unwrap_or(u64::MAX) * worst <= LUT_ATLAS_CACHE_MAX_BYTES,
            "the retained bytes must fit the budget"
        );

        assert_eq!(atlas_cache_kept_entries(&[512 * MIB, MIB], 64 * MIB), 1);
        assert_eq!(atlas_cache_kept_entries(&[512 * MIB], 64 * MIB), 1);

        // A saturating sum cannot wrap a huge tail back under the budget.
        assert_eq!(atlas_cache_kept_entries(&[MIB, u64::MAX, MIB], 64 * MIB), 1);

        // An empty cache and a zero budget are both well defined.
        assert_eq!(atlas_cache_kept_entries(&[], LUT_ATLAS_CACHE_MAX_BYTES), 0);
        assert_eq!(atlas_cache_kept_entries(&[MIB, MIB], 0), 1);
    }

    #[test]
    fn atlas_cache_retains_its_sources_so_no_recycled_address_can_serve_a_stale_look() {
        let Some(compositor) = fallback() else {
            return;
        };
        let first = Arc::new(
            parse_cube_lut(&mapped_cube(2, |[r, g, b]| [r * 0.5, g, b]))
                .expect("the fixture lattice parses"),
        );
        let second = Arc::new(
            parse_cube_lut(&mapped_cube(2, |[r, g, b]| [r, g * 0.25, b]))
                .expect("the fixture lattice parses"),
        );
        assert_eq!(first.size, second.size, "same size, different samples");
        assert_ne!(first.rgba, second.rgba);

        let first_slots = [LutAtlasSlot {
            z_origin: 0,
            lut: Arc::clone(&first),
        }];
        // Ours plus the slot list's.
        assert_eq!(Arc::strong_count(&first), 2);
        let first_atlas = compositor
            .lut_atlas(&first_slots)
            .expect("the fixture atlas uploads");
        assert_eq!(
            Arc::strong_count(&first),
            3,
            "the cached atlas must hold a strong reference of its own"
        );
        assert!(Arc::ptr_eq(&first_atlas.retained_slots()[0], &first));

        drop(first_atlas);
        assert_eq!(Arc::strong_count(&first), 3);

        let second_slots = [LutAtlasSlot {
            z_origin: 0,
            lut: Arc::clone(&second),
        }];
        let second_atlas = compositor
            .lut_atlas(&second_slots)
            .expect("the fixture atlas uploads");
        assert!(Arc::ptr_eq(&second_atlas.retained_slots()[0], &second));
        assert_eq!(Arc::strong_count(&second), 3);

        let again = compositor
            .lut_atlas(&first_slots)
            .expect("the cached atlas is served");
        assert!(Arc::ptr_eq(&again.retained_slots()[0], &first));
        assert_eq!(
            Arc::strong_count(&first),
            3,
            "ours, the slot list, and the one the cached atlas holds"
        );

        for step in 0..32_u32 {
            #[allow(clippy::cast_precision_loss)]
            let scale = 1.0 / (step as f32 + 2.0);
            let fresh = Arc::new(
                parse_cube_lut(&mapped_cube(2, |[r, g, b]| [r * scale, g, b]))
                    .expect("the fixture lattice parses"),
            );
            assert!(!Arc::ptr_eq(&fresh, &first));
            assert!(!Arc::ptr_eq(&fresh, &second));
            let atlas = compositor
                .lut_atlas(&[LutAtlasSlot {
                    z_origin: 0,
                    lut: Arc::clone(&fresh),
                }])
                .expect("the fixture atlas uploads");
            let retained = &atlas.retained_slots()[0];
            assert!(
                Arc::ptr_eq(retained, &fresh),
                "a cache hit must be the very lattice that was asked for"
            );
            assert_eq!(retained.rgba, fresh.rgba);
        }
    }

    #[test]
    fn an_edited_lut_of_the_same_size_renders_its_new_samples() {
        let Some(compositor) = fallback() else {
            return;
        };
        let stack = [creative_look(1, 1, 1, 10_000)];
        let frame = linear_frame([0.5, 0.5, 0.5]);

        let before = TestLuts::build(
            "cc4-atlas-edit-before",
            &[mapped_cube(2, |[r, g, b]| [r * 0.5, g, b])],
        );
        let rendered_before = render_luts(&compositor, &frame, &stack, &before);
        assert_solid_linear(&rendered_before, [0.25, 0.5, 0.5], 2e-3);

        drop(before);
        let after = TestLuts::build(
            "cc4-atlas-edit-after",
            &[mapped_cube(2, |[r, g, b]| [r, g * 0.25, b])],
        );
        let rendered_after = render_luts(&compositor, &frame, &stack, &after);
        assert_solid_linear(&rendered_after, [0.5, 0.125, 0.5], 2e-3);
    }

    #[test]
    fn lut_b_renders_every_tetrahedral_branch_and_excludes_the_trilinear_value() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-lut-b-anchor", &[lut_b_cube()]);
        let node = [creative_look(1, 1, 1, 10_000)];
        // branch, input, expected
        let anchors: [(&str, [f32; 3], [f32; 3]); 6] = [
            ("f_r > f_g > f_b", [0.75, 0.5, 0.25], [0.5, 0.375, 0.25]),
            ("f_r > f_b > f_g", [0.75, 0.25, 0.5], [0.5, 0.25, 0.375]),
            ("f_b >= f_r > f_g", [0.5, 0.25, 0.75], [0.375, 0.25, 0.5]),
            ("f_b > f_g >= f_r", [0.25, 0.5, 0.75], [0.25, 0.375, 0.5]),
            ("f_g >= f_b > f_r", [0.25, 0.75, 0.5], [0.25, 0.5, 0.375]),
            ("tie: f_r == f_g == f_b", [0.5, 0.5, 0.5], [0.5, 0.5, 0.5]),
        ];
        for (branch, input, expected) in anchors {
            let rendered = render_luts(&compositor, &linear_frame(input), &node, &luts);
            for (channel, (observed, want)) in
                first_rgb(&rendered).iter().zip(&expected).enumerate()
            {
                assert!(
                    (observed - want).abs() <= LINEAR_CPU_GPU_MAX,
                    "{branch} at {input:?}, channel {channel}: {observed} != {want}"
                );
            }
        }

        let rendered = render_luts(&compositor, &linear_frame([0.75, 0.5, 0.25]), &node, &luts);
        let trilinear = [0.421_875, 0.296_875, 0.171_875];
        for (channel, (observed, wrong)) in first_rgb(&rendered).iter().zip(&trilinear).enumerate()
        {
            assert!(
                (observed - wrong).abs() > LINEAR_CPU_GPU_MAX,
                "channel {channel} matched the trilinear value {wrong}: {observed}"
            );
        }

        let v = |r: usize, g: usize, b: usize| -> [f64; 3] {
            if r == 1 && g == 1 && b == 1 {
                [1.0, 1.0, 1.0]
            } else {
                [
                    if r == 1 { 0.5 } else { 0.0 },
                    if g == 1 { 0.5 } else { 0.0 },
                    if b == 1 { 0.5 } else { 0.0 },
                ]
            }
        };
        let (c000, c100, c010, c110) = (v(0, 0, 0), v(1, 0, 0), v(0, 1, 0), v(1, 1, 0));
        let (c001, c101, c011, c111) = (v(0, 0, 1), v(1, 0, 1), v(0, 1, 1), v(1, 1, 1));
        let (fr, fg, fb) = (0.5_f64, 0.5_f64, 0.5_f64);
        let blend = |a: [f64; 3], p: [f64; 3], q: [f64; 3], r: [f64; 3]| {
            let mut out = [0.0; 3];
            for channel in 0..3 {
                out[channel] = a[channel] + fr * p[channel] + fg * q[channel] + fb * r[channel];
            }
            out
        };
        let difference = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let formulas = [
            blend(
                c000,
                difference(c100, c000),
                difference(c110, c100),
                difference(c111, c110),
            ),
            blend(
                c000,
                difference(c100, c000),
                difference(c111, c101),
                difference(c101, c100),
            ),
            blend(
                c000,
                difference(c101, c001),
                difference(c111, c101),
                difference(c001, c000),
            ),
            blend(
                c000,
                difference(c111, c011),
                difference(c011, c001),
                difference(c001, c000),
            ),
            blend(
                c000,
                difference(c111, c011),
                difference(c010, c000),
                difference(c011, c010),
            ),
            blend(
                c000,
                difference(c110, c010),
                difference(c010, c000),
                difference(c111, c110),
            ),
        ];
        #[allow(clippy::float_cmp)]
        for (index, formula) in formulas.iter().enumerate() {
            assert_eq!(*formula, [0.5, 0.5, 0.5], "tetrahedral formula {index}");
        }
    }

    #[test]
    fn lut_input_encodings_apply_enc_dec_and_use_the_signed_display_inverse() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build(
            "cc4-encodings",
            &[mapped_cube(17, |[r, g, b]| [r * 0.5, g * 0.5, b * 0.5])],
        );
        let frame = linear_frame([0.25, 0.25, 0.25]);

        let display = render_luts(
            &compositor,
            &frame,
            &[creative_look(1, 1, 0, 10_000)],
            &luts,
        );
        assert_solid_linear(&display, [0.075_672_66; 3], 1e-4);
        let linear = render_luts(
            &compositor,
            &frame,
            &[creative_look(2, 1, 1, 10_000)],
            &luts,
        );
        assert_solid_linear(&linear, [0.125; 3], LINEAR_CPU_GPU_MAX);
        assert!((first_rgb(&display)[0] - 0.125).abs() > 30.0 * LINEAR_CPU_GPU_MAX);
        let grade = render_luts(
            &compositor,
            &frame,
            &[creative_look(3, 1, 2, 10_000)],
            &luts,
        );
        assert_solid_linear(&grade, [0.075_738_66; 3], 1e-4);

        let negative = linear_frame([-0.25, -0.25, -0.25]);
        let rendered = render_luts(
            &compositor,
            &negative,
            &[creative_look(4, 1, 0, 10_000)],
            &luts,
        );
        assert_solid_linear(&rendered, [-0.25; 3], LINEAR_CPU_GPU_MAX);
        for observed in first_rgb(&rendered) {
            assert!(
                (observed - (-0.108_875_44)).abs() > LINEAR_CPU_GPU_MAX,
                "the node decoded with CC1's source decode: {observed}"
            );
        }
    }

    #[test]
    fn out_of_domain_excursions_are_restored_additively_not_clamped() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-out-of-domain", &[lut_d_cube()]);
        let node = [creative_look(1, 1, 1, 10_000)];

        let high = render_luts(&compositor, &linear_frame([2.0, 2.0, 2.0]), &node, &luts);
        assert_solid_linear(&high, [1.5, 1.5, 1.5], LINEAR_CPU_GPU_MAX);
        for observed in first_rgb(&high) {
            assert!(
                (observed - 1.0).abs() > LINEAR_CPU_GPU_MAX,
                "a pure clamp would have returned the boundary value 1.0"
            );
            assert!(
                (observed - 2.0).abs() > LINEAR_CPU_GPU_MAX,
                "the node must not be the identity outside the domain"
            );
        }

        // e = (-1, -1, -1) clamps to dmin (-0.5), whose lookup is (0, 0, 0).
        let low = render_luts(&compositor, &linear_frame([-1.0, -1.0, -1.0]), &node, &luts);
        assert_solid_linear(&low, [-0.5, -0.5, -0.5], LINEAR_CPU_GPU_MAX);
        for observed in first_rgb(&low) {
            assert!(
                observed.abs() > LINEAR_CPU_GPU_MAX,
                "a pure clamp would have returned 0.0"
            );
        }

        let inside = render_luts(&compositor, &linear_frame([0.5, 0.0, 1.0]), &node, &luts);
        assert_solid_linear(&inside, [0.25, 0.125, 0.625], LINEAR_CPU_GPU_MAX);
    }

    #[test]
    fn lut_mix_blends_in_linear_light_between_exact_endpoints() {
        // CC4 10.3.5 with LUT B at `x = (0.75, 0.5, 0.25)`.
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-mix", &[lut_b_cube()]);
        let frame = linear_frame([0.75, 0.5, 0.25]);

        let full = render_luts(
            &compositor,
            &frame,
            &[creative_look(1, 1, 1, 10_000)],
            &luts,
        );
        assert_solid_linear(&full, [0.5, 0.375, 0.25], LINEAR_CPU_GPU_MAX);

        let half = render_luts(&compositor, &frame, &[creative_look(1, 1, 1, 5_000)], &luts);
        assert_solid_linear(&half, [0.625, 0.437_5, 0.25], LINEAR_CPU_GPU_MAX);

        let none = render_luts(&compositor, &frame, &[creative_look(1, 1, 1, 0)], &luts);
        let removed = render_luts(&compositor, &frame, &[], &luts);
        assert_eq!(none.len(), removed.len());
        for (index, (left, right)) in none.iter().zip(&removed).enumerate() {
            assert_eq!(left.to_bits(), right.to_bits(), "channel {index}");
        }
    }

    #[test]
    fn a_linear_identity_lattice_is_bit_exact_on_the_gpu() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-identity", &[identity_cube(17)]);
        let node = [creative_look(1, 1, 1, 10_000)];
        for value in [0.0_f32, 0.0625, 0.25, 0.375, 0.5, 0.75, 0.9375, 1.0] {
            let frame = linear_frame([value, value * 0.5, 1.0 - value]);
            let through = render_luts(&compositor, &frame, &node, &luts);
            let baseline = render_luts(&compositor, &frame, &[], &luts);
            assert_eq!(through.len(), baseline.len());
            for (index, (left, right)) in through.iter().zip(&baseline).enumerate() {
                assert_eq!(
                    left.to_bits(),
                    right.to_bits(),
                    "value {value}, channel {index}: {left} != {right}"
                );
            }
        }
    }

    #[test]
    fn inactive_lut_nodes_are_never_written_and_take_no_atlas_slot() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build("cc4-inactive", &[lut_b_cube()]);
        let mut bypassed = creative_look(1, 1, 1, 10_000);
        bypassed
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        let neutral = creative_look(2, 1, 1, 0);
        let stack = [bypassed, neutral];

        let bytes = grade_buffer_bytes_with_luts(&stack, Some(luts.library()))
            .expect("inactive LUT nodes serialize");
        assert_eq!(grade_header(&bytes, 0), 0);
        assert_eq!(bytes.len(), GRADE_HEADER_BYTES + GRADE_NODE_BYTES);
        assert!(bytes[GRADE_HEADER_BYTES..].iter().all(|byte| *byte == 0));

        let binding = compositor
            .lut_binding(&stack, Some(luts.library()))
            .expect("an all-inactive stack binds the placeholder");
        assert_eq!(binding.atlas.slot_layout(), vec![(2, 0)]);
        assert!(!binding.legacy_enabled);

        let frame = linear_frame([0.75, 0.5, 0.25]);
        let with_nodes = render_luts(&compositor, &frame, &stack, &luts);
        let without = render_luts(&compositor, &frame, &[], &luts);
        assert_eq!(with_nodes.len(), without.len());
        for (index, (left, right)) in with_nodes.iter().zip(&without).enumerate() {
            assert_eq!(left.to_bits(), right.to_bits(), "channel {index}");
        }
    }

    #[test]
    fn a_fifth_active_lut_node_is_rejected() {
        let luts = TestLuts::build("cc4-slot-limit", &[lut_b_cube()]);
        let four = (0..4)
            .map(|index| creative_look(index + 1, 1, 1, 10_000))
            .collect::<Vec<_>>();
        assert!(grade_buffer_bytes_with_luts(&four, Some(luts.library())).is_ok());

        let mut five = four.clone();
        five.push(creative_look(5, 1, 1, 10_000));
        let error = grade_buffer_bytes_with_luts(&five, Some(luts.library()))
            .expect_err("a fifth active LUT node is rejected");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("too_many_lut_nodes:"),
            "unexpected message: {message}"
        );
        assert!(message.contains('5'), "unexpected message: {message}");
        assert!(message.contains('4'), "unexpected message: {message}");

        let mut bypassed_fifth = four;
        let mut fifth = creative_look(5, 1, 1, 10_000);
        fifth
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        bypassed_fifth.push(fifth);
        assert!(grade_buffer_bytes_with_luts(&bypassed_fifth, Some(luts.library())).is_ok());
    }

    #[test]
    fn an_unresolvable_lut_asset_fails_the_render_rather_than_dropping_the_look() {
        let luts = TestLuts::build("cc4-missing-asset", &[lut_b_cube()]);
        let dangling = [creative_look(1, 99, 1, 10_000)];
        let error = grade_buffer_bytes_with_luts(&dangling, Some(luts.library()))
            .expect_err("a dangling asset reference is rejected");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("missing_lut_asset:"),
            "unexpected message: {message}"
        );
        assert!(message.contains("creative_look"), "{message}");
        assert!(message.contains("99"), "{message}");

        // No library at all is the same failure, not a quiet identity.
        let bound = [creative_look(1, 1, 1, 10_000)];
        let error = grade_buffer_bytes_with_luts(&bound, None)
            .expect_err("an unpublished library is rejected");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("missing_lut_asset:"),
            "unexpected message: {message}"
        );

        let mut bypassed = creative_look(1, 99, 1, 10_000);
        bypassed
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        assert!(grade_buffer_bytes_with_luts(&[bypassed], None).is_ok());
    }

    #[test]
    fn a_legacy_cube_lut_and_a_managed_look_coexist_with_the_legacy_stage_last() {
        let Some(compositor) = fallback() else {
            return;
        };
        let luts = TestLuts::build(
            "cc4-legacy-coexist",
            &[mapped_cube(2, |[r, g, b]| [r * 0.5, g * 0.5, b * 0.5])],
        );
        let directory = TempDirectory::new("cc4-legacy-swap");
        let swap = directory.path("swap.cube");
        fs::write(
            &swap,
            "LUT_3D_SIZE 2\n\
             0 0 0\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1\n",
        )
        .expect("the legacy LUT is written");
        let legacy = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "cube_lut".to_owned(),
            parameters: BTreeMap::from([
                (
                    "path".to_owned(),
                    ParamValue::Text(swap.to_string_lossy().into_owned()),
                ),
                ("intensity_percent".to_owned(), ParamValue::Integer(100)),
            ]),
            keyframes: BTreeMap::new(),
        };
        let managed = creative_look(1, 1, 1, 10_000);

        let frame = linear_frame([0.25, 0.0, 0.0]);
        let managed_first = render_luts(
            &compositor,
            &frame,
            &[managed.clone(), legacy.clone()],
            &luts,
        );
        let legacy_first = render_luts(
            &compositor,
            &frame,
            &[legacy.clone(), managed.clone()],
            &luts,
        );
        assert_eq!(managed_first.len(), legacy_first.len());
        for (index, (left, right)) in managed_first.iter().zip(&legacy_first).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "vector order changed the result at channel {index}"
            );
        }

        assert_solid_linear(&managed_first, [0.0, 0.0, 0.125], LINEAR_CPU_GPU_MAX);
        let managed_only = render_luts(&compositor, &frame, std::slice::from_ref(&managed), &luts);
        assert_solid_linear(&managed_only, [0.125, 0.0, 0.0], LINEAR_CPU_GPU_MAX);
        let legacy_only = render_luts(&compositor, &frame, std::slice::from_ref(&legacy), &luts);
        assert_solid_linear(&legacy_only, [0.0, 0.0, 0.25], LINEAR_CPU_GPU_MAX);

        for order in [
            vec![managed.clone(), legacy.clone()],
            vec![legacy.clone(), managed.clone()],
        ] {
            let binding = compositor
                .lut_binding(&order, Some(luts.library()))
                .expect("legacy and managed coexist");
            assert_eq!(binding.atlas.slot_layout(), vec![(2, 0), (2, 2)]);
            assert_eq!(binding.legacy_z_origin, 2);
            assert!(binding.legacy_enabled);
        }
    }

    #[test]
    fn a_look_free_layer_binds_the_identity_placeholder() {
        let Some(compositor) = fallback() else {
            return;
        };
        let first = compositor
            .lut_binding(&[], None)
            .expect("an empty stack binds");
        assert_eq!(first.atlas.slot_layout(), vec![(2, 0)]);
        assert_eq!(first.atlas.extent(), (2, 2, 2));
        assert!(!first.legacy_enabled);
        let second = compositor
            .lut_binding(
                &[effect(1, "primary_correction", "exposure_milli_stops", 500)],
                None,
            )
            .expect("a look-free managed stack binds");
        assert!(
            Arc::ptr_eq(&first.atlas, &second.atlas),
            "look-free playback must not re-upload the placeholder every frame"
        );
    }

    #[test]
    fn masks_and_chroma_key_create_real_alpha_for_lower_layers() {
        let Some(compositor) = fallback() else {
            return;
        };
        let blue = solid(8, 8, [0, 0, 255, 255]);
        let red = solid(8, 8, [255, 0, 0, 255]);
        let mask = effect_with(
            1,
            "mask",
            &[
                ("shape_token", 2),
                ("width_percent", 50),
                ("height_percent", 50),
            ],
        );
        let output = compositor
            .render(
                (8, 8),
                &[
                    CompositorLayer {
                        frame: &blue,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &red,
                        effects: &[mask],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 4, 4), [255, 0, 0, 255], 3);
        assert_pixel_close(pixel(&output, 0, 0), [0, 0, 255, 255], 3);

        let green = solid(8, 8, [0, 255, 0, 255]);
        let key = effect_with(2, "chroma_key", &[("threshold_percent", 15)]);
        assert!(!legacy_stage_active(std::slice::from_ref(&key)));
        let output = compositor
            .render(
                (8, 8),
                &[
                    CompositorLayer {
                        frame: &blue,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &green,
                        effects: &[key],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 4, 4), [0, 0, 255, 255], 3);
    }

    /// Build a one-pixel-per-texel linear working frame.
    fn working(width: u32, height: u32, rgba: [f32; 4]) -> WorkingFrame {
        let pixels = std::iter::repeat_n(rgba, usize::try_from(width * height).unwrap())
            .flatten()
            .map(f16::from_f32)
            .collect::<Vec<_>>();
        WorkingFrame {
            width,
            height,
            pixels: Arc::new(pixels),
        }
    }

    #[test]
    fn chroma_key_alone_never_clamps_the_working_colour_it_passes_through() {
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let compositor = Compositor::new(gpu);

        let over_range = working(4, 4, [1.5, 0.2, 0.2, 1.0]);
        let key = effect_with(1, "chroma_key", &[("threshold_percent", 15)]);
        assert!(!legacy_stage_active(std::slice::from_ref(&key)));

        let keyed = compositor
            .render_working(
                (4, 4),
                &[CompositorLayer {
                    frame: &over_range,
                    effects: std::slice::from_ref(&key),
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("chroma-key working-surface readback")
            .pixels;
        let unkeyed = compositor
            .render_working(
                (4, 4),
                &[CompositorLayer {
                    frame: &over_range,
                    effects: &[],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("neutral working-surface readback")
            .pixels;

        assert!(
            keyed[0] > 1.4,
            "chroma_key clamped an over-range working value: {:?}",
            &keyed[0..4]
        );
        assert!(
            (keyed[3] - 1.0).abs() < 1e-3,
            "keyed alpha was {}",
            keyed[3]
        );
        for (index, (keyed_value, unkeyed_value)) in
            keyed.iter().zip(unkeyed.iter()).enumerate().take(16)
        {
            assert!(
                (keyed_value - unkeyed_value).abs() < 1e-3,
                "chroma_key changed channel {index}: {keyed_value} vs {unkeyed_value}"
            );
        }
    }

    /// CC1 5: only a genuine full-scale render at the document raster may
    /// claim `full_resolution`. Comparing rasters alone is not enough, because
    /// a proxy render of a document already at or below the proxy bound comes
    /// back at exactly the document raster.
    #[test]
    fn monitor_proof_claims_full_resolution_only_for_a_full_scale_render() {
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let proxy = RenderScale::Proxy { max_width: 1280 };
        assert_eq!(proxy.output_resolution((640, 360)), (640, 360));
        assert!(
            !gpu.monitor_proof_metadata_for(proxy, (640, 360), (640, 360))
                .full_resolution,
            "a proxy render must never claim the full raster"
        );
        assert!(
            gpu.monitor_proof_metadata_for(RenderScale::FullResolution, (640, 360), (640, 360))
                .full_resolution
        );
        assert!(
            !gpu.monitor_proof_metadata_for(RenderScale::FullResolution, (320, 180), (640, 360))
                .full_resolution,
            "a short render must never claim the full raster"
        );
    }

    /// CC1 2.2.4: keying does not change the colour of pixels it keeps. A kept
    /// pixel with a NEGATIVE working channel is the sharp case: the old
    /// `max(0.0, ...)` spill clamp reduced to `max(0.0, g)` at `key_alpha == 1`
    /// and quietly crushed the sign.
    #[test]
    fn chroma_key_keeps_a_negative_green_working_value_bit_identical() {
        let Some(compositor) = fallback() else {
            return;
        };

        let negative_green = working(4, 4, [0.3, -0.05, 0.2, 1.0]);
        let key = effect_with(1, "chroma_key", &[("threshold_percent", 15)]);
        assert!(!legacy_stage_active(std::slice::from_ref(&key)));

        let keyed = compositor
            .render_working(
                (4, 4),
                &[CompositorLayer {
                    frame: &negative_green,
                    effects: std::slice::from_ref(&key),
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("chroma-key working-surface readback")
            .pixels;
        let unkeyed = compositor
            .render_working(
                (4, 4),
                &[CompositorLayer {
                    frame: &negative_green,
                    effects: &[],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("neutral working-surface readback")
            .pixels;

        assert!(
            keyed[1] < 0.0,
            "chroma_key crushed a negative working green to {}",
            keyed[1]
        );
        assert!(
            keyed[0] > 0.29,
            "the pixel should be fully kept, red was {}",
            keyed[0]
        );
        for (index, (keyed_value, unkeyed_value)) in
            keyed.iter().zip(unkeyed.iter()).enumerate().take(16)
        {
            assert_eq!(
                keyed_value.to_bits(),
                unkeyed_value.to_bits(),
                "chroma_key changed channel {index}: {keyed_value} vs {unkeyed_value}"
            );
        }
    }

    /// An edge pixel keeps the pre-CC1 DISPLAY-CODED spill strength. Moving the
    /// dominance into linear light would silently restrengthen spill in every
    /// project that was keyed before CC1, so the expected value below is
    /// written out from the display-space formula by hand.
    #[test]
    fn chroma_key_edge_pixel_gets_the_display_coded_spill_amount() {
        const EXPECTED_KEY_ALPHA: f32 = 0.132_483_8;
        const EXPECTED_GREEN_LINEAR: f32 = 0.080_793_0;
        const EXPECTED_RED: f32 = 0.05 * EXPECTED_KEY_ALPHA;
        const EXPECTED_GREEN: f32 = EXPECTED_GREEN_LINEAR * EXPECTED_KEY_ALPHA;
        const LINEAR_DOMINANCE_GREEN: f32 = 0.109_62 * EXPECTED_KEY_ALPHA;

        let Some(compositor) = fallback() else {
            return;
        };

        let edge = working(4, 4, [0.05, 0.5, 0.05, 1.0]);
        let key = effect_with(
            1,
            "chroma_key",
            &[
                ("threshold_percent", 50),
                ("softness_percent", 100),
                ("spill_percent", 100),
            ],
        );
        let keyed = compositor
            .render_working(
                (4, 4),
                &[CompositorLayer {
                    frame: &edge,
                    effects: std::slice::from_ref(&key),
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .expect("chroma-key edge working-surface readback")
            .pixels;

        let [red, green, blue, ..] = keyed[0..4] else {
            panic!("four channels");
        };
        assert!(
            (red - EXPECTED_RED).abs() < 2.0e-4,
            "edge red was {red}, expected {EXPECTED_RED}"
        );
        assert!(
            (blue - EXPECTED_RED).abs() < 2.0e-4,
            "spill suppression changed blue: {blue}"
        );
        assert!(
            (green - EXPECTED_GREEN).abs() < 2.0e-4,
            "edge green was {green}, expected {EXPECTED_GREEN} (linear-dominance spill would give {LINEAR_DOMINANCE_GREEN})"
        );
    }

    /// The compositor must not keep a private opinion about which effects run
    /// in the legacy display-coded shader branch: core owns the classification
    /// that QA, delivery conformance, and the inspector already report.
    #[test]
    fn legacy_shader_routing_agrees_with_core_effect_classification() {
        let mut routed = Vec::new();
        for descriptor in EFFECT_DESCRIPTORS {
            let candidate = effect_with(1, descriptor.name, &[]);
            let active = legacy_stage_active(std::slice::from_ref(&candidate));
            assert_eq!(
                active,
                kinewright_core::effect_compatibility_stage(descriptor.name).is_some(),
                "{} routes to the legacy branch as {active} but core disagrees",
                descriptor.name
            );
            if active {
                routed.push(descriptor.name);
            }
        }
        routed.sort_unstable();
        assert_eq!(
            routed,
            [
                "brightness",
                "contrast",
                "cube_lut",
                "look_lut",
                "saturation"
            ]
        );
    }

    /// The pool is a reuse optimization, so it must be bounded by the memory it
    /// actually holds, not by a texture count that says nothing at 4K.
    #[test]
    fn texture_pool_holds_its_byte_budget_and_keeps_the_hot_shape() {
        let Some(compositor) = fallback() else {
            return;
        };
        let raw = || {
            compositor
                .gpu
                .device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("texture pool budget probe"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: OUTPUT_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
        };
        let placeholder = || compositor.gpu.charge_texture(raw());
        let shape = |index: u32| TexturePoolKey {
            width: 3_840 - index,
            height: 2_160,
            format: OUTPUT_FORMAT,
            drawn: false,
        };
        assert!(texture_pool_bytes(shape(0)) * 4 <= TEXTURE_POOL_MAX_BYTES);
        assert!(texture_pool_bytes(shape(0)) * 5 > TEXTURE_POOL_MAX_BYTES);

        let mut pool = TexturePool::default();
        let shapes = (0..6_u32).map(shape).collect::<Vec<_>>();
        for key in &shapes {
            // One frame at this shape returns two layer textures.
            pool.store(*key, placeholder());
            pool.store(*key, placeholder());
            pool.evict(std::slice::from_ref(key));
            assert!(
                pool.bytes <= TEXTURE_POOL_MAX_BYTES,
                "pool held {} bytes after shape {}x{}",
                pool.bytes,
                key.width,
                key.height
            );
            assert!(pool.shapes.len() <= TEXTURE_POOL_MAX_SHAPES);
            assert!(
                pool.shapes
                    .get(key)
                    .is_some_and(|textures| !textures.is_empty()),
                "the hot shape was evicted"
            );
        }
        assert!(pool.take(*shapes.last().expect("six shapes")).is_some());

        let mut pool = TexturePool::default();
        let key = shape(0);
        for _ in 0..(TEXTURE_POOL_MAX_PER_SHAPE + 3) {
            pool.store(key, placeholder());
        }
        assert_eq!(pool.shapes[&key].len(), TEXTURE_POOL_MAX_PER_SHAPE);
        pool.evict(std::slice::from_ref(&key));
        assert!(pool.bytes <= TEXTURE_POOL_MAX_BYTES);
        assert!(
            !pool.shapes[&key].is_empty(),
            "trimming must not empty the only shape"
        );
    }

    #[test]
    fn layer_textures_are_recycled_without_leaking_pixels_between_frames() {
        let Some(compositor) = fallback() else {
            return;
        };
        let pooled = |compositor: &Compositor| -> usize {
            compositor
                .texture_pool
                .lock()
                .expect("texture pool lock")
                .shapes
                .values()
                .map(Vec::len)
                .sum()
        };

        assert_eq!(pooled(&compositor), 0);
        let red = solid(4, 4, [255, 0, 0, 255]);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &red,
                    effects: &[],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 0, 0), [255, 0, 0, 255], 2);
        assert_eq!(pooled(&compositor), 1, "the layer texture was not recycled");

        // The recycled texture is fully overwritten, so no red survives.
        let blue = solid(4, 4, [0, 0, 255, 255]);
        let output = compositor
            .render(
                (4, 4),
                &[CompositorLayer {
                    frame: &blue,
                    effects: &[],
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 0, 0), [0, 0, 255, 255], 2);
        assert_eq!(pooled(&compositor), 1, "the pool grew for one reused shape");

        // Two layers of the same shape need two distinct live textures.
        let output = compositor
            .render(
                (4, 4),
                &[
                    CompositorLayer {
                        frame: &red,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &blue,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 0, 0), [0, 0, 255, 255], 2);
        assert_eq!(pooled(&compositor), 2);

        for width in 1..=(u32::try_from(TEXTURE_POOL_MAX_SHAPES).unwrap() + 4) {
            let frame = solid(width, 2, [8, 8, 8, 255]);
            compositor
                .render(
                    (4, 4),
                    &[CompositorLayer {
                        frame: &frame,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    }],
                )
                .unwrap();
        }
        let shapes = compositor
            .texture_pool
            .lock()
            .expect("texture pool lock")
            .shapes
            .len();
        assert!(
            shapes <= TEXTURE_POOL_MAX_SHAPES,
            "texture pool retained {shapes} shapes"
        );
    }

    #[test]
    fn chroma_key_still_composites_after_an_active_legacy_display_stage() {
        let Some(compositor) = fallback() else {
            return;
        };
        let blue = solid(8, 8, [0, 0, 255, 255]);
        let green = solid(8, 8, [0, 255, 0, 255]);
        let effects = [
            effect(1, "saturation", "percent", 0),
            effect_with(2, "chroma_key", &[("threshold_percent", 15)]),
        ];
        assert!(legacy_stage_active(&effects));
        let output = compositor
            .render(
                (8, 8),
                &[
                    CompositorLayer {
                        frame: &blue,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &green,
                        effects: &effects,
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(pixel(&output, 4, 4), [0, 0, 255, 255], 3);
    }

    #[test]
    fn z_order_and_crossfade_alpha_blend_bottom_to_top() {
        let Some(compositor) = fallback() else {
            return;
        };
        let red = solid(2, 2, [255, 0, 0, 255]);
        let blue = solid(2, 2, [0, 0, 255, 255]);
        let output = compositor
            .render(
                (2, 2),
                &[
                    CompositorLayer {
                        frame: &red,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &blue,
                        effects: &[],
                        transition: TransitionRenderParams {
                            alpha: 0.5,
                            ..TransitionRenderParams::default()
                        },
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [180, 0, 180, 255], 3);

        for (name, fade_white, expected) in [
            ("fade_from_black", 0.0, [0, 0, 180, 255]),
            ("fade_from_white", 1.0, [180, 180, 255, 255]),
        ] {
            let output = compositor
                .render(
                    (2, 2),
                    &[
                        CompositorLayer {
                            frame: &red,
                            effects: &[],
                            transition: TransitionRenderParams::default(),
                            mode: LayerMode::NORMAL,
                        },
                        CompositorLayer {
                            frame: &blue,
                            effects: &[],
                            transition: TransitionRenderParams {
                                alpha: 1.0,
                                fade_mix: 0.5,
                                fade_white,
                                ..TransitionRenderParams::default()
                            },
                            mode: LayerMode::NORMAL,
                        },
                    ],
                )
                .unwrap();
            assert_pixel_close(&output.rgba[0..4], expected, 2);
            assert_eq!(output.rgba[3], 255, "{name} must occlude lower layers");
        }
    }

    #[test]
    fn rasterized_title_is_composited_by_the_existing_layer_pipeline() {
        let Some(compositor) = fallback() else {
            return;
        };
        let background = solid(320, 180, [12, 18, 24, 255]);
        let title = crate::title::TitleRasterizer::new()
            .rasterize(
                &Title {
                    text: "Kinewright".into(),
                    ..Title::default()
                },
                (320, 180),
            )
            .unwrap();
        let output = compositor
            .render(
                (320, 180),
                &[
                    CompositorLayer {
                        frame: &background,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                    CompositorLayer {
                        frame: &title,
                        effects: &[],
                        transition: TransitionRenderParams::default(),
                        mode: LayerMode::NORMAL,
                    },
                ],
            )
            .unwrap();
        assert_pixel_close(&output.rgba[0..4], [12, 18, 24, 255], 2);
        assert!(
            output
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] != [12, 18, 24]),
            "title layer did not change any compositor output pixels"
        );
    }

    /// CC5 3.1's word map, written out by hand.
    ///
    /// Every word is a literal derived from the stored integer by the unit
    /// conversion the contract states, so a silent reordering of the block —
    /// which the shader would happily read as a different matte — fails here
    /// rather than as a wrong picture.
    #[test]
    #[allow(clippy::float_cmp)]
    fn matte_block_layout_is_the_cc5_word_map() {
        let node = with_matte(
            wheels(1, &[("gain_master_thousandths", 1_500)]),
            &[
                ("matte_window_count", 1),
                ("matte_combine_token", 1),
                ("matte_invert", 1),
                ("matte_mix_basis_points", 6_000),
                ("matte_qualifier_enabled", 1),
                ("matte_hue_center_centidegrees", 3_000),
                ("matte_hue_width_centidegrees", 1_500),
                ("matte_hue_softness_centidegrees", 500),
                ("matte_saturation_low_basis_points", 2_000),
                ("matte_saturation_high_basis_points", 9_000),
                ("matte_saturation_softness_basis_points", 500),
                ("matte_luma_low_basis_points", 1_000),
                ("matte_luma_high_basis_points", 8_000),
                ("matte_luma_softness_basis_points", 250),
                ("matte_window0_shape_token", 1),
                ("matte_window0_center_x_basis_points", 3_000),
                ("matte_window0_center_y_basis_points", 7_000),
                ("matte_window0_half_width_basis_points", 1_250),
                ("matte_window0_half_height_basis_points", 2_000),
                ("matte_window0_rotation_centidegrees", 4_500),
                ("matte_window0_feather_basis_points", 1_000),
                ("matte_window0_invert", 1),
            ],
        );
        let bytes = grade_buffer_bytes_for(std::slice::from_ref(&node), None, (64, 36), None)
            .expect("a wheels node with a matte serializes");

        assert_eq!(grade_header(&bytes, 0), 1);
        assert_eq!(grade_header(&bytes, 1), 16);
        assert_eq!(grade_header(&bytes, 2), 3);
        assert_eq!(grade_header(&bytes, 3), 0);
        assert_eq!(matte_base(&bytes, 0), 16);
        assert_eq!(
            bytes.len(),
            GRADE_HEADER_BYTES + (16 + MATTE_BLOCK_WORDS) * 4
        );

        for channel in 0..3 {
            assert_eq!(grade_word(&bytes, GRADE_NODE_VALUE_OFFSET + channel), 1.5);
            assert_eq!(
                grade_word(&bytes, GRADE_NODE_VALUE_OFFSET + 3 + channel),
                0.0
            );
            assert_eq!(
                grade_word(&bytes, GRADE_NODE_VALUE_OFFSET + 6 + channel),
                1.0
            );
        }

        let word = |index: usize| matte_word(&bytes, 0, index);
        assert_eq!(word(0), 1.0, "window_count");
        assert_eq!(word(1), 1.0, "combine_token: intersection");
        assert_eq!(word(2), 1.0, "qualifier_enabled");
        assert_eq!(word(3), 1.0, "matte_invert");
        assert_eq!(word(4), 0.6, "matte_mix 6000 bp");
        // `a = W / H` is host supplied, never sniffed from the texture.
        assert_eq!(word(5), 64.0_f32 / 36.0_f32, "raster_aspect");
        assert_eq!(word(5), 16.0_f32 / 9.0_f32);
        assert_eq!(word(6), 30.0, "hue_center 3000 cd");
        assert_eq!(word(7), 15.0, "hue_width 1500 cd");
        assert_eq!(word(8), 5.0, "hue_softness 500 cd");
        assert_eq!(word(9), 0.2, "sat_low");
        assert_eq!(word(10), 0.9, "sat_high");
        assert_eq!(word(11), 0.05, "sat_softness");
        assert_eq!(word(12), 0.1, "luma_low");
        assert_eq!(word(13), 0.8, "luma_high");
        assert_eq!(word(14), 0.025, "luma_softness");
        assert_eq!(word(15), 0.0, "reserved");

        assert_eq!(MATTE_WINDOW_BASE_WORD, 16);
        assert_eq!(word(16), 1.0, "shape: rect");
        assert_eq!(word(17), 0.3, "cx");
        assert_eq!(word(18), 0.7, "cy");
        assert_eq!(word(19), 0.125, "hw");
        assert_eq!(word(20), 0.2, "hh");
        assert_eq!(word(21).to_bits(), 0x3f35_04f3, "cosT");
        assert_eq!(word(22).to_bits(), 0x3f35_04f3, "sinT");
        assert_eq!(word(21), 0.707_106_77_f32);
        assert_eq!(word(23), 0.1, "feather");
        assert_eq!(word(24), 1.0, "per-window invert");
        for reserved in 25..28 {
            assert_eq!(word(reserved), 0.0, "window 0 reserved word {reserved}");
        }
        // Windows at index >= window_count are written as zeros.
        for index in 28..MATTE_BLOCK_WORDS {
            assert_eq!(word(index), 0.0, "inactive window word {index}");
        }
    }

    /// CC5 2.6 / 3.1: `v11 == 0` whenever the node carries no live matte, and
    /// `technical_lut` can never carry one at all.
    #[test]
    #[allow(clippy::float_cmp)]
    fn matte_offset_is_zero_without_a_live_matte() {
        let plain = wheels(1, &[("gain_master_thousandths", 1_500)]);
        let bytes = grade_buffer_bytes_for(std::slice::from_ref(&plain), None, (64, 36), None)
            .expect("a matte-free wheels node serializes");
        assert_eq!(grade_word(&bytes, GRADE_NODE_MATTE_OFFSET_WORD), 0.0);
        assert_eq!(bytes.len(), GRADE_HEADER_BYTES + 16 * 4);

        // The master switch off ignores every other matte control.
        let mut disabled = with_matte(plain.clone(), &[("matte_window_count", 2)]);
        disabled
            .parameters
            .insert("matte_enabled".to_owned(), ParamValue::Integer(0));
        let disabled_bytes =
            grade_buffer_bytes_for(std::slice::from_ref(&disabled), None, (64, 36), None)
                .expect("a disabled matte serializes");
        assert_eq!(disabled_bytes, bytes, "an inactive matte writes no block");

        let vacuous = with_matte(plain, &[("matte_mix_basis_points", 10_000)]);
        let vacuous_bytes =
            grade_buffer_bytes_for(std::slice::from_ref(&vacuous), None, (64, 36), None)
                .expect("a vacuous matte serializes");
        assert_eq!(vacuous_bytes, bytes);

        let luts = TestLuts::build("cc5-technical-lut-matte", &[lut_b_cube()]);
        let technical = with_matte(
            effect_with(
                7,
                "technical_lut",
                &[("lut_asset_id", 1), ("mix_basis_points", 10_000)],
            ),
            &[("matte_window_count", 1), ("matte_mix_basis_points", 2_500)],
        );
        let technical_bytes = grade_buffer_bytes_for(
            std::slice::from_ref(&technical),
            Some(luts.library()),
            (64, 36),
            None,
        )
        .expect("a technical LUT node serializes against its library");
        assert_eq!(
            grade_header(&technical_bytes, 0),
            1,
            "the LUT node is active"
        );
        assert_eq!(
            grade_word(&technical_bytes, GRADE_NODE_MATTE_OFFSET_WORD),
            0.0,
            "v11 is always zero on a technical_lut record"
        );
        assert!(color_node_inactive_reason(&technical).is_none());
    }

    /// CC5 8.1: a pre-CC5 document renders bit-identically.
    ///
    /// The provable form of "before and after": a stack that stores no
    /// `matte_*` parameter and the same stack carrying a *disabled* matte
    /// serialize to the same bytes and render to the same `to_bits` — because
    /// 2.5.4 makes the shader skip the blend entirely rather than multiplying
    /// by a coverage of 1.
    #[test]
    fn a_pre_cc5_document_renders_bit_identically() {
        let Some(compositor) = fallback() else {
            return;
        };
        let frame = cc5_field_raster();
        let pre_cc5 = vec![
            wheels(
                1,
                &[
                    ("gain_master_thousandths", 1_500),
                    ("lift_master_basis_points", 200),
                ],
            ),
            curves(2, "master", &[(0, 0), (5_000, 6_000), (10_000, 10_000)]),
        ];
        let with_disabled = pre_cc5
            .iter()
            .cloned()
            .map(|effect| {
                let mut effect = with_matte(
                    effect,
                    &[
                        ("matte_window_count", 2),
                        ("matte_qualifier_enabled", 1),
                        ("matte_mix_basis_points", 3_000),
                    ],
                );
                effect
                    .parameters
                    .insert("matte_enabled".to_owned(), ParamValue::Integer(0));
                effect
            })
            .collect::<Vec<_>>();

        let before = grade_buffer_bytes_for(&pre_cc5, None, (64, 36), None).expect("pre-CC5 stack");
        let after =
            grade_buffer_bytes_for(&with_disabled, None, (64, 36), None).expect("disabled matte");
        assert_eq!(before, after, "an inactive matte changes no buffer byte");

        let baseline = render_linear(&compositor, &frame, &pre_cc5);
        let rendered = render_linear(&compositor, &frame, &with_disabled);
        assert_eq!(baseline.len(), 64 * 36 * 4);
        for (index, (a, b)) in baseline.iter().zip(rendered.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "channel {index} moved: {a} vs {b}"
            );
        }
    }

    /// CC5 9.2.1, the central gate: exactly the pixels inside the window
    /// change, and every pixel outside is `to_bits`-identical to the render
    /// with no node at all.
    #[test]
    fn matte_containment_changes_only_inside_pixels() {
        let Some(compositor) = fallback() else {
            return;
        };
        assert_matte_containment(&compositor);
    }

    fn assert_matte_containment(compositor: &Compositor) {
        let frame = cc5_field_raster();
        let inside = |x: usize, y: usize| (16..=47).contains(&x) && (9..=26).contains(&y);
        let mut expected_inside = 0_usize;
        for y in 0..36 {
            for x in 0..64 {
                if inside(x, y) {
                    expected_inside += 1;
                }
            }
        }
        assert_eq!(expected_inside, 576);
        assert_eq!(2304 - expected_inside, 1728);

        let window = [
            ("matte_window_count", 1),
            ("matte_window0_shape_token", 1),
            ("matte_window0_center_x_basis_points", 5_000),
            ("matte_window0_center_y_basis_points", 5_000),
            ("matte_window0_half_width_basis_points", 2_500),
            ("matte_window0_half_height_basis_points", 2_500),
            ("matte_window0_feather_basis_points", 0),
        ];
        let node = with_matte(wheels(1, &[("gain_master_thousandths", 1_500)]), &window);
        let mut inverted = node.clone();
        inverted
            .parameters
            .insert("matte_invert".to_owned(), ParamValue::Integer(1));

        let baseline = render_linear(compositor, &frame, &[]);
        let matted = render_linear(compositor, &frame, std::slice::from_ref(&node));
        let complement = render_linear(compositor, &frame, std::slice::from_ref(&inverted));

        let mut changed = 0_usize;
        let mut complement_changed = 0_usize;
        for y in 0..36_usize {
            for x in 0..64_usize {
                let pixel = (y * 64 + x) * 4;
                let rgb_changed =
                    (0..3).any(|c| baseline[pixel + c].to_bits() != matted[pixel + c].to_bits());
                let rgb_changed_inv = (0..3)
                    .any(|c| baseline[pixel + c].to_bits() != complement[pixel + c].to_bits());
                if inside(x, y) {
                    assert!(rgb_changed, "inside pixel ({x}, {y}) did not change");
                    for c in 0..3 {
                        assert_eq!(
                            baseline[pixel + c].to_bits(),
                            complement[pixel + c].to_bits(),
                            "inverted matte moved inside pixel ({x}, {y}) channel {c}"
                        );
                    }
                    changed += 1;
                } else {
                    for c in 0..3 {
                        assert_eq!(
                            baseline[pixel + c].to_bits(),
                            matted[pixel + c].to_bits(),
                            "outside pixel ({x}, {y}) channel {c} moved"
                        );
                    }
                    assert!(
                        rgb_changed_inv,
                        "inverted matte left outside pixel ({x}, {y}) unchanged"
                    );
                    complement_changed += 1;
                }
                // CC1 2.2.4: no CC5 code path writes alpha.
                assert_eq!(baseline[pixel + 3].to_bits(), matted[pixel + 3].to_bits());
                assert_eq!(
                    baseline[pixel + 3].to_bits(),
                    complement[pixel + 3].to_bits()
                );
            }
        }
        assert_eq!(changed, 576);
        assert_eq!(complement_changed, 1728);
    }

    /// CC5 2.5.5: at exactly zero coverage the node's transform is not
    /// blended in, so `-0.0` keeps its sign bit and a non-finite node output
    /// cannot poison a pixel the matte never selected. MO2 ME11: the
    /// non-finite output inside the matte now refuses the frame typed (R10),
    /// so the outside identity is read off a finite grade.
    #[test]
    fn zero_coverage_is_an_exact_identity() {
        let Some(compositor) = fallback() else {
            return;
        };
        assert_zero_coverage_identity(&compositor);
    }

    fn assert_zero_coverage_identity(compositor: &Compositor) {
        let mut pixels = Vec::with_capacity(64 * 36 * 4);
        for _ in 0..(64 * 36) {
            pixels.push(f16::from_f32(-0.0));
            pixels.push(f16::from_f32(4.0));
            pixels.push(f16::from_f32(-0.25));
            pixels.push(f16::from_f32(1.0));
        }
        let frame = WorkingFrame {
            width: 64,
            height: 36,
            pixels: Arc::new(pixels),
        };
        let extreme = [
            ("gain_master_thousandths", 4_000),
            ("gain_red_thousandths", 4_000),
            ("gain_green_thousandths", 4_000),
            ("gain_blue_thousandths", 4_000),
            ("gamma_master_thousandths", 4_000),
            ("gamma_red_thousandths", 4_000),
            ("gamma_green_thousandths", 4_000),
            ("gamma_blue_thousandths", 4_000),
        ];
        let node = with_matte(
            wheels(1, &extreme),
            &[
                ("matte_window_count", 1),
                ("matte_window0_center_x_basis_points", 5_000),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 2_500),
                ("matte_window0_half_height_basis_points", 2_500),
            ],
        );
        let extreme_render = compositor.render_working(
            (frame.width, frame.height),
            &[CompositorLayer {
                frame: &frame,
                effects: std::slice::from_ref(&node),
                transition: TransitionRenderParams::default(),
                mode: LayerMode::NORMAL,
            }],
        );
        assert!(
            matches!(
                extreme_render,
                Err(MediaError::NonFiniteRender { layer: 0, .. })
            ),
            "the non-finite node output inside the matte must refuse typed"
        );
        let finite = with_matte(
            wheels(1, &[("gain_master_thousandths", 1_500)]),
            &[
                ("matte_window_count", 1),
                ("matte_window0_center_x_basis_points", 5_000),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 2_500),
                ("matte_window0_half_height_basis_points", 2_500),
            ],
        );
        let baseline = render_linear(compositor, &frame, &[]);
        let matted = render_linear(compositor, &frame, std::slice::from_ref(&finite));
        let inside = |x: usize, y: usize| (16..=47).contains(&x) && (9..=26).contains(&y);
        let mut saw_changed = false;
        let mut saw_negative_zero = false;
        for y in 0..36_usize {
            for x in 0..64_usize {
                let pixel = (y * 64 + x) * 4;
                if inside(x, y) {
                    saw_changed |= matted[pixel + 1].to_bits() != baseline[pixel + 1].to_bits();
                } else {
                    for c in 0..4 {
                        assert_eq!(
                            baseline[pixel + c].to_bits(),
                            matted[pixel + c].to_bits(),
                            "outside pixel ({x}, {y}) channel {c} moved"
                        );
                    }
                    assert_eq!(
                        matted[pixel + 2].to_bits(),
                        (-0.25_f32).to_bits(),
                        "a negative value did not survive outside the matte at ({x}, {y})"
                    );
                    saw_negative_zero = true;
                }
            }
        }
        assert!(saw_changed, "the finite grade must move the inside pixels");
        assert!(
            saw_negative_zero,
            "the fixture must exercise outside pixels"
        );
    }

    /// CC5 9.2.2: hand-counted window geometry, read straight off the matte
    /// render at `feather = 0`, so every code is an exact `0` or `255`.
    ///
    /// The rotated case is the aspect gate: without the `a = W / H`
    /// correction a 45 degree rotation on a 16:9 raster shears the window into
    /// a parallelogram and the covered set stops being symmetric under
    /// `(dx, dy) -> (dy, dx)`.
    #[test]
    #[allow(clippy::float_cmp)]
    fn matte_window_geometry_anchors() {
        let Some(compositor) = fallback() else {
            return;
        };
        assert_matte_window_geometry(&compositor);
    }

    fn assert_matte_window_geometry(compositor: &Compositor) {
        let frame = uniform_frame(64, 36, [0.25, 0.5, 0.75]);
        let square = |extra: &[(&str, i64)]| {
            let mut parameters = vec![
                ("matte_window_count", 1),
                ("matte_window0_center_x_basis_points", 5_000),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 1_125),
                ("matte_window0_half_height_basis_points", 2_000),
                ("matte_window0_feather_basis_points", 0),
            ];
            parameters.extend_from_slice(extra);
            with_matte(
                wheels(1, &[("gain_master_thousandths", 1_500)]),
                &parameters,
            )
        };
        let covered = |coverage: &[u8]| {
            for (index, code) in coverage.iter().enumerate() {
                assert!(
                    *code == 0 || *code == 255,
                    "feather 0 must be an exact step, pixel {index} read {code}"
                );
            }
            coverage
                .iter()
                .enumerate()
                .filter(|(_, code)| **code == 255)
                .map(|(index, _)| (index % 64, index / 64))
                .collect::<Vec<_>>()
        };

        let axis_aligned = render_coverage(
            compositor,
            &frame,
            std::slice::from_ref(&square(&[("matte_window0_shape_token", 1)])),
            1,
        )
        .expect("axis-aligned rect coverage");
        let axis_set = covered(&axis_aligned);
        assert_eq!(axis_set.len(), 196);

        let rotated = render_coverage(
            compositor,
            &frame,
            std::slice::from_ref(&square(&[
                ("matte_window0_shape_token", 1),
                ("matte_window0_rotation_centidegrees", 4_500),
            ])),
            1,
        )
        .expect("rotated rect coverage");
        let rotated_set = covered(&rotated);
        assert_eq!(rotated_set.len(), 220);
        // Symmetric under (dx, dy) -> (dy, dx), i.e. (x, y) -> (y + 14, x - 14).
        for (x, y) in &rotated_set {
            let mirrored = (y + 14, x.wrapping_sub(14));
            assert!(
                rotated_set.contains(&mirrored),
                "the rotated window is not symmetric at ({x}, {y}); the aspect \
                 correction was not applied"
            );
        }

        let ellipse = render_coverage(
            compositor,
            &frame,
            std::slice::from_ref(&square(&[("matte_window0_shape_token", 2)])),
            1,
        )
        .expect("ellipse coverage");
        let ellipse_set = covered(&ellipse);
        assert_eq!(ellipse_set.len(), 164);
        let min_x = ellipse_set.iter().map(|(x, _)| *x).min().expect("coverage");
        let max_x = ellipse_set.iter().map(|(x, _)| *x).max().expect("coverage");
        let min_y = ellipse_set.iter().map(|(_, y)| *y).min().expect("coverage");
        let max_y = ellipse_set.iter().map(|(_, y)| *y).max().expect("coverage");
        assert_eq!((max_x - min_x + 1, max_y - min_y + 1), (14, 14));
        // Circular in pixels: `hw * a` and `hh` are the same f32 bit pattern.
        let aspect = 64.0_f32 / 36.0_f32;
        assert_eq!((0.1125_f32 * aspect).to_bits(), 0.2_f32.to_bits());
        assert_eq!(
            (0.1125_f32 * (16.0_f32 / 9.0_f32)).to_bits(),
            0.2_f32.to_bits()
        );
        assert_eq!(
            (0.1125_f32 * (1920.0_f32 / 1080.0_f32)).to_bits(),
            0.2_f32.to_bits()
        );
    }

    /// CC5 9.2.3: the feather is `1 - smoothstep(1 - f, 1 + f, D)`, so the
    /// band straddles the edge and `w = 0.5` exactly at `D = 1`.
    ///
    /// The raster is 40 wide, where `(x + 0.5) * 10000 / 40 = 250x + 125` is
    /// an integer, so `D = |250x + 125 - cx| / hw` lands on exact tenths. With
    /// `cx = 5125` and `hw = 2500`, `D = |x - 20| / 10`.
    #[test]
    fn matte_feather_coverage_codes() {
        let Some(compositor) = fallback() else {
            return;
        };
        assert_matte_feather_codes(&compositor);
    }

    fn assert_matte_feather_codes(compositor: &Compositor) {
        let frame = uniform_frame(40, 8, [0.25, 0.5, 0.75]);
        let node = with_matte(
            wheels(1, &[("gain_master_thousandths", 1_500)]),
            &[
                ("matte_window_count", 1),
                ("matte_window0_shape_token", 1),
                ("matte_window0_center_x_basis_points", 5_125),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 2_500),
                ("matte_window0_half_height_basis_points", 10_000),
                ("matte_window0_feather_basis_points", 4_000),
            ],
        );
        let coverage = render_coverage(compositor, &frame, std::slice::from_ref(&node), 1)
            .expect("feathered coverage");
        assert_eq!(coverage.len(), 40 * 8);
        let code_at = |x: usize| {
            let column = (0..8).map(|y| coverage[y * 40 + x]).collect::<Vec<_>>();
            for code in &column {
                assert_eq!(*code, column[0], "column {x} is not constant: {column:?}");
            }
            column[0]
        };
        assert_eq!(code_at(12), 215);
        assert_eq!(code_at(28), 215);
        assert_eq!(code_at(10), 128);
        assert_eq!(code_at(30), 128);
        assert_eq!(code_at(8), 40);
        assert_eq!(code_at(32), 40);
        // The affected set is exactly {D < 1.4}: D = 1.4 gives t = 1 and w = 0.
        assert_eq!(code_at(6), 0);
        assert_eq!(code_at(34), 0);
        assert_eq!(code_at(7), 11, "D = 1.3 gives w = 0.04296875");
        for x in 0..6 {
            assert_eq!(code_at(x), 0, "column {x} lies beyond the band");
        }
        for x in 35..40 {
            assert_eq!(code_at(x), 0, "column {x} lies beyond the band");
        }
        assert_eq!(code_at(20), 255, "D = 0 is fully covered");
        assert_eq!(u16::from(code_at(12)) + u16::from(code_at(8)), 255);

        // `feather = 0` takes the hard branch and yields exact 0 / 255.
        let mut hard = node.clone();
        hard.parameters.insert(
            "matte_window0_feather_basis_points".to_owned(),
            ParamValue::Integer(0),
        );
        let hard_coverage = render_coverage(compositor, &frame, std::slice::from_ref(&hard), 1)
            .expect("hard-edged coverage");
        for (index, code) in hard_coverage.iter().enumerate() {
            assert!(
                *code == 0 || *code == 255,
                "feather 0 must be an exact step, pixel {index} read {code}"
            );
        }
    }

    /// CC5 9.2.5: qualifier anchors, hand-computed from encoded triples and
    /// fed to the compositor as `grade709_decode(e)`.
    #[test]
    fn matte_qualifier_anchors() {
        let Some(compositor) = fallback() else {
            return;
        };
        assert_matte_qualifier_anchors(&compositor);
    }

    #[allow(clippy::too_many_lines)]
    fn assert_matte_qualifier_anchors(compositor: &Compositor) {
        let qualifier = |extra: &[(&str, i64)]| {
            let mut parameters = vec![
                ("matte_qualifier_enabled", 1),
                ("matte_window_count", 0),
                ("matte_hue_center_centidegrees", 0),
                ("matte_hue_width_centidegrees", 3_000),
                ("matte_hue_softness_centidegrees", 0),
                ("matte_saturation_low_basis_points", 7_000),
                ("matte_saturation_high_basis_points", 8_000),
                ("matte_saturation_softness_basis_points", 0),
                ("matte_luma_low_basis_points", 3_000),
                ("matte_luma_high_basis_points", 3_500),
                ("matte_luma_softness_basis_points", 0),
            ];
            parameters.extend_from_slice(extra);
            with_matte(
                wheels(1, &[("gain_master_thousandths", 1_500)]),
                &parameters,
            )
        };
        let uniform = |e: [f64; 3]| {
            uniform_frame(
                16,
                9,
                [
                    cc5_grade709_decode(e[0]),
                    cc5_grade709_decode(e[1]),
                    cc5_grade709_decode(e[2]),
                ],
            )
        };
        let all = |coverage: &[u8], code: u8| {
            assert_eq!(coverage.len(), 16 * 9);
            for (index, actual) in coverage.iter().enumerate() {
                assert_eq!(*actual, code, "pixel {index}");
            }
        };

        let selected = qualifier(&[]);
        all(
            &render_coverage(
                compositor,
                &uniform([0.8, 0.2, 0.2]),
                std::slice::from_ref(&selected),
                1,
            )
            .expect("qualifier coverage"),
            255,
        );
        // Move the saturation band off 0.75 and the same pixel is rejected.
        all(
            &render_coverage(
                compositor,
                &uniform([0.8, 0.2, 0.2]),
                std::slice::from_ref(&qualifier(&[
                    ("matte_saturation_low_basis_points", 8_000),
                    ("matte_saturation_high_basis_points", 10_000),
                ])),
                1,
            )
            .expect("qualifier coverage"),
            0,
        );
        all(
            &render_coverage(
                compositor,
                &uniform([0.2, 0.8, 0.2]),
                std::slice::from_ref(&qualifier(&[
                    ("matte_saturation_low_basis_points", 0),
                    ("matte_saturation_high_basis_points", 10_000),
                    ("matte_luma_low_basis_points", 0),
                    ("matte_luma_high_basis_points", 10_000),
                ])),
                1,
            )
            .expect("qualifier coverage"),
            0,
        );
        let achromatic_bands = [
            ("matte_saturation_low_basis_points", 0),
            ("matte_saturation_high_basis_points", 10_000),
            ("matte_luma_low_basis_points", 0),
            ("matte_luma_high_basis_points", 10_000),
        ];
        let mut named_hue = achromatic_bands.to_vec();
        named_hue.push(("matte_hue_width_centidegrees", 3_000));
        all(
            &render_coverage(
                compositor,
                &uniform([0.5, 0.5, 0.5]),
                std::slice::from_ref(&qualifier(&named_hue)),
                1,
            )
            .expect("qualifier coverage"),
            0,
        );
        let mut hue_off = achromatic_bands.to_vec();
        hue_off.push(("matte_hue_width_centidegrees", 18_000));
        all(
            &render_coverage(
                compositor,
                &uniform([0.5, 0.5, 0.5]),
                std::slice::from_ref(&qualifier(&hue_off)),
                1,
            )
            .expect("qualifier coverage"),
            255,
        );
        let mut degenerate = achromatic_bands.to_vec();
        degenerate.push(("matte_hue_width_centidegrees", 18_000));
        degenerate.push(("matte_saturation_low_basis_points", 9_000));
        degenerate.push(("matte_saturation_high_basis_points", 1_000));
        all(
            &render_coverage(
                compositor,
                &uniform([0.5, 0.5, 0.5]),
                std::slice::from_ref(&qualifier(&degenerate)),
                1,
            )
            .expect("qualifier coverage"),
            0,
        );
    }

    /// CC5 3.2: `header.w` names the node's index among the *active* nodes, so
    /// an inactive node earlier in the stack shifts it. A proof request for an
    /// inactive or matte-free node fails typed rather than selecting a
    /// different node.
    #[test]
    #[allow(clippy::float_cmp)]
    fn matte_debug_selector_resolves_the_active_index() {
        let Some(compositor) = fallback() else {
            return;
        };
        let neutral = wheels(1, &[]);
        let left = with_matte(
            wheels(2, &[("gain_master_thousandths", 1_500)]),
            &[
                ("matte_window_count", 1),
                ("matte_window0_center_x_basis_points", 2_500),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 2_500),
                ("matte_window0_half_height_basis_points", 10_000),
            ],
        );
        let right = with_matte(
            wheels(3, &[("gain_master_thousandths", 1_500)]),
            &[
                ("matte_window_count", 1),
                ("matte_window0_center_x_basis_points", 7_500),
                ("matte_window0_center_y_basis_points", 5_000),
                ("matte_window0_half_width_basis_points", 2_500),
                ("matte_window0_half_height_basis_points", 10_000),
            ],
        );
        let matte_free = wheels(4, &[("gain_master_thousandths", 1_500)]);
        let stack = vec![neutral, left, right, matte_free];

        assert!(color_node_inactive_reason(&stack[0]).is_some());
        assert_eq!(
            matte_debug_active_index(&stack, ClipId(1), EffectId(2)).expect("left is active"),
            0
        );
        assert_eq!(
            matte_debug_active_index(&stack, ClipId(1), EffectId(3)).expect("right is active"),
            1
        );

        let frame = uniform_frame(64, 36, [0.25, 0.5, 0.75]);
        let coverage = render_coverage(&compositor, &frame, &stack, 3).expect("right coverage");
        for y in 0..36_usize {
            for x in 0..64_usize {
                let expected = u8::from(x >= 32) * 255;
                assert_eq!(
                    coverage[y * 64 + x],
                    expected,
                    "pixel ({x}, {y}) selected the wrong node's window"
                );
            }
        }

        // Typed failures, never a blank frame.
        let inactive = render_coverage(&compositor, &frame, &stack, 1)
            .expect_err("an inactive node cannot be proved");
        // `IN1b` §3.9 rule 36: a matte-proof refusal travels typed rather than
        // flattened into `MediaError::Backend`, and its rendered text is the
        // inner error's text verbatim (`IN2B` §8 D-B4 removed the last label).
        let MediaError::MatteProof(inactive) = inactive else {
            panic!("expected a typed matte-proof error");
        };
        let message = inactive.to_string();
        assert!(
            message.starts_with("matte_proof_node_inactive:"),
            "unexpected message: {message}"
        );
        assert!(message.contains("neutral"), "unexpected message: {message}");
        let no_matte = render_coverage(&compositor, &frame, &stack, 4)
            .expect_err("a matte-free node cannot be proved");
        let MediaError::MatteProof(no_matte) = no_matte else {
            panic!("expected a typed matte-proof error");
        };
        let message = no_matte.to_string();
        assert!(
            message.starts_with("matte_proof_no_matte:"),
            "unexpected message: {message}"
        );
        let missing = render_coverage(&compositor, &frame, &stack, 99)
            .expect_err("an absent effect cannot be proved");
        let MediaError::MatteProof(missing) = missing else {
            panic!("expected a typed matte-proof error");
        };
        let message = missing.to_string();
        assert!(
            message.starts_with("matte_proof_effect_not_found:"),
            "unexpected message: {message}"
        );
    }

    /// CC5 3.2 / 9.2.13: the layer quad is scaled uniformly in NDC, so its
    /// pixel aspect equals the OUTPUT raster aspect at every `params.scale`.
    ///
    /// The quad spans NDC `[-s, s]` on both axes, which is `s * W` by `s * H`
    /// pixels, so the per-pixel step of the height-normalized offset `d` is
    /// `a / (s * W) = 1 / (s * H)` on x and `1 / (s * H)` on y — isotropic in
    /// pixels for every `s`. A circular window therefore stays circular
    /// under uniform scale (MO1 N4 G8: per-axis scale and fitted stills
    /// map layer uv non-uniformly, so the window renders elliptical).
    #[test]
    #[allow(clippy::cast_precision_loss, clippy::naive_bytecount)]
    fn layer_quad_pixel_aspect_equals_the_raster_aspect() {
        let Some(compositor) = fallback() else {
            return;
        };
        let (width, height) = (64_usize, 36_usize);
        let aspect = 64.0_f64 / 36.0_f64;
        for (scale_percent, scale) in [(50_i64, 0.5_f64), (100, 1.0), (200, 2.0)] {
            // The vertex math, restated: quad width and height in pixels.
            let quad_width = scale * 64.0_f64;
            let quad_height = scale * 36.0_f64;
            assert!(
                (quad_width / quad_height - aspect).abs() < 1e-12,
                "quad pixel aspect at scale {scale} is not the raster aspect"
            );

            let frame = uniform_frame(64, 36, [0.25, 0.5, 0.75]);
            let stack = vec![
                effect_with(9, "transform", &[("scale_percent", scale_percent)]),
                with_matte(
                    wheels(1, &[("gain_master_thousandths", 1_500)]),
                    &[
                        ("matte_window_count", 1),
                        ("matte_window0_shape_token", 2),
                        ("matte_window0_center_x_basis_points", 5_000),
                        ("matte_window0_center_y_basis_points", 5_000),
                        ("matte_window0_half_width_basis_points", 1_125),
                        ("matte_window0_half_height_basis_points", 2_000),
                        ("matte_window0_feather_basis_points", 0),
                    ],
                ),
            ];
            let coverage =
                render_coverage(&compositor, &frame, &stack, 1).expect("scaled coverage");

            // Independent f64 transcription of CC5 2.3 for this quad.
            let mut expected = Vec::new();
            for y in 0..height {
                for x in 0..width {
                    let dx = (x as f64 - 31.5) / (36.0 * scale);
                    let dy = (y as f64 - 17.5) / (36.0 * scale);
                    if dx * dx + dy * dy <= 0.04 {
                        expected.push((x, y));
                    }
                }
            }
            let observed = coverage
                .iter()
                .enumerate()
                .filter(|(_, code)| **code == 255)
                .map(|(index, _)| (index % width, index / width))
                .collect::<Vec<_>>();
            assert_eq!(observed, expected, "coverage at scale {scale}");
            assert!(!expected.is_empty());
            let min_x = expected.iter().map(|(x, _)| *x).min().expect("coverage");
            let max_x = expected.iter().map(|(x, _)| *x).max().expect("coverage");
            let min_y = expected.iter().map(|(_, y)| *y).min().expect("coverage");
            let max_y = expected.iter().map(|(_, y)| *y).max().expect("coverage");
            assert_eq!(
                max_x - min_x,
                max_y - min_y,
                "the circle is not circular in pixels at scale {scale}"
            );
        }
        // The scale-1 anchor is the hand-counted 164.
        let frame = uniform_frame(64, 36, [0.25, 0.5, 0.75]);
        let coverage = render_coverage(
            &compositor,
            &frame,
            std::slice::from_ref(&with_matte(
                wheels(1, &[("gain_master_thousandths", 1_500)]),
                &[
                    ("matte_window_count", 1),
                    ("matte_window0_shape_token", 2),
                    ("matte_window0_center_x_basis_points", 5_000),
                    ("matte_window0_center_y_basis_points", 5_000),
                    ("matte_window0_half_width_basis_points", 1_125),
                    ("matte_window0_half_height_basis_points", 2_000),
                ],
            )),
            1,
        )
        .expect("unscaled coverage");
        assert_eq!(coverage.iter().filter(|code| **code == 255).count(), 164);
    }

    /// CC5 3.3: every matte-capable kind takes the matte branch, because the
    /// kind dispatch is single-sourced in `apply_node_kind` and both arms of
    /// the `matte_base` test call it.
    #[test]
    fn every_matte_capable_kind_takes_the_matte_branch() {
        for kind in ColorNodeKind::ALL {
            let tag = kind.storage_buffer_tag();
            assert!(
                COMPOSITOR_SHADER_SOURCE.contains(&format!("kind == {tag}u")),
                "compositor.wgsl has no dispatch for {kind:?}"
            );
        }
        // Exactly one dispatch site, reached from both arms.
        assert_eq!(
            COMPOSITOR_SHADER_SOURCE
                .matches("fn apply_node_kind(")
                .count(),
            1
        );
        assert_eq!(
            COMPOSITOR_SHADER_SOURCE
                .matches("apply_node_kind(kind, base, values, corrected)")
                .count(),
            2,
            "the matte branch and the matte-free branch must share one dispatch"
        );
        assert!(COMPOSITOR_SHADER_SOURCE.contains("if matte_base == 0u {"));
        assert!(COMPOSITOR_SHADER_SOURCE.contains("matte_coverage(matte_base, uv, corrected)"));
        // CC5 2.5.5's exact-identity branch is normative, not an optimization.
        assert!(COMPOSITOR_SHADER_SOURCE.contains("if m == 0.0 {"));
        // The debug return happens right after the node stack.
        assert!(
            COMPOSITOR_SHADER_SOURCE
                .contains("if grade_buffer.header.w > 0u && grade_buffer.header.w < KEY_VIEW {")
        );
    }

    /// The legacy two-argument serializer refuses a matte-carrying stack
    /// rather than inventing a raster aspect for it.
    #[test]
    fn the_matte_free_serializer_refuses_a_matte() {
        let node = with_matte(
            wheels(1, &[("gain_master_thousandths", 1_500)]),
            &[("matte_window_count", 1)],
        );
        let error = grade_buffer_bytes_with_luts(std::slice::from_ref(&node), None)
            .expect_err("a matte needs the raster aspect");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("matte_requires_raster_aspect:"),
            "unexpected message: {message}"
        );
    }

    /// The matte-debug selector is validated against the records this stack
    /// actually wrote.
    #[test]
    fn matte_debug_selector_is_bounds_checked() {
        let node = wheels(1, &[("gain_master_thousandths", 1_500)]);
        let error = grade_buffer_bytes_for(std::slice::from_ref(&node), None, (64, 36), Some(1))
            .expect_err("only one active node was written");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("matte_debug_node_out_of_range:"),
            "unexpected message: {message}"
        );
        let bytes = grade_buffer_bytes_for(std::slice::from_ref(&node), None, (64, 36), Some(0))
            .expect("active node 0 exists");
        assert_eq!(grade_header(&bytes, 3), 1, "header.w is index + 1");
    }

    /// The CC5 GPU anchors rerun on a real adapter.
    ///
    /// The default lane is the deterministic software rasterizer; this lane
    /// proves the same hand-derived counts and coverage codes on hardware,
    /// where the distance field, the smoothstep, and the `f16` render target
    /// are a different implementation entirely. Ignored by default because a
    /// physical adapter is not universally available.
    #[test]
    #[ignore = "requires a real (non-fallback) GPU adapter"]
    fn cc5_matte_gpu_anchors_hold_on_hardware() {
        let context = GpuContext::headless(false)
            .expect("CC5 hardware matte evidence requires a non-fallback adapter");
        let metadata = context.monitor_proof_metadata();
        println!(
            "CC_GPU_LANE lane=hardware backend={};adapter={};software_fallback={}",
            metadata.backend, metadata.adapter, metadata.software_fallback
        );
        assert!(
            !metadata.software_fallback,
            "this lane must acquire a real non-CPU adapter; observed {}",
            metadata.adapter
        );
        let compositor = Compositor::new(context);
        assert_matte_containment(&compositor);
        assert_zero_coverage_identity(&compositor);
        assert_matte_window_geometry(&compositor);
        assert_matte_feather_codes(&compositor);
        assert_matte_qualifier_anchors(&compositor);
    }

    use crate::cc6_fixtures::{CC6_QC_RASTER, cc6_qc_raster};

    /// A full CC3 + CC4 + CC5 node stack: a primary, wheels, curves, an
    /// asset-backed creative look, and a matte-scoped secondary.
    fn cc6_node_stack(lut: i64) -> Vec<Effect> {
        vec![
            effect_with(
                1,
                "primary_correction",
                &[("exposure_milli_stops", 350), ("contrast_percent", 12)],
            ),
            wheels(
                2,
                &[
                    ("lift_red_basis_points", -220),
                    ("gamma_green_thousandths", 1_120),
                    ("gain_blue_thousandths", 1_180),
                ],
            ),
            effect_with(
                3,
                "color_curves",
                &[
                    ("master_point_count", 3),
                    ("master_x0", 0),
                    ("master_y0", 0),
                    ("master_x1", 5_000),
                    ("master_y1", 5_600),
                    ("master_x2", 10_000),
                    ("master_y2", 10_000),
                ],
            ),
            creative_look(4, lut, 2, 7_000),
            with_matte(
                wheels(5, &[("gain_red_thousandths", 1_250)]),
                &[
                    ("matte_window_count", 1),
                    ("matte_window_0_shape", 1),
                    ("matte_window_0_center_x_basis_points", 3_000),
                    ("matte_window_0_center_y_basis_points", 7_000),
                    ("matte_window_0_width_basis_points", 4_000),
                    ("matte_window_0_height_basis_points", 4_000),
                    ("matte_window_0_softness_basis_points", 2_500),
                ],
            ),
        ]
    }

    /// The §11.2.6 comparison: production GPU working surface against the
    /// production CPU reference, banded by CC1 §6.2 magnitude.
    fn assert_cc6_working_parity(fixture: &crate::cc1_fixtures::FixtureGpu) {
        use crate::cc1_fixtures::{
            LINEAR_CPU_GPU_MAX, LINEAR_CPU_GPU_MEAN, LINEAR_CPU_GPU_P99, LINEAR_GATE_DOMAIN,
            LINEAR_GATE_IN_GAMUT, LINEAR_OVER_RANGE_MEAN, LINEAR_OVER_RANGE_P99,
            assert_linear_parity, linear_parity_metrics,
        };

        assert!((LINEAR_CPU_GPU_MAX - 1.5e-3).abs() <= f32::EPSILON);
        assert!((LINEAR_CPU_GPU_P99 - 7.5e-4).abs() <= f32::EPSILON);
        assert!((LINEAR_CPU_GPU_MEAN - 2.5e-4).abs() <= f32::EPSILON);
        assert!((LINEAR_OVER_RANGE_P99 - 9.765_625e-4).abs() <= f32::EPSILON);
        assert!((LINEAR_OVER_RANGE_MEAN - 9.765_625e-4).abs() <= f32::EPSILON);
        assert!((LINEAR_GATE_IN_GAMUT - 1.0).abs() <= f32::EPSILON);
        assert!((LINEAR_GATE_DOMAIN - 2.0).abs() <= f32::EPSILON);

        let luts = TestLuts::build("cc6-working-proof", &[lut_b_cube()]);
        let compositor = Compositor::new(fixture.context());
        let frame = cc6_qc_raster();
        let effects = cc6_node_stack(1);
        let nodes = crate::color_pipeline::resolve_color_nodes_with(&effects, luts.library())
            .expect("the CC6 node stack resolves against the verified library");
        assert_eq!(nodes.len(), 5, "the CC6 stack is CC1 + CC3 x2 + CC4 + CC5");

        let image = compositor
            .render_working_with_luts(
                CC6_QC_RASTER,
                &[CompositorLayer {
                    frame: &frame,
                    effects: &effects,
                    transition: TransitionRenderParams::default(),
                    mode: LayerMode::NORMAL,
                }],
                Some(luts.library()),
            )
            .expect("production GPU working-surface readback");
        assert_eq!((image.width, image.height), CC6_QC_RASTER);
        assert_eq!(
            image.pixels.len(),
            (CC6_QC_RASTER.0 * CC6_QC_RASTER.1 * 4) as usize
        );

        let reference = cc6_cpu_reference_linear(&frame, &nodes);
        let metrics = linear_parity_metrics(&image.pixels, &reference);
        assert!(
            metrics.compared() >= (CC6_QC_RASTER.0 * CC6_QC_RASTER.1) as usize,
            "the CC6 working-proof gate has too few in-domain RGB samples: {metrics:?}"
        );
        assert_linear_parity(&metrics, "cc6_working_proof");
        println!(
            "CC6_WORKING_PROOF lane={} in_gamut_max={} in_gamut_p99={} in_gamut_mean={} over_range_max={} over_range_samples={} above_domain={}",
            fixture.lane.id(),
            metrics.in_gamut.max,
            metrics.in_gamut.p99,
            metrics.in_gamut.mean,
            metrics.over_range.max,
            metrics.over_range_samples,
            metrics.above_domain
        );

        let perturbed = reference
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|rgba| {
                [
                    rgba[0] + 2.0 * LINEAR_CPU_GPU_MAX,
                    rgba[1],
                    rgba[2],
                    rgba[3],
                ]
            })
            .collect::<Vec<_>>();
        let perturbed = linear_parity_metrics(&image.pixels, &perturbed);
        assert!(
            perturbed.in_gamut.max > LINEAR_CPU_GPU_MAX,
            "a 2x-perturbed reference must break the linear gate: {perturbed:?}"
        );
    }

    /// The production CPU reference in the linear working domain, including
    /// the normative `Rgba16Float` storage quantization.
    fn cc6_cpu_reference_linear(
        frame: &WorkingFrame,
        nodes: &[crate::color_pipeline::ColorNode],
    ) -> Vec<f32> {
        #[allow(clippy::cast_precision_loss)]
        let aspect = frame.width.max(1) as f32 / frame.height.max(1) as f32;
        let width = frame.width.max(1) as usize;
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .flat_map(|(index, rgba)| {
                #[allow(clippy::cast_precision_loss)]
                let uv = [
                    ((index % width) as f32 + 0.5) / frame.width.max(1) as f32,
                    ((index / width) as f32 + 0.5) / frame.height.max(1) as f32,
                ];
                let output = crate::color_pipeline::apply_color_nodes_at(
                    nodes,
                    [rgba[0].to_f32(), rgba[1].to_f32(), rgba[2].to_f32()],
                    uv,
                    aspect,
                );
                output
                    .into_iter()
                    .map(|value| f16::from_f32(value).to_f32())
                    .chain(std::iter::once(f16::from_f32(rgba[3].to_f32()).to_f32()))
            })
            .collect()
    }

    #[test]
    fn cc6_working_proof_matches_the_cpu_reference_on_the_software_lane() {
        assert_cc6_working_parity(&crate::cc1_fixtures::fallback_gpu());
    }

    #[test]
    #[ignore = "requires a physical supported GPU; run explicitly with --ignored --nocapture"]
    fn cc6_working_proof_matches_the_cpu_reference_on_hardware() {
        assert_cc6_working_parity(&crate::cc1_fixtures::hardware_gpu());
    }

    #[test]
    fn cc6_working_proof_refuses_a_claim_that_is_not_full_resolution() {
        use kinewright_core::{
            ColorQcRequest, LinearRgbaImage, WORKING_PROOF_ENCODING, WORKING_PROOF_STAGE,
            WorkingProof, WorkingProofMetadata, measure_color_qc,
        };

        let fixture = crate::cc1_fixtures::fallback_gpu();
        let gpu = fixture.context();
        let document = (8_u32, 4_u32);
        let proof_for = |metadata: MonitorProofMetadata| WorkingProof {
            image: LinearRgbaImage {
                width: document.0,
                height: document.1,
                pixels: vec![0.5; (document.0 * document.1 * 4) as usize],
            },
            metadata: WorkingProofMetadata {
                render: metadata,
                stage: WORKING_PROOF_STAGE.to_owned(),
                encoding: WORKING_PROOF_ENCODING.to_owned(),
                raster_aspect_millionths: 2_000_000,
            },
        };

        let proxy_scale =
            gpu.monitor_proof_metadata_for(RenderScale::Proxy { max_width: 4 }, document, document);
        assert!(!proxy_scale.full_resolution);
        let wrong_raster =
            gpu.monitor_proof_metadata_for(RenderScale::FullResolution, (4, 2), document);
        assert!(!wrong_raster.full_resolution);

        for (leg, metadata) in [("proxy_scale", proxy_scale), ("wrong_raster", wrong_raster)] {
            let error = measure_color_qc(&proof_for(metadata), &ColorQcRequest::default())
                .expect_err("a proof that is not full-resolution is refused");
            assert_eq!(error.code(), "color_qc_proxy_proof_refused", "leg {leg}");
            assert_eq!(error.field(), "full_resolution", "leg {leg}");
            assert_eq!(error.observed(), "false", "leg {leg}");
            assert!(!error.allowed_values().is_empty(), "leg {leg}");
        }

        // Passing direction: the derivation's own `true` measures normally.
        let full = gpu.monitor_proof_metadata_for(RenderScale::FullResolution, document, document);
        assert!(full.full_resolution);
        let report = measure_color_qc(&proof_for(full), &ColorQcRequest::default())
            .expect("a full-resolution proof measures normally");
        assert!(report.full_resolution);
        assert_eq!(report.stage, WORKING_PROOF_STAGE);
        assert_eq!(report.raster, document);
    }
}

/// The final verification's ledger probes, retained (final-mo2-1 B1/B2/S1).
#[cfg(test)]
#[path = "mo2_ledger_probes.rs"]
pub(crate) mod ledger_probes;

#[cfg(test)]
#[path = "s3b_tests.rs"]
pub(crate) mod s3b_tests;

/// MO2 R28 (ME14): one monitor frame split into its phases, for the perf
/// lanes' printed breakdown.
#[cfg(test)]
pub(crate) mod phases {
    use std::time::{Duration, Instant};

    use super::*;

    /// [`Compositor::render_monitor_with_luts`], timed: staging + upload
    /// recording, GPU passes + readback (submit to mapped), monitor encode,
    /// and the whole frame they partition.
    pub(crate) fn monitor<F: CompositorInput>(
        compositor: &Compositor,
        (width, height): (u32, u32),
        layers: &[CompositorLayer<'_, F>],
        monitoring: &ColorDescription,
        library: Option<&LutLibrary>,
    ) -> Result<([Duration; 3], Duration), MediaError> {
        let started = Instant::now();
        let (output, mut frame, encoder) =
            compositor.composite(width, height, layers, library, None)?;
        let staged = Instant::now();
        let (mut mapped, mut rgba) = (
            None,
            Vec::with_capacity(width as usize * height as usize * 4),
        );
        // PF1 R28: time the live monitor's encode as `readback_for` runs it,
        // through the G-1 table when monitoring is BT.709.
        let result = if monitoring.transfer == ColorTransfer::Bt709 {
            let (target, frame) = (&output, &mut frame);
            compositor.for_each_pixel_bits(width, height, target, encoder, frame, |bits| {
                mapped.get_or_insert_with(Instant::now);
                rgba.extend_from_slice(&monitor_rgba8(bits));
                Ok(())
            })
        } else {
            let (target, frame) = (&output, &mut frame);
            compositor.for_each_linear_pixel(width, height, target, encoder, frame, |linear| {
                mapped.get_or_insert_with(Instant::now);
                let code = encode_monitor_rgba8_for_description(linear, monitoring)
                    .map_err(|error| MediaError::Backend(format!("{error}")))?;
                rgba.extend_from_slice(&code);
                Ok(())
            })
        };
        std::hint::black_box(rgba);
        compositor.finish_frame(output, frame);
        result?;
        let done = Instant::now();
        let mapped = mapped.unwrap_or(done);
        Ok((
            [staged - started, mapped - staged, done - mapped],
            done - started,
        ))
    }
}
