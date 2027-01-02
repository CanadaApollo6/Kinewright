use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
    slice,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

use kinewright_core::{
    AssetId, BlendMode, ClipId, ColorBitDepth, ColorDescription, ColorManagement, ColorMatrix,
    ColorPrimaries, ColorProvenance, ColorRange, ColorSourceProfileAssumption, ColorTransfer,
    ColorWhitePoint, DeliveryLane, Document, Effect, EffectId, EffectUniform, FrameTexture,
    InputTransformReport, LinearRgbaImage, MatteChannel, MatteProofError, MediaError,
    MediaSourceFingerprint, ParticlePreset, Rational, ShapeKind, SourceColorRefusal,
    SourceInterpretation, TimeCode, Title, TrackId, WorkingReference, WorkingSpace,
    classify_source_with_assumption, effect_descriptor,
};

use crate::{
    TimelineMattedLayer, TimelineVisualLayer,
    cache::FrameCache,
    compositor::{
        CompositeSource, Compositor, CompositorInput, CompositorLayer, DeliveryFrame, GpuContext,
        LayerMode, LayerRole, MatteRenderTarget, MatteSource, MonitorPurpose, ResidencyKey,
        ResidentContent,
    },
    decode::{ResolvedInput, SourceFrame, VideoDecoder},
    derived_cache::CacheStats,
    frame::WorkingFrame,
    lut_store::LutLibrary,
    timeline::{TimelineSource, TransitionRenderParams},
    visual_layers_at,
};

/// MO2 R18: the compositor ignores an adjustment's frame and samples the
/// composite below it (C-5: its pixels are never read or uploaded). Every
/// adjustment layer shares this 0×0 frame with no pixel buffer, so a render
/// allocates nothing for one (review B F2, R38 D4: K-1 counts only what is
/// allocated, and nothing is left uncounted).
static PLACEHOLDER_FRAME: LazyLock<WorkingFrame> = LazyLock::new(|| WorkingFrame {
    width: 0,
    height: 0,
    pixels: Arc::new(Vec::new()),
});

/// Preview decode and compositor output are capped at 720p for 16:9 media.
pub(crate) const PREVIEW_MAX_WIDTH: u32 = 1280;

const FRAME_CACHE_CAPACITY: usize = 32;
const OWNED_EXPORT_CACHE_FRAMES: usize = 4;
pub(crate) const PREFETCH_FRAMES: i64 = 15;
pub(crate) const FRAME_CACHE_BYTE_BUDGET: usize = 224 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeStrategy {
    Seek,
    Sequential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderScale {
    FullResolution,
    Proxy { max_width: u32 },
}

impl RenderScale {
    fn max_width(self) -> Option<u32> {
        match self {
            Self::FullResolution => None,
            Self::Proxy { max_width } => Some(max_width.clamp(1, PREVIEW_MAX_WIDTH)),
        }
    }

    pub(crate) fn output_resolution(self, source: (u32, u32)) -> (u32, u32) {
        bounded_resolution(source, self.max_width())
    }
}

/// Output dimensions of an analysis thumbnail, before allocating its RGBA buffer.
#[must_use]
pub fn thumbnail_resolution(source: (u32, u32), max_width: u32) -> (u32, u32) {
    RenderScale::Proxy { max_width }.output_resolution(source)
}

/// Dimensions at which the program monitor lays out text and renders the timeline.
#[must_use]
pub fn monitor_resolution(source: (u32, u32)) -> (u32, u32) {
    thumbnail_resolution(source, crate::engine::monitor_max_width(source))
}

/// One staged visual layer, in production z-order, before any output
/// transform is selected.
///
/// The originating clip is carried alongside the decoded frame because a
/// matte proof addresses a *clip*, while the compositor addresses layers
/// positionally (CC5 §4.1): the two are reconciled here, on the same layer
/// slice the ordinary render composites, so a proof can never target a layer
/// the production path would not have produced.
struct DecodedLayer {
    identity: Option<(ResidentContent, TimeCode)>,
    clip: ClipId,
    frame: WorkingFrame,
    effects: Vec<Effect>,
    transition: TransitionRenderParams,
    mode: LayerMode,
    recycle_on_drop: bool,
    /// MO3: a composite shot's layers and the raster they are drawn into.
    /// `frame` is then unused.
    shot: Option<DecodedShot>,
    /// MO5: what shapes the layer.
    matte: Option<DecodedMatte>,
    drawing: Option<Drawing>,
}

enum Drawing {
    Model {
        frame: Box<crate::ModelFrame>,
        screen: Option<Box<(String, DecodedShot)>>,
        resolution: (u32, u32),
    },
    Shape(ShapeKind),
    Particles {
        preset: ParticlePreset,
        at: TimeCode,
        fps: Rational,
        resolution: (u32, u32),
    },
}

struct DecodedMatte {
    track: TrackId,
    channel: MatteChannel,
    invert: bool,
    source: Option<Box<DecodedLayer>>,
}

struct DecodedShot {
    resolution: (u32, u32),
    layers: Vec<DecodedLayer>,
}

impl DecodedLayer {
    fn raster(&self) -> (u32, u32) {
        if let Some(Drawing::Particles { resolution, .. } | Drawing::Model { resolution, .. }) =
            self.drawing
        {
            resolution
        } else if let Some(shot) = &self.shot {
            shot.resolution
        } else {
            (self.frame.width, self.frame.height)
        }
    }
}

impl Drop for DecodedLayer {
    fn drop(&mut self) {
        if self.recycle_on_drop {
            self.frame.recycle_in_place();
        }
    }
}

impl CompositorInput for DecodedLayer {
    const FORMAT: wgpu::TextureFormat = WorkingFrame::FORMAT;
    const BYTES_PER_PIXEL: u32 = WorkingFrame::BYTES_PER_PIXEL;
    const LINEAR: bool = true;
    fn proof_clip(&self) -> Option<ClipId> {
        Some(self.clip)
    }
    fn width(&self) -> u32 {
        self.raster().0
    }
    fn height(&self) -> u32 {
        self.raster().1
    }
    fn composite(&self) -> Option<CompositeSource<'_, Self>> {
        self.shot.as_ref().map(|shot| CompositeSource {
            resolution: shot.resolution,
            layers: compositor_layers(&shot.layers),
        })
    }
    fn matte(&self) -> Option<MatteSource<'_, Self>> {
        self.matte.as_ref().map(|matte| MatteSource {
            track: matte.track,
            channel: matte.channel,
            invert: matte.invert,
            layer: matte.source.as_deref().map(compositor_layer),
        })
    }
    fn shape(&self) -> Option<ShapeKind> {
        match self.drawing {
            Some(Drawing::Shape(kind)) => Some(kind),
            _ => None,
        }
    }
    fn model(&self) -> Option<&crate::ModelFrame> {
        match &self.drawing {
            Some(Drawing::Model { frame, .. }) => Some(frame),
            _ => None,
        }
    }
    fn model_screen(&self) -> Option<(&str, CompositeSource<'_, Self>)> {
        let Drawing::Model {
            screen: Some(screen),
            ..
        } = self.drawing.as_ref()?
        else {
            return None;
        };
        let (part, shot) = screen.as_ref();
        Some((
            part,
            CompositeSource {
                resolution: shot.resolution,
                layers: compositor_layers(&shot.layers),
            },
        ))
    }
    fn particles(&self) -> Option<(ParticlePreset, TimeCode, Rational)> {
        match self.drawing {
            Some(Drawing::Particles {
                preset, at, fps, ..
            }) => Some((preset, at, fps)),
            _ => None,
        }
    }
    fn upload_bytes(&self) -> Vec<u8> {
        self.frame.upload_bytes()
    }
    fn write_upload(
        &self,
        mapped: &mut wgpu::BufferViewMut,
        pitch: usize,
    ) -> Result<(), MediaError> {
        self.frame.write_upload(mapped, pitch)
    }
    fn residency(&self) -> Option<(ResidencyKey, std::sync::Weak<Vec<half::f16>>)> {
        let (content, at) = self.identity.as_ref()?;
        Some((
            ResidencyKey::new(content.clone(), *at, &self.frame),
            Arc::downgrade(&self.frame.pixels),
        ))
    }
}

/// MO2 R10: the compositor names the offending layer; the renderer knows
/// which clip and project frame that layer was.
fn attribute_layer(
    layers: &[DecodedLayer],
    at: TimeCode,
) -> impl Fn(MediaError) -> MediaError + '_ {
    move |error| match error {
        MediaError::NonFiniteRender { layer, .. } => MediaError::NonFiniteRender {
            layer,
            clip: layers.get(layer).map(|decoded| decoded.clip),
            at: Some(at),
        },
        other => other,
    }
}

/// One rendered CC5 matte coverage raster: one byte per pixel, in row-major
/// order, carrying `round(255 · clamp(m, 0, 1))` with no transfer function.
///
/// The raster is reported rather than assumed so the caller can derive its
/// full-resolution claim from what actually came back, exactly as the monitor
/// proof does.
pub(crate) struct MatteCoverage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) coverage: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct VideoSourceKey {
    legacy_authority: Option<kinewright_core::LegacyMediaIdentity>,
    certified_authority: Option<crate::owned_io::PlaybackAuthority>,
    asset: AssetId,
    /// The path is part of the decoder identity even when two paths currently
    /// point at the same bytes. A relink is a runtime input and must not
    /// silently inherit the old decoder's state.
    path: std::path::PathBuf,
    /// Keep the imported content identity in the key so a changed/relinked
    /// source cannot reuse frames retained for the same asset id.
    fingerprint: SourceFingerprintKey,
    /// Managed conversion is configured from the raw description. Include all
    /// fields, including confidence/provenance, so a same-id colour override
    /// always opens a decoder with the new interpretation.
    description: ColorDescriptionKey,
    transform: InputSettings,
    assumption: Option<ColorSourceProfileAssumption>,
    fps: Rational,
    max_width: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceFingerprintKey {
    content_sha256: Option<String>,
    byte_len: Option<u64>,
}

impl From<&MediaSourceFingerprint> for SourceFingerprintKey {
    fn from(fingerprint: &MediaSourceFingerprint) -> Self {
        Self {
            content_sha256: fingerprint.content_sha256.clone(),
            byte_len: fingerprint.byte_len,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ColorDescriptionKey {
    primaries: ColorPrimaries,
    transfer: ColorTransfer,
    matrix: ColorMatrix,
    range: ColorRange,
    white_point: ColorWhitePoint,
    bit_depth: ColorBitDepth,
    confidence_basis_points: u16,
    provenance: ColorProvenance,
}

impl From<&ColorDescription> for ColorDescriptionKey {
    fn from(description: &ColorDescription) -> Self {
        Self {
            primaries: description.primaries.clone(),
            transfer: description.transfer.clone(),
            matrix: description.matrix.clone(),
            range: description.range.clone(),
            white_point: description.white_point.clone(),
            bit_depth: description.bit_depth.clone(),
            confidence_basis_points: description.confidence_basis_points,
            provenance: description.provenance.clone(),
        }
    }
}

impl VideoSourceKey {
    fn with_authority(
        mut self,
        inputs: Option<&crate::owned_io::PlaybackInputs>,
        legacy: Option<&kinewright_core::LegacyMediaGrant>,
    ) -> Self {
        self.legacy_authority = legacy.map(kinewright_core::LegacyMediaGrant::identity);
        self.certified_authority = inputs.map(|inputs| inputs.authority.clone());
        self
    }
    /// The asset this key reads (a test's witness).
    #[cfg(test)]
    pub(crate) const fn asset(&self) -> AssetId {
        self.asset
    }

    pub(crate) fn new(
        asset: AssetId,
        path: &Path,
        fingerprint: &MediaSourceFingerprint,
        fps: Rational,
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
        max_width: Option<u32>,
    ) -> Self {
        Self {
            legacy_authority: None,
            certified_authority: None,
            asset,
            path: path.to_path_buf(),
            fingerprint: fingerprint.into(),
            description: description.into(),
            transform: InputSettings::default(),
            assumption,
            fps,
            max_width,
        }
    }
}

/// Generated content cached in working space: titles and (MO2 R3) solids,
/// both through `WorkingFrame::from_display_with_reference`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Generated {
    Title(Title),
    Solid([u8; 3]),
}

pub(crate) type TitleCacheKey = (ClipId, (u32, u32), Generated, WorkingReference);

fn generated_key(
    document: &Document,
    clip: ClipId,
    resolution: (u32, u32),
    content: Generated,
) -> TitleCacheKey {
    (
        clip,
        resolution,
        content,
        document.color_context.management.working_reference,
    )
}

/// PF1 S2b-1: the readers' frames for one render, by (source, time).
pub(crate) type SuppliedFrames = HashMap<(VideoSourceKey, i64), Result<WorkingFrame, MediaError>>;

/// Where a render's video layers come from.
#[derive(Clone, Copy)]
enum Video<'a> {
    /// This renderer's own decoders (today's path, K-6).
    Decode(DecodeStrategy),
    /// The scheduler's readers (S2b-1).
    Supplied(&'a SuppliedFrames),
}

/// All project inputs to source resolution. Even an unsupported off-screen
/// asset needs a stable key so reader retirement never opens a decoder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct InputSettings {
    working: WorkingReference,
    interpretation: SourceInterpretation,
}

fn source_key(
    management: &ColorManagement,
    asset: &kinewright_core::MediaAsset,
    scale: RenderScale,
    inputs: Option<&crate::owned_io::PlaybackInputs>,
    legacy: Option<&kinewright_core::LegacyMediaGrant>,
) -> VideoSourceKey {
    let description = &asset.color_description;
    let assumption = d65_assumption(description);
    let (fingerprint, max_width) = (&asset.source_fingerprint, scale.max_width());
    let fps = asset.fps;
    let mut key = VideoSourceKey::new(
        asset.id,
        &asset.path,
        fingerprint,
        fps,
        description,
        assumption,
        max_width,
    )
    .with_authority(inputs, legacy);
    key.transform = InputSettings {
        working: management.working_reference,
        interpretation: management
            .sources
            .get(&asset.id)
            .cloned()
            .unwrap_or_default(),
    };
    key
}

fn no_frame(asset: AssetId, at: TimeCode) -> MediaError {
    MediaError::Backend(format!("no video frame decoded for asset {asset} at {at}"))
}

fn managed_result<T>(
    result: Result<T, MediaError>,
    asset: AssetId,
    path: &Path,
    description: &ColorDescription,
    assumption: Option<ColorSourceProfileAssumption>,
) -> Result<T, MediaError> {
    result.map_err(|error| {
        contextual_managed_decode_error(asset, path, description, assumption, error)
    })
}

/// Bind the same asset to failures during resolution and the decoder open.
pub(crate) fn resolve_input(
    management: &ColorManagement,
    asset: &kinewright_core::MediaAsset,
) -> Result<ResolvedInput, MediaError> {
    managed_result(
        ResolvedInput::new(management, asset),
        asset.id,
        &asset.path,
        &asset.color_description,
        d65_assumption(&asset.color_description),
    )
}

fn open_managed(
    asset: AssetId,
    path: &Path,
    fps: Rational,
    max_width: Option<u32>,
    input: &ResolvedInput,
    (threads, stop): (usize, Option<&Arc<AtomicBool>>),
) -> Result<VideoDecoder, MediaError> {
    managed_result(
        VideoDecoder::open_resolved_threads(path, fps, max_width, input, threads, stop),
        asset,
        path,
        &input.description,
        input.assumption,
    )
}

/// PF1 S2b-1: what a reader opens: today's managed decoder for one source.
#[derive(Clone)]
pub(crate) struct SourceSpec {
    asset: AssetId,
    path: std::path::PathBuf,
    certified: Option<crate::owned_io::CertifiedSource>,
    legacy_media: Option<kinewright_core::LegacyMediaGrant>,
    fps: Rational,
    input: ResolvedInput,
    max_width: Option<u32>,
    /// Working bytes of one frame (S1d's f).
    pub(crate) frame_bytes: usize,
    /// Amendment R54 (K-1): d, a decoded frame's bytes as a refill keeps it.
    pub(crate) decoded_bytes: usize,
}

impl SourceSpec {
    pub(crate) fn check_authority(&self) -> Result<(), MediaError> {
        if let Some(source) = &self.certified {
            source.check_read_authority()?;
        }
        self.legacy_media
            .as_ref()
            .map_or(Ok(()), kinewright_core::LegacyMediaGrant::check)
    }
    pub(crate) fn reader_work(
        &self,
    ) -> Result<Option<kinewright_core::LegacyMediaWork>, MediaError> {
        self.legacy_media
            .as_ref()
            .map(kinewright_core::LegacyMediaGrant::begin)
            .transpose()
    }
    /// Open with `threads` frame threads; errors as the renderer's open.
    /// Amendment R43 (RS-1, note 1): a reader's open. A set `stop` flag
    /// cancels it before the file opens, interrupts its IO (and every later
    /// seek and read), and turns whatever the open returns into
    /// `Cancelled`, so a retired reader keeps no file it opened.
    pub(crate) fn open(
        &self,
        threads: usize,
        stop: &Arc<AtomicBool>,
    ) -> Result<VideoDecoder, MediaError> {
        let stopped = || stop.load(Ordering::Acquire);
        if stopped() {
            return Err(MediaError::Cancelled);
        }
        let opened = self.open_decoder(threads, Some(stop));
        if stopped() {
            return Err(MediaError::Cancelled);
        }
        opened
    }

    fn open_decoder(
        &self,
        threads: usize,
        stop: Option<&Arc<AtomicBool>>,
    ) -> Result<VideoDecoder, MediaError> {
        let path = &self.path;
        if let Some(source) = &self.certified {
            return VideoDecoder::open_resolved_certified(
                path,
                self.fps,
                self.max_width,
                &self.input,
                source,
                stop,
            );
        }
        let _access = crate::locator::LocatorAccess::enter(
            self.legacy_media
                .as_ref()
                .ok_or(MediaError::MediaAdmissionRequired)?,
        )?;
        let decoder = open_managed(
            self.asset,
            path,
            self.fps,
            self.max_width,
            &self.input,
            (threads, stop),
        )?;
        #[cfg(feature = "blood-smear")]
        let decoder = if stop.is_some() {
            decoder.with_preview_decoder(threads)?
        } else {
            decoder
        };
        Ok(decoder)
    }

    /// K-1 (review B F1): the size this source's frames convert to, read
    /// from the decoder a reader would open (one thread) and kept in
    /// `sizes`; an open's failure is the reader's, wrapped as it wraps.
    fn measure(
        &self,
        key: &VideoSourceKey,
        sizes: &mut FrameSizes,
    ) -> Result<((u32, u32), usize), MediaError> {
        if let Some(size) = sizes.get(key) {
            return Ok(*size);
        }
        let opened = self.open_decoder(1, None);
        let opened = opened?;
        let size = (opened.frame_size(), opened.decoded_frame_bytes());
        sizes.insert(key.clone(), size);
        Ok(size)
    }

    /// The frame at `at`, exactly as the renderer's Seek or Sequential
    /// window would cache it (continuing from the decoder's cursor). PF1
    /// S2c S-2: a `paused` job's frame continues only inside S-2's domain.
    /// Amendment R53 [S2c]: `refill` is a paused refill's window start (`at`
    /// is its t) and (Amendment R63, F2) the window times it keeps: only
    /// `at` is converted and those window frames are kept;
    /// a kept frame at `at` is converted without decoding; any other decode
    /// drops the kept frames. Amendment R57 [S2c]: first, the kept frames
    /// outside `discard` ([low, bound], Amendment R61) are dropped.
    /// MO4: a frame of a `backwards` run is decoded forward from the cursor
    /// over the frames the clip leaves out.
    pub(crate) fn decode(
        &self,
        decoder: &mut VideoDecoder,
        at: i64,
        (paused, backwards): (bool, bool),
        (refill, discard): (Option<Refill>, Option<(i64, i64)>),
    ) -> Result<WorkingFrame, MediaError> {
        self.check_authority()?;
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        decoder.check_certified()?;
        if let Some(keep) = discard {
            decoder.discard_kept_outside(keep);
        }
        let mut window = FrameCache::new(1);
        if let Some((start, retain)) = refill.filter(|_| paused) {
            let window_times = (TimeCode(start), TimeCode(at));
            decoder.decode_refill(window_times, retain, &mut window)?;
        } else if let Some(frame) = decoder.convert_retained(at) {
            return frame;
        } else if paused {
            decoder.drop_retained();
            decoder.decode_paused(decoder.cursor(), TimeCode(at), &mut window)?;
        } else {
            decoder.drop_retained();
            if backwards && decoder.is_near(TimeCode(at)) {
                decoder.decode_onward(TimeCode(at), &mut window)?;
            } else {
                decoder.decode_window_sequential(TimeCode(at), TimeCode(at), &mut window)?;
            }
        }
        let frame = window.frame_at_or_before(TimeCode(at));
        frame.ok_or_else(|| no_frame(self.asset, TimeCode(at)))
    }
}

/// Amendment R53 / R63 [S2c]: a paused refill's window start and the
/// window times it keeps (F2: the window less the ring's times).
pub(crate) type Refill = (i64, BTreeSet<i64>);

/// PF1 S2b-1: a transport job's demand on the readers.
#[derive(Default)]
pub(crate) struct ReaderDemand {
    #[cfg(feature = "blood-smear")]
    pub(crate) upcoming_title: Option<(TimeCode, TitleCacheKey)>,
    /// Each video layer's (source, time), in z-order.
    pub(crate) required: Vec<(VideoSourceKey, i64)>,
    /// Per source: what opens it, and its lookahead times, nearest first.
    pub(crate) sources: HashMap<VideoSourceKey, (SourceSpec, Vec<i64>)>,
    pub(crate) paired_sources: Vec<VideoSourceKey>,
    /// K-1: G, the job's generated raster bytes (titles and solids).
    pub(crate) generated: usize,
    /// The rasters G counts (review B S2: only those not resident are
    /// reserved).
    generated_keys: Vec<TitleCacheKey>,
    /// S-3 [S2c]: per required source, its clip's in-point (a backward
    /// window's floor; a freeze clip's is its frame).
    pub(crate) in_points: HashMap<VideoSourceKey, i64>,
}

impl ReaderDemand {
    /// K-2 (review B S2, R38 D3): the bytes of the job's generated rasters
    /// that `charged` does not hold. A raster that another path cached (a
    /// thumbnail, K-3's synchronous render) but nothing charges counts as
    /// missing: cache membership is not a charge.
    pub(crate) fn generated_uncharged(&self, charged: &HashSet<TitleCacheKey>) -> usize {
        (self.generated_keys.iter())
            .filter(|key| !charged.contains(key))
            .map(|key| working_bytes(key.1))
            .fold(0, usize::saturating_add)
    }
}

/// K-1 (review B F1): each source's frame size, measured once from the
/// decoder a reader opens. Amendment R41 (U-1): kept while the source is in
/// the document and not cleared, for at most `SOURCE_MEMORY` sources.
/// Amendment R54: with d, a decoded frame's bytes.
pub(crate) type FrameSizes = crate::sched::SourceMemory<VideoSourceKey, ((u32, u32), usize)>;

/// Amendment R41: the reader keys of every source in `document` at `scale`.
pub(crate) fn document_source_keys(
    document: &Document,
    scale: RenderScale,
    inputs: Option<&crate::owned_io::PlaybackInputs>,
    legacy: Option<&kinewright_core::LegacyMediaGrant>,
) -> HashSet<VideoSourceKey> {
    (document.media_pool.iter())
        .map(|asset| {
            source_key(
                &document.color_context.management,
                asset,
                scale,
                inputs,
                legacy,
            )
        })
        .collect()
}

/// The job's required frames at `at`, then up to `horizon` frames of
/// lookahead, each source's ring holding S1d's window
/// clamp(⌊(C − G) / (n·f)⌋, 1, `PREFETCH_FRAMES` + 1). A document the
/// render will refuse gives no demand (the render reports why).
///
/// K-1 (review B F1): f is the size the source's decoder converts to,
/// measured into `sizes`; the asset's optional resolution is never
/// trusted, so a missing or mismatched one charges the actual bytes. A
/// source that cannot be opened fails the job with the open's error.
#[cfg(test)]
pub(crate) fn reader_demand(
    document: &Document,
    at: TimeCode,
    resolution: (u32, u32),
    scale: RenderScale,
    horizon: i64,
    sizes: &mut FrameSizes,
) -> Result<ReaderDemand, MediaError> {
    reader_demand_with_inputs(
        document,
        at,
        resolution,
        scale,
        horizon,
        sizes,
        None,
        Some(&crate::locator::fixture_grant()),
    )
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one demand admission keeps authority, source measurement and cache budgeting together"
)]
pub(crate) fn reader_demand_with_inputs(
    document: &Document,
    at: TimeCode,
    resolution: (u32, u32),
    scale: RenderScale,
    horizon: i64,
    sizes: &mut FrameSizes,
    inputs: Option<&crate::owned_io::PlaybackInputs>,
    legacy_media: Option<&kinewright_core::LegacyMediaGrant>,
) -> Result<ReaderDemand, MediaError> {
    if let Some(inputs) = inputs {
        inputs.check_read_authority()?;
    }
    if inputs.is_none() {
        legacy_media
            .ok_or(MediaError::MediaAdmissionRequired)?
            .check()?;
    }
    let mut demand = ReaderDemand::default();
    let mut generated = 0usize;
    let mut ahead: Vec<(VideoSourceKey, backwards::Ahead)> = Vec::new();
    let mut unmeasured: Vec<VideoSourceKey> = Vec::new();
    let in_points: HashMap<ClipId, TimeCode> = document
        .reachable_tracks()
        .into_iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.content.is_media())
        .map(|clip| (clip.id, clip.source_range.start))
        .collect();
    let last = (at.0.saturating_add(horizon)).min(document.duration.0 - 1);
    for frame in at.0..=last.max(at.0) {
        let Ok(layers) = visual_layers_at(document, TimeCode(frame)) else {
            break;
        };
        let rasters = content_rasters(&layers, document.resolution, resolution);
        for (layer, resolution) in rasters {
            let video = match layer {
                TimelineVisualLayer::Video(video) => video,
                TimelineVisualLayer::Title(layer) if frame == at.0 => {
                    let content = Generated::Title(layer.title.clone().settled(resolution));
                    demand
                        .generated_keys
                        .push(generated_key(document, layer.clip, resolution, content));
                    generated = generated.saturating_add(working_bytes(resolution));
                    continue;
                }
                #[cfg(feature = "blood-smear")]
                TimelineVisualLayer::Title(layer)
                    if demand.upcoming_title.is_none()
                        && !demand.generated_keys.iter().any(|key| key.0 == layer.clip) =>
                {
                    if let Some(clip) = document.clip(layer.clip)
                        && clip.timeline_start.0 == frame
                        && let Some(title) = clip.content.title()
                        && title.words_revealed_curve.is_none()
                        && title.lettering.is_none()
                    {
                        let content = Generated::Title(layer.title.clone().settled(resolution));
                        demand.upcoming_title = Some((
                            TimeCode(frame),
                            generated_key(document, layer.clip, resolution, content),
                        ));
                    }
                    continue;
                }
                TimelineVisualLayer::Solid(layer) if frame == at.0 => {
                    let content = Generated::Solid([layer.color.r, layer.color.g, layer.color.b]);
                    demand
                        .generated_keys
                        .push(generated_key(document, layer.clip, resolution, content));
                    generated = generated.saturating_add(working_bytes(resolution));
                    continue;
                }
                _ => continue,
            };
            let Some(asset) = document.asset(video.source.asset) else {
                continue;
            };
            let key = source_key(
                &document.color_context.management,
                asset,
                scale,
                inputs,
                legacy_media,
            );
            let max_width = key.max_width;
            if unmeasured.contains(&key) {
                continue;
            }
            if !demand.sources.contains_key(&key) {
                let input = match resolve_input(&document.color_context.management, asset) {
                    Ok(input) => input,
                    Err(_) if frame != at.0 => {
                        unmeasured.push(key);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let mut spec = SourceSpec {
                    asset: asset.id,
                    path: asset.path.clone(),
                    certified: inputs.map(|inputs| inputs.source(asset.id)).transpose()?,
                    legacy_media: legacy_media.cloned(),
                    fps: asset.fps,
                    input,
                    max_width,
                    frame_bytes: 0,
                    decoded_bytes: 0,
                };
                // R38 D1: only a required source's failure is the job's.
                // A lookahead-only source that cannot be measured is left
                // out of this job's plan; it is measured again when a later
                // job requires it, and fails that job then.
                match spec.measure(&key, sizes) {
                    Ok((size, decoded)) => {
                        spec.frame_bytes = working_bytes(size);
                        spec.decoded_bytes = decoded;
                    }
                    Err(_) if frame != at.0 => {
                        unmeasured.push(key);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                demand.sources.insert(key.clone(), (spec, Vec::new()));
            }
            for time in source_times(&video.source) {
                if frame == at.0 {
                    let floor = in_points
                        .get(&video.source.clip)
                        .map_or(time, |start| start.0);
                    demand.in_points.insert(key.clone(), floor);
                    demand.required.push((key.clone(), time));
                } else if !ahead.iter().any(|(k, it)| (k, it.time) == (&key, time)) {
                    ahead.push((key.clone(), backwards::Ahead { time, frame }));
                }
            }
        }
    }
    let n = demand.sources.len().max(1);
    let cap = usize::try_from(PREFETCH_FRAMES + 1).unwrap_or(1);
    for (key, (spec, lookahead)) in &mut demand.sources {
        let window = match spec.frame_bytes {
            0 => 1,
            f => (FRAME_CACHE_BYTE_BUDGET.saturating_sub(generated) / f.saturating_mul(n))
                .clamp(1, cap),
        };
        let required: Vec<i64> = (demand.required.iter())
            .filter_map(|(k, t)| (k == key).then_some(*t))
            .collect();
        let candidates = (ahead.iter())
            .filter(|(k, it)| k == key && !required.contains(&it.time))
            .map(|(_, it)| *it);
        let future = source_lookahead(at.0, &required, window, candidates);
        if required.len() == 2 && consecutive_pairs(at.0, &future) {
            demand.paired_sources.push(key.clone());
        }
        lookahead.extend(future.into_iter().map(|it| it.time));
    }
    demand.generated = generated;
    Ok(demand)
}

fn consecutive_pairs(at: i64, ahead: &[backwards::Ahead]) -> bool {
    !ahead.is_empty()
        && ahead.len().is_multiple_of(2)
        && (at + 1..)
            .zip(ahead.as_chunks::<2>().0)
            .all(|(frame, pair)| pair[0].frame == frame && pair[1].frame == frame)
}

fn source_lookahead(
    at: i64,
    required: &[i64],
    window: usize,
    mut candidates: impl Iterator<Item = backwards::Ahead>,
) -> Vec<backwards::Ahead> {
    let room = window.saturating_sub(required.len());
    let mut ahead: Vec<_> = candidates.by_ref().take(room).collect();
    if let [a, b] = required
        && a.abs_diff(*b) > 1
        && room >= 3
        && !room.is_multiple_of(2)
        && ahead.len() == room
        && let Some(next) = candidates.next()
    {
        let pairs = (at + 1..=next.frame).flat_map(|frame| [frame, frame]);
        let frames = ahead.iter().map(|it| it.frame).chain([next.frame]);
        if frames.eq(pairs) {
            ahead.pop();
        }
    }
    backwards::whole_runs(at, required, window, &mut ahead);
    ahead
}

/// The source frames a layer needs: the one it shows, and the one after it
/// when the clip mixes the two.
fn source_times(source: &TimelineSource) -> impl Iterator<Item = i64> + use<> {
    let next = (source.next > 0).then(|| source.source_at.0.saturating_add(1));
    std::iter::once(source.source_at.0).chain(next)
}

/// One proof's actual reads, in stable source order. A frame requested by
/// several layers counts once. A layer mixing two frames requests both.
pub(crate) type InputReports = kinewright_core::InputTransformEvidence;

struct VideoSource {
    decoder: VideoDecoder,
    cache: FrameCache<SourceFrame>,
    travel: backwards::Travel,
    /// Counts this open decoder in its engine's gauge while it lives.
    _counted: Option<DecoderHold>,
}

/// PF1 R-5 `sync_decoders` (review B F4): one engine's open decoders, over
/// every renderer it builds (preview, proofs, export).
#[derive(Debug, Clone, Default)]
pub(crate) struct DecoderGauge(Arc<std::sync::atomic::AtomicU64>);

thread_local! {
    /// The gauge renderers built on this thread count their decoders in.
    static DECODER_GAUGE: std::cell::RefCell<Option<DecoderGauge>> =
        const { std::cell::RefCell::new(None) };
}

impl DecoderGauge {
    /// The gauge active on the current thread, if any.
    pub(crate) fn current() -> Option<Self> {
        DECODER_GAUGE.with(|gauge| gauge.borrow().clone())
    }

    /// Decoders open now.
    pub(crate) fn open(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Run `build` with this gauge current: the renderers it builds on this
    /// thread count their decoders here.
    pub(crate) fn scope<T>(&self, build: impl FnOnce() -> T) -> T {
        struct Restore(Option<DecoderGauge>);
        impl Drop for Restore {
            fn drop(&mut self) {
                DECODER_GAUGE.with(|gauge| *gauge.borrow_mut() = self.0.take());
            }
        }
        let previous = DECODER_GAUGE.with(|gauge| gauge.borrow_mut().replace(self.clone()));
        let _restore = Restore(previous);
        build()
    }

    fn hold(&self) -> DecoderHold {
        (self.0).fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        DecoderHold(Arc::clone(&self.0))
    }
}

/// One open decoder in a gauge, released when its source drops.
struct DecoderHold(Arc<std::sync::atomic::AtomicU64>);

impl Drop for DecoderHold {
    fn drop(&mut self) {
        (self.0).fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// PF1 K-6: the preview renderer's demand for the frame being rendered: its
/// active sources with their demand points, and its generated raster bytes.
#[derive(Default)]
struct PreviewDemand {
    sources: HashMap<VideoSourceKey, Vec<TimeCode>>,
    generated: usize,
}

impl PreviewDemand {
    /// The Sequential window clamp(⌊(C − G) / (n·f)⌋, 1, `PREFETCH_FRAMES` + 1),
    /// as a prefetch count past the demanded frame.
    fn prefetch(&self, budget: usize, frame_bytes: usize) -> i64 {
        if frame_bytes == 0 {
            return 0;
        }
        let per_source = frame_bytes.saturating_mul(self.sources.len().max(1));
        let window = budget.saturating_sub(self.generated) / per_source;
        let cap = usize::try_from(PREFETCH_FRAMES + 1).unwrap_or(1);
        i64::try_from(window.clamp(1, cap) - 1).unwrap_or(0)
    }
}

/// PF1 K-6 (re-review nit): the preview demand set aside for a thumbnail,
/// restored when this drops, on return or while unwinding.
struct PreviewAside<'a> {
    renderer: &'a mut FrameRenderer,
    preview: Option<PreviewDemand>,
}

impl<'a> PreviewAside<'a> {
    fn new(renderer: &'a mut FrameRenderer) -> Self {
        let preview = renderer.preview.take();
        Self { renderer, preview }
    }
}

impl Drop for PreviewAside<'_> {
    fn drop(&mut self) {
        self.renderer.preview = self.preview.take();
    }
}

/// Decoder slot identity inside [`FrameRenderer`]. Preview and seek renders
/// always use `slot = 0`; sequential export allocates distinct slots when
/// overlapping tracks read the same source asset at different timestamps so
/// they do not ping-pong a single decoder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DecoderSlotKey {
    source: VideoSourceKey,
    slot: u32,
}

impl DecoderSlotKey {
    const fn primary(source: VideoSourceKey) -> Self {
        Self { source, slot: 0 }
    }
}

pub(crate) struct RenderSequence<'a> {
    document: &'a Document,
    validation: OnceCell<Result<(), Box<kinewright_core::OpError>>>,
}

impl<'a> RenderSequence<'a> {
    pub(crate) fn new(document: &'a Document) -> Self {
        Self {
            document,
            validation: OnceCell::new(),
        }
    }

    fn validated(&self) -> Result<&'a Document, MediaError> {
        self.validation
            .get_or_init(|| self.document.validate().map_err(Box::new))
            .clone()
            .map_err(MediaError::InvalidDocument)?;
        Ok(self.document)
    }
}

/// The single frame-rendering path used by both playback preview and export.
pub(crate) struct FrameRenderer {
    video_sources: HashMap<DecoderSlotKey, VideoSource>,
    source_order: VecDeque<DecoderSlotKey>,
    compositor: Compositor,
    title_rasterizer: crate::title::TitleRasterizer,
    title_cache: HashMap<TitleCacheKey, WorkingFrame>,
    title_order: VecDeque<TitleCacheKey>,
    /// K-1: during a scheduled render, the title rasters it used; the
    /// cache keeps only these after it (the preview accounts for them).
    used_titles: Option<HashSet<TitleCacheKey>>,
    /// Generated rasters made (cache misses), for review B S2's witness.
    #[cfg(test)]
    pub(crate) rasterized: usize,
    /// Count calls even on cache hits. A playing screen requests each source
    /// once, independently of the number of poses that sample its texture.
    #[cfg(test)]
    pub(crate) video_requests: usize,
    cache_budget: usize,
    /// PF1 K-6: `Some` for the preview renderer (window cap and eviction by
    /// distance); `None` keeps today's policy for proofs and benches.
    preview: Option<PreviewDemand>,
    /// Sequential delivery export: split cache prefetch across active video
    /// streams and assign distinct decoder slots when overlapping tracks read
    /// one asset at different source timestamps.
    sequential_export: bool,
    /// Certified sources whose memory budget did not fit an extra sequential
    /// decoder slot; reuse slot 0 rather than retrying and failing the export.
    single_slot_sources: HashSet<VideoSourceKey>,
    /// MO4: which frame this renderer is on, and whether each of its layers
    /// has a decoder to itself.
    frame_count: u64,
    apart: bool,
    /// CC4 2.4: the verified lattices every `technical_lut` / `creative_look`
    /// node resolves against. Bound by the caller to the asset hashes of the
    /// document it is about to render; the renderer never opens a LUT file for
    /// a managed node.
    ///
    /// The library is **document-local**. A `FrameRenderer` that is handed
    /// documents from more than one project - the playback worker, the
    /// thumbnail path - must rebind before each of them, because a
    /// `LutAssetId` means nothing outside the document that allocated it.
    ///
    /// An empty library is the honest default for a renderer nobody has bound:
    /// a document with an active LUT node then fails the render with
    /// `missing_lut_asset` instead of quietly dropping the look.
    lut_library: Arc<LutLibrary>,
    models: crate::model::ModelCache,
    inputs: Option<Arc<crate::owned_io::PlaybackInputs>>,
    export_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    legacy_media: Option<kinewright_core::LegacyMediaGrant>,
    /// The engine gauge current when this renderer was built, if any.
    decoders: Option<DecoderGauge>,
}

impl Drop for FrameRenderer {
    fn drop(&mut self) {
        crate::frame::clear_working_buffer_pool();
    }
}

impl FrameRenderer {
    #[cfg(test)]
    pub(crate) fn legacy_preview_fixture(gpu: GpuContext) -> Self {
        let mut renderer = Self::new_preview(gpu);
        renderer.set_legacy_media(Some(crate::locator::fixture_grant()));
        renderer
    }
    #[cfg(test)]
    pub(crate) fn legacy_fixture(gpu: GpuContext) -> Self {
        let mut renderer = Self::new(gpu);
        renderer.set_legacy_media(Some(crate::locator::fixture_grant()));
        renderer
    }
    pub(crate) fn legacy_grant(&self) -> Option<&kinewright_core::LegacyMediaGrant> {
        self.legacy_media.as_ref()
    }
    /// The authority this renderer serves, to restore after a borrowed render.
    pub(crate) fn authority(
        &self,
    ) -> (
        Option<Arc<crate::owned_io::PlaybackInputs>>,
        Option<kinewright_core::LegacyMediaGrant>,
    ) {
        (self.inputs.clone(), self.legacy_media.clone())
    }
    pub(crate) fn restore_authority(
        &mut self,
        (inputs, legacy): (
            Option<Arc<crate::owned_io::PlaybackInputs>>,
            Option<kinewright_core::LegacyMediaGrant>,
        ),
    ) {
        if inputs.is_some() {
            self.set_inputs(inputs);
        } else {
            self.set_inputs(None);
            self.set_legacy_media(legacy);
        }
    }
    pub(crate) fn set_legacy_media(&mut self, grant: Option<kinewright_core::LegacyMediaGrant>) {
        if grant.is_some() {
            self.set_inputs(None);
        }
        self.legacy_media = grant;
    }
    pub(crate) fn new(gpu: GpuContext) -> Self {
        Self::for_proof(gpu, None)
    }

    pub(crate) fn for_proof(gpu: GpuContext, domain_frame: Option<i64>) -> Self {
        Self {
            decoders: DECODER_GAUGE.with(|gauge| gauge.borrow().clone()),
            video_sources: HashMap::new(),
            source_order: VecDeque::new(),
            compositor: Compositor::for_proof(gpu, domain_frame),
            title_rasterizer: crate::title::TitleRasterizer::new(),
            title_cache: HashMap::new(),
            title_order: VecDeque::new(),
            used_titles: None,
            #[cfg(test)]
            rasterized: 0,
            #[cfg(test)]
            video_requests: 0,
            cache_budget: FRAME_CACHE_BYTE_BUDGET,
            preview: None,
            sequential_export: false,
            single_slot_sources: HashSet::new(),
            frame_count: 0,
            apart: false,
            lut_library: Arc::new(LutLibrary::default()),
            models: crate::model::ModelCache::default(),
            inputs: None,
            export_stop: None,
            legacy_media: None,
        }
    }

    /// PF1 K-6: the playback preview's renderer.
    pub(crate) fn new_preview(gpu: GpuContext) -> Self {
        let mut renderer = Self::new(gpu);
        renderer.preview = Some(PreviewDemand::default());
        renderer
    }

    /// Sequential delivery export renderer: splits prefetch across concurrent
    /// video streams and keeps separate decoder slots when overlapping clips
    /// read the same source asset at different timestamps.
    pub(crate) fn new_export(gpu: GpuContext) -> Self {
        let mut renderer = Self::new(gpu);
        renderer.sequential_export = true;
        renderer
    }

    #[cfg(test)]
    pub(crate) fn legacy_export_fixture(gpu: GpuContext) -> Self {
        let mut renderer = Self::new_export(gpu);
        renderer.set_legacy_media(Some(crate::locator::fixture_grant()));
        renderer
    }

    /// Bind the verified LUT library this renderer resolves LUT nodes against
    /// (CC4 2.4).
    ///
    /// The compositor's atlas cache keys on the identity of the verified
    /// lattices themselves and retains a strong `Arc` to each one, so a
    /// rebuilt library whose assets parsed into fresh allocations misses the
    /// cache and re-uploads: a restored or replaced asset can never be served
    /// from a stale atlas. An unchanged library that hands back the same
    /// lattices still hits, which is what keeps steady-state playback from
    /// re-uploading the atlas every frame.
    pub(crate) fn set_inputs(&mut self, inputs: Option<Arc<crate::owned_io::PlaybackInputs>>) {
        if inputs.is_some() {
            self.legacy_media = None;
        }
        let same = match (&self.inputs, &inputs) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.clear();
            self.inputs = inputs;
        }
    }
    pub(crate) fn set_export_stop(&mut self, cancellation: &kinewright_core::ExportCancellation) {
        self.export_stop = Some(cancellation.shared_signal());
    }

    pub(crate) fn set_lut_library(&mut self, library: Arc<LutLibrary>) {
        self.lut_library = library;
    }

    pub(crate) fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.compositor.set_wake(wake);
    }
    pub(crate) fn maintain(&self) {
        self.compositor.maintain();
    }
    pub(crate) fn maintenance_deadline(&self) -> Option<std::time::Instant> {
        self.compositor.maintenance_deadline()
    }
    pub(crate) fn upload_available(&self) -> bool {
        self.compositor.upload_available()
    }

    pub(crate) fn clear(&mut self) -> CacheStats {
        let stats = self.cache_stats();
        self.compositor.clear_residency();
        self.models = crate::model::ModelCache::default();
        self.video_sources.clear();
        self.source_order.clear();
        self.single_slot_sources.clear();
        self.title_cache.clear();
        self.title_order.clear();
        stats
    }

    pub(crate) fn cache_stats(&self) -> CacheStats {
        let frame_count = self
            .video_sources
            .values()
            .map(|source| source.cache.len())
            .sum::<usize>();
        let frame_bytes = self.cache_bytes();
        let title_bytes = self.title_cache_bytes();
        CacheStats {
            file_count: u64::try_from(frame_count.saturating_add(self.title_cache.len()))
                .unwrap_or(u64::MAX),
            bytes: u64::try_from(frame_bytes.saturating_add(title_bytes)).unwrap_or(u64::MAX),
        }
    }

    /// Return the configured aggregate working-cache budget for objective
    /// media evidence. This remains crate-visible and test-only so production
    /// callers cannot make cache policy part of the public API.
    #[cfg(test)]
    pub(crate) const fn cache_budget_bytes(&self) -> usize {
        self.cache_budget
    }

    /// Return the number of real working-frame evictions observed by the
    /// managed renderer. This is a test-only diagnostic for the bounded-cache
    /// evidence fixture; production cache policy remains unchanged.
    #[cfg(test)]
    pub(crate) fn cache_eviction_count(&self) -> usize {
        self.video_sources
            .values()
            .map(|source| source.cache.eviction_count())
            .sum()
    }

    /// The bytes of every video frame held now, ready to show or kept as the
    /// decoder made it. Counted apart from what the budget works with.
    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        (self.video_sources.values())
            .map(|source| source.cache.byte_len() + source.decoder.kept_bytes())
            .sum()
    }

    /// Total decoder seeks across video sources — the test-only churn
    /// signal. A pinned still decodes once (one seek) no matter how many
    /// frames render from it; production decode policy is unchanged.
    #[cfg(test)]
    pub(crate) fn video_seek_count(&self) -> u64 {
        self.video_sources
            .values()
            .map(|source| source.decoder.seek_count())
            .sum()
    }

    /// Composite one project frame for the document's monitoring target.
    ///
    /// CC1 2.2.6 requires the monitor transform to be selected from the
    /// monitoring `ColorDescription`, so the document's own description is
    /// handed to the compositor rather than a compositor default.
    ///
    /// # Errors
    ///
    /// Returns a media error when the colour context, decode, or GPU
    /// readback fails.
    pub(crate) fn render(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<FrameTexture, MediaError> {
        let purpose = MonitorPurpose::Proof;
        let rendered =
            self.render_timed(document, project_at, resolution, (scale, strategy), purpose);
        rendered.map(|(frame, _)| frame)
    }

    /// PF1 G-1: [`Self::render`] for the live preview monitor, the only
    /// caller whose encode goes through the exact BT.709 table.
    pub(crate) fn render_live(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<FrameTexture, MediaError> {
        let purpose = MonitorPurpose::LiveMonitor;
        let rendered =
            self.render_timed(document, project_at, resolution, (scale, strategy), purpose);
        rendered.map(|(frame, _)| frame)
    }

    /// PF1 K-6 (review B F5): a thumbnail on the preview renderer keeps
    /// today's policy: it neither rebuilds the preview's demand nor runs its
    /// window, pins or distance eviction.
    pub(crate) fn render_thumbnail(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
    ) -> Result<FrameTexture, MediaError> {
        let aside = PreviewAside::new(self);
        let strategy = DecodeStrategy::Seek;
        aside
            .renderer
            .render(document, project_at, resolution, scale, strategy)
    }

    /// MO2 R28 (ME13): [`Self::render`] and its compositor frame time —
    /// render, readback and monitor encode, the decoded layers resident.
    pub(crate) fn render_timed(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        (scale, strategy): (RenderScale, DecodeStrategy),
        purpose: MonitorPurpose,
    ) -> Result<(FrameTexture, std::time::Duration), MediaError> {
        self.render_monitor_from(
            document,
            project_at,
            resolution,
            (scale, Video::Decode(strategy)),
            purpose,
        )
    }

    /// PF1 S2b-1: the live monitor from the readers' frames (C-5: the same
    /// layers, compositor and encode as [`Self::render_live`]).
    pub(crate) fn render_scheduled(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        frames: &SuppliedFrames,
    ) -> Result<FrameTexture, MediaError> {
        let purpose = MonitorPurpose::LiveMonitor;
        let video = (scale, Video::Supplied(frames));
        self.used_titles = Some(HashSet::new());
        let rendered = self.render_monitor_from(document, project_at, resolution, video, purpose);
        let used = self.used_titles.take().unwrap_or_default();
        self.title_cache.retain(|key, _| used.contains(key));
        self.title_order.retain(|key| used.contains(key));
        rendered.map(|(frame, _)| frame)
    }

    /// Amendment R41's witness: the sources a synchronous decoder is open on.
    #[cfg(test)]
    pub(crate) fn source_keys(&self) -> Vec<VideoSourceKey> {
        self.video_sources
            .keys()
            .map(|key| key.source.clone())
            .collect()
    }

    /// H-7: whether a synchronous decoder is open.
    pub(crate) fn has_sources(&self) -> bool {
        !self.video_sources.is_empty()
    }

    /// H-7: close the synchronous decoders and drop their frames (the
    /// preview parks; G15).
    pub(crate) fn release_sources(&mut self) {
        self.video_sources.clear();
        self.source_order.clear();
        self.single_slot_sources.clear();
        crate::frame::clear_working_buffer_pool();
    }

    /// K-1: the bytes of the title rasters cached now.
    pub(crate) fn title_bytes(&self) -> usize {
        self.title_cache_bytes()
    }

    /// R38 D3: each cached generated raster and its bytes.
    pub(crate) fn title_entries(&self) -> Vec<(TitleCacheKey, usize)> {
        (self.title_cache.iter())
            .map(|(key, frame)| (key.clone(), frame.byte_len()))
            .collect()
    }

    /// R38 D3: drop these cached rasters (never called under `Sched`).
    pub(crate) fn drop_titles(&mut self, keys: &HashSet<TitleCacheKey>) {
        self.title_cache.retain(|key, _| !keys.contains(key));
        self.title_order.retain(|key| !keys.contains(key));
    }

    /// K-5: drop the cached title rasters (the preview is draining).
    pub(crate) fn clear_titles(&mut self) {
        self.title_cache.clear();
        self.title_order.clear();
    }

    fn render_monitor_from(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        (scale, video): (RenderScale, Video<'_>),
        purpose: MonitorPurpose,
    ) -> Result<(FrameTexture, std::time::Duration), MediaError> {
        let decoded_layers = self.decoded_layers(document, project_at, resolution, scale, video)?;
        let started = std::time::Instant::now();
        let layers = compositor_layers(&decoded_layers);
        let management = &document.color_context.management;
        let reference = management.working_reference;
        if reference.space == WorkingSpace::Hdr2020 {
            let frame = self
                .compositor
                .render_working_with_reference(
                    resolution,
                    &layers,
                    Some(&self.lut_library),
                    reference,
                )
                .and_then(|image| crate::managed_output::render_monitor(&image, management))
                .map_err(attribute_layer(&decoded_layers, project_at))?;
            return Ok((frame, started.elapsed()));
        }
        self.compositor
            .render_monitor_for(
                resolution,
                &layers,
                &document.color_context.monitoring,
                Some(&self.lut_library),
                purpose,
            )
            .map_err(attribute_layer(&decoded_layers, project_at))
            .map(|frame| (frame, started.elapsed()))
    }

    pub(crate) fn display_gpu(&self) -> GpuContext {
        self.compositor.display_gpu()
    }

    pub(crate) fn render_display(
        &mut self,
        document: &Document,
        at: TimeCode,
        resolution: (u32, u32),
        (scale, supplied, strategy): (RenderScale, Option<&SuppliedFrames>, DecodeStrategy),
        #[cfg(feature = "blood-smear")] upcoming: Option<&TitleCacheKey>,
        (encoder, slot): (
            &crate::display::DisplayEncoder,
            &mut crate::display::DisplaySlot,
        ),
    ) -> Result<(), MediaError> {
        let scheduled = supplied.is_some();
        if scheduled {
            #[cfg(not(feature = "blood-smear"))]
            let upcoming: Option<&TitleCacheKey> = None;
            self.used_titles = Some(upcoming.into_iter().cloned().collect());
        }
        let video = supplied.map_or(Video::Decode(strategy), Video::Supplied);
        let result = self
            .decoded_layers(document, at, resolution, scale, video)
            .and_then(|decoded| {
                self.compositor
                    .render_display(
                        resolution,
                        &compositor_layers(&decoded),
                        Some(&self.lut_library),
                        encoder,
                        slot,
                    )
                    .map_err(attribute_layer(&decoded, at))
            });
        if scheduled {
            let used = self.used_titles.take().unwrap_or_default();
            self.title_cache.retain(|key, _| used.contains(key));
            self.title_order.retain(|key| used.contains(key));
        }
        result
    }

    /// MO2 R28 (ME13) & JA-1 S5a L14: cap frame/title cache residency for bounded renders.
    pub(crate) fn set_cache_budget(&mut self, bytes: usize) {
        self.cache_budget = bytes;
    }

    /// Stage one project frame's visual layers once for L14 with/without-overlay delivery
    /// reference comparisons, evicting titles not used on this frame so residency stays O(1)
    /// across caption-heavy timelines.
    pub(crate) fn stage_delivery_layers(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<StagedDeliveryLayers, MediaError> {
        self.used_titles = Some(HashSet::new());
        let decoded = self.decoded_layers(
            document,
            project_at,
            resolution,
            scale,
            Video::Decode(strategy),
        );
        let used = self.used_titles.take().unwrap_or_default();
        self.title_cache.retain(|key, _| used.contains(key));
        self.title_order.retain(|key| used.contains(key));
        let layers = decoded?
            .into_iter()
            .map(|layer| (clip_track_order(document, layer.clip), layer))
            .collect();
        Ok(StagedDeliveryLayers { layers })
    }

    fn composite_delivery(
        &self,
        FrameTarget {
            document,
            resolution,
            lane,
            ..
        }: FrameTarget<'_>,
        layers: &[CompositorLayer<'_, DecodedLayer>],
    ) -> Result<DeliveryFrame, MediaError> {
        let management = &document.color_context.management;
        let reference = management.working_reference;
        if let Some(lane) = lane {
            let image = self.compositor.render_working_with_reference(
                resolution,
                layers,
                Some(&self.lut_library),
                reference,
            )?;
            return crate::managed_output::render_delivery(&image, management, lane)
                .map(|(frame, _)| frame);
        }
        if reference.space != WorkingSpace::Sdr709 {
            return Err(MediaError::ColorContextInvalid {
                field: "delivery",
                observed: "no output lane".into(),
                allowed: "SDR from HDR or YouTube HLG",
                location: None,
                reason: kinewright_core::ColorFailureKind::Settings,
            });
        }
        self.compositor.render_delivery_with_luts(
            resolution,
            layers,
            &document.color_context.delivery,
            Some(&self.lut_library),
        )
    }

    /// Render a previously staged frame through the exact export delivery compositor,
    /// optionally excluding one overlay clip for the L14 without-overlay reference.
    pub(crate) fn render_staged_delivery(
        &mut self,
        target: FrameTarget<'_>,
        staged: &StagedDeliveryLayers,
        excluded_clip: Option<ClipId>,
    ) -> Result<DeliveryFrame, MediaError> {
        let filtered: Vec<&DecodedLayer> = staged
            .layers
            .iter()
            .filter(|(_, layer)| excluded_clip.is_none_or(|id| layer.clip != id))
            .map(|(_, layer)| layer)
            .collect();
        self.render_refs(target, &filtered)
    }

    /// Stage a single overlay clip from its most visible in-cue frame (`visibility_at`),
    /// placed where the document places it at `placement_at`, so an outside-cue timing probe
    /// can inject a full-opacity reference even for fading or sliding entrances.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_single_clip_for_boundary(
        &mut self,
        document: &Document,
        clip_id: ClipId,
        visibility_at: TimeCode,
        placement_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<Option<StagedClipLayer>, MediaError> {
        if let Some(inputs) = &self.inputs {
            inputs.check_read_authority()?;
        }
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        document
            .validate()
            .map_err(|error| MediaError::InvalidDocument(Box::new(error)))?;
        validate_managed_context(document)?;
        let Some(spec) = boundary_layer(document, &[clip_id], (visibility_at, placement_at))?
        else {
            return Ok(None);
        };
        let layer = self.stage_one_layer(
            document,
            spec,
            (document.resolution, resolution),
            scale,
            Video::Decode(strategy),
            &mut std::iter::repeat(0),
            1,
            None,
        )?;
        Ok(Some(StagedClipLayer {
            track_order: clip_track_order(document, clip_id),
            layer,
        }))
    }

    /// Composite one project frame for the document's delivery target.
    ///
    /// CC1 5 permits only the final target, raster, and codec quantization to
    /// differ between preview/proof and export. Everything up to the output
    /// transform is the same production path as [`Self::render`].
    ///
    /// # Errors
    ///
    /// Returns a media error when the colour context, decode, or GPU
    /// readback fails.
    pub(crate) fn render_delivery(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<DeliveryFrame, MediaError> {
        let decoded_layers = self.decoded_layers(
            document,
            project_at,
            resolution,
            scale,
            Video::Decode(strategy),
        )?;
        let layers = compositor_layers(&decoded_layers);
        self.composite_delivery(FrameTarget::sdr(document, project_at, resolution), &layers)
            .map_err(attribute_layer(&decoded_layers, project_at))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_delivery_into(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> Result<(), MediaError> {
        let lane = (document.color_context.management.working_reference.space
            == WorkingSpace::Hdr2020)
            .then_some(DeliveryLane::SdrFromHdr);
        self.render_output_into(
            document, project_at, resolution, scale, strategy, lane, dst, dst_stride,
        )
        .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_output_into(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
        lane: Option<DeliveryLane>,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> Result<Option<crate::managed_output::FrameLight>, MediaError> {
        self.render_sequence_frame_into(
            &RenderSequence::new(document),
            project_at,
            resolution,
            (scale, strategy),
            lane,
            (dst, dst_stride),
        )
    }

    pub(crate) fn render_sequence_frame_into(
        &mut self,
        sequence: &RenderSequence<'_>,
        project_at: TimeCode,
        resolution: (u32, u32),
        (scale, strategy): (RenderScale, DecodeStrategy),
        lane: Option<DeliveryLane>,
        (dst, dst_stride): (&mut [u8], usize),
    ) -> Result<Option<crate::managed_output::FrameLight>, MediaError> {
        let decoded_layers = self.decoded_layers_with_inputs(
            sequence,
            project_at,
            resolution,
            scale,
            Video::Decode(strategy),
            None,
        )?;
        let layers = compositor_layers(&decoded_layers);
        let document = sequence.document;
        let management = &document.color_context.management;
        let reference = management.working_reference;
        if let Some(lane) = lane {
            return self
                .compositor
                .render_working_with_reference(
                    resolution,
                    &layers,
                    Some(&self.lut_library),
                    reference,
                )
                .and_then(|image| {
                    crate::managed_output::render_delivery_into(
                        &image, management, lane, dst, dst_stride,
                    )
                })
                .map(Some)
                .map_err(attribute_layer(&decoded_layers, project_at));
        }
        if reference.space != WorkingSpace::Sdr709 {
            return Err(MediaError::ColorContextInvalid {
                field: "delivery",
                observed: "no output lane".into(),
                allowed: "SDR from HDR or YouTube HLG",
                location: None,
                reason: kinewright_core::ColorFailureKind::Settings,
            });
        }
        self.compositor
            .render_delivery_into_with_luts(
                resolution,
                &layers,
                &document.color_context.delivery,
                Some(&self.lut_library),
                dst,
                dst_stride,
            )
            .map(|()| None)
            .map_err(attribute_layer(&decoded_layers, project_at))
    }

    #[cfg(test)]
    pub(crate) fn render_working(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
    ) -> Result<LinearRgbaImage, MediaError> {
        self.render_working_report(document, project_at, resolution, scale, strategy, None)
            .map(|(image, _)| image)
    }

    /// Composite one project frame's **scene-linear working surface** (CC6
    /// §2.2).
    ///
    /// Layers are resolved exactly as [`Self::render`] and
    /// [`Self::render_delivery`] resolve them — the same `decoded_layers`, the
    /// same `compositor_layers`, the same LUT library — and the only
    /// difference is the readback that is asked for: the `Rgba16Float`
    /// composite target read back verbatim, with no transfer and no clamp.
    ///
    /// # Errors
    ///
    /// Returns a media error when the colour context, decode, or GPU
    /// readback fails.
    pub(crate) fn render_working_report(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
        inputs: Option<&mut InputReports>,
    ) -> Result<(LinearRgbaImage, Vec<kinewright_core::NodeDomainReport>), MediaError> {
        let decoded_layers = self.decoded_layers_with_inputs(
            &RenderSequence::new(document),
            project_at,
            resolution,
            scale,
            Video::Decode(strategy),
            inputs,
        )?;
        let layers = compositor_layers(&decoded_layers);
        self.compositor
            .render_working_report(
                resolution,
                &layers,
                Some(&self.lut_library),
                document.color_context.management.working_reference,
            )
            .map_err(attribute_layer(&decoded_layers, project_at))
    }

    /// Render one clip's CC5 matte coverage instead of its colour.
    ///
    /// The layers are resolved exactly as [`Self::render`] resolves them — the
    /// same `visual_layers_at` order, the same decode, the same
    /// keyframe-evaluated effects — and the *target clip's* layer index is
    /// handed to the compositor, which composites that layer alone with the
    /// CC5 §3.2 matte-debug selector set. A clip that is not an active visual
    /// layer at this frame therefore cannot be proved, and fails typed rather
    /// than proving whatever layer happened to sit at that index.
    ///
    /// # Errors
    ///
    /// Returns the typed [`MatteProofError`] failures when the clip is not an
    /// active visual layer, or when its target node is missing, is not a
    /// colour node, is inactive at this frame, or carries no matte, plus the
    /// ordinary colour-context, decode, and GPU readback failures.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_matte(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        strategy: DecodeStrategy,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<MatteCoverage, MediaError> {
        let decoded_layers = self.decoded_layers(
            document,
            project_at,
            resolution,
            scale,
            Video::Decode(strategy),
        )?;
        let layer_index = decoded_layers
            .iter()
            .position(|layer| layer.clip == clip)
            .ok_or(MatteProofError::ClipNotVisible {
                clip,
                at: project_at,
            })?;
        let layers = compositor_layers(&decoded_layers);
        let coverage = self
            .compositor
            .render_matte_with_reference(
                resolution,
                &layers,
                Some(&self.lut_library),
                MatteRenderTarget {
                    layer_index,
                    clip,
                    effect,
                },
                document.color_context.management.working_reference,
            )
            .map_err(attribute_layer(&decoded_layers, project_at))?;
        let (width, height) = resolution;
        Ok(MatteCoverage {
            width,
            height,
            coverage,
        })
    }

    /// Decode and stage every visual layer for one project frame, in
    /// production z-order, before any output transform is selected.
    fn decoded_layers(
        &mut self,
        document: &Document,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        video: Video<'_>,
    ) -> Result<Vec<DecodedLayer>, MediaError> {
        self.decoded_layers_with_inputs(
            &RenderSequence::new(document),
            project_at,
            resolution,
            scale,
            video,
            None,
        )
    }

    fn decoded_layers_with_inputs(
        &mut self,
        sequence: &RenderSequence<'_>,
        project_at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
        video: Video<'_>,
        mut reports: Option<&mut InputReports>,
    ) -> Result<Vec<DecodedLayer>, MediaError> {
        if let Some(inputs) = &self.inputs {
            inputs.check_read_authority()?;
        }
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        // MO2 R8 (review-1 B1): every render root refuses an invalid
        // document defensively, disabled clips included, before resolving.
        let document = sequence.validated()?;
        validate_managed_context(document)?;
        let layer_specs = visual_layers_at(document, project_at)?;
        if let Video::Decode(_) = video {
            self.set_demand(document, &layer_specs, resolution, scale);
        }
        let (layer_slots, active_streams) =
            self.plan_sequential_slots(document, &layer_specs, scale, video);
        self.begin_frame(document, &layer_specs);
        let mut slots = layer_slots.into_iter();
        let mut decoded_layers = Vec::with_capacity(layer_specs.len());
        for layer in layer_specs {
            decoded_layers.push(self.stage_one_layer(
                document,
                layer,
                (document.resolution, resolution),
                scale,
                video,
                &mut slots,
                active_streams,
                reports.as_deref_mut(),
            )?);
        }
        Ok(decoded_layers)
    }

    /// Assign decoder slots and active stream count for one frame, one slot per
    /// layer [`content_rasters`] lists.
    /// Preview and seek renders keep slot 0; sequential non-preview renders
    /// give overlapping layers reading the same asset at different source times
    /// separate slots so each stream preserves its sequential continuation.
    fn plan_sequential_slots(
        &self,
        document: &Document,
        layer_specs: &[TimelineVisualLayer],
        scale: RenderScale,
        video: Video<'_>,
    ) -> (Vec<u32>, usize) {
        let layer_specs = content_rasters(layer_specs, document.resolution, document.resolution);
        if !self.sequential_export || !matches!(video, Video::Decode(DecodeStrategy::Sequential)) {
            return (vec![0; layer_specs.len()], 1);
        }
        let mut assigned: HashMap<(VideoSourceKey, TimeCode), u32> = HashMap::new();
        let mut claimed: HashMap<VideoSourceKey, HashSet<u32>> = HashMap::new();
        let mut slots = Vec::with_capacity(layer_specs.len());
        for (layer, _) in layer_specs {
            let TimelineVisualLayer::Video(layer) = layer else {
                slots.push(0);
                continue;
            };
            let Some(asset) = document.asset(layer.source.asset) else {
                slots.push(0);
                continue;
            };
            let key = source_key(
                &document.color_context.management,
                asset,
                scale,
                self.inputs.as_deref(),
                self.legacy_media.as_ref(),
            );
            if self.single_slot_sources.contains(&key) {
                assigned.insert((key, layer.source.source_at), 0);
                slots.push(0);
                continue;
            }
            let demand = (key.clone(), layer.source.source_at);
            if let Some(&slot) = assigned.get(&demand) {
                slots.push(slot);
                continue;
            }
            let used = claimed.entry(key.clone()).or_default();
            let preferred = self
                .video_sources
                .iter()
                .filter(|(slot_key, source)| {
                    slot_key.source == key
                        && !used.contains(&slot_key.slot)
                        && (source.cache.contains(layer.source.source_at)
                            || source.decoder.is_continuation(layer.source.source_at)
                            || source.decoder.keeps(layer.source.source_at)
                            || source.travel.reaches(layer.source.source_at))
                })
                .map(|(slot_key, _)| slot_key.slot)
                .min();
            let slot = preferred.unwrap_or_else(|| {
                (0..=u32::MAX)
                    .find(|candidate| !used.contains(candidate))
                    .unwrap_or(0)
            });
            used.insert(slot);
            assigned.insert(demand, slot);
            slots.push(slot);
        }
        (slots, assigned.len().max(1))
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "Stages one resolved layer with its sequential slot and active stream count"
    )]
    fn stage_one_layer(
        &mut self,
        document: &Document,
        layer: TimelineVisualLayer,
        // The authored raster of the timeline the layer is on, and the one it
        // is being drawn at.
        (authored, resolution): ((u32, u32), (u32, u32)),
        scale: RenderScale,
        video: Video<'_>,
        slots: &mut impl Iterator<Item = u32>,
        active_streams: usize,
        mut reports: Option<&mut InputReports>,
    ) -> Result<DecodedLayer, MediaError> {
        if let TimelineVisualLayer::Matted(TimelineMattedLayer { layer, matte }) = layer {
            let rasters = (authored, resolution);
            let mut stage = |layer: TimelineVisualLayer| {
                self.stage_one_layer(
                    document,
                    layer,
                    rasters,
                    scale,
                    video,
                    slots,
                    active_streams,
                    reports.as_deref_mut(),
                )
            };
            let mut staged = stage(*layer)?;
            let mut source = (matte.source)
                .map(|source| stage(*source).map(Box::new))
                .transpose()?;
            if let Some(source) = &mut source {
                // It is drawn alone, with nothing below it to blend with.
                source.mode.blend = BlendMode::Normal;
                source.transition.backdrop = None;
            }
            staged.matte = Some(DecodedMatte {
                track: matte.track,
                channel: matte.channel,
                invert: matte.invert,
                source,
            });
            return Ok(staged);
        }
        let mut stage_shot = |size, picture: Vec<TimelineVisualLayer>| {
            let raster = shot_raster(size, authored, resolution);
            let mut layers = Vec::with_capacity(picture.len());
            for inner in picture {
                layers.push(self.stage_one_layer(
                    document,
                    inner,
                    (size, raster),
                    scale,
                    video,
                    slots,
                    active_streams,
                    reports.as_deref_mut(),
                )?);
            }
            Ok::<_, MediaError>(DecodedShot {
                resolution: raster,
                layers,
            })
        };
        if let TimelineVisualLayer::Composite(layer) = layer {
            return Ok(DecodedLayer {
                identity: None,
                clip: layer.clip,
                frame: PLACEHOLDER_FRAME.clone(),
                effects: layer.effects,
                transition: layer.transition,
                mode: pixels(layer.blend_mode),
                recycle_on_drop: false,
                shot: Some(stage_shot(layer.resolution, layer.layers)?),
                matte: None,
                drawing: None,
            });
        }
        // The decoder plan walks a screen before consuming its model slot.
        let mut layer = layer;
        let screen = match &mut layer {
            TimelineVisualLayer::Model(model) => model
                .screen
                .take()
                .map(|screen| {
                    let part = screen.part;
                    stage_shot(screen.resolution, screen.layers).map(|shot| Box::new((part, shot)))
                })
                .transpose()?,
            _ => None,
        };
        let slot = slots.next().unwrap_or(0);
        match layer {
            TimelineVisualLayer::Video(layer) => {
                let asset = document.asset(layer.source.asset).ok_or_else(|| {
                    MediaError::Backend(format!(
                        "timeline asset {} disappeared",
                        layer.source.asset
                    ))
                })?;
                let key = source_key(
                    &document.color_context.management,
                    asset,
                    scale,
                    self.inputs.as_deref(),
                    self.legacy_media.as_ref(),
                );
                let input = resolve_input(&document.color_context.management, asset)?;
                let next = (layer.source.next > 0)
                    .then(|| TimeCode(layer.source.source_at.0.saturating_add(1)));
                if let Video::Decode(DecodeStrategy::Sequential) = video {
                    self.follow(&key, slot, layer.source.source_at, next.is_some());
                }
                // Backwards, the later of two frames comes off the run first.
                let read_first = next.filter(|_| self.goes_back(&key, slot));
                let mut frame_at = |at: TimeCode| match video {
                    Video::Decode(strategy) => self.decode_video_frame(
                        asset.id,
                        &asset.path,
                        asset.fps,
                        asset.resolution,
                        at,
                        layer.source.source_end,
                        scale,
                        strategy,
                        &key,
                        &input,
                        slot,
                        active_streams,
                        reports.as_deref_mut(),
                    ),
                    Video::Supplied(frames) => (frames.get(&(key.clone(), at.0)))
                        .cloned()
                        .unwrap_or_else(|| Err(no_frame(asset.id, at))),
                };
                let mut after = read_first.map(&mut frame_at).transpose()?;
                let mut frame = frame_at(layer.source.source_at)?;
                let mut identity = Some((
                    ResidentContent::Video(Arc::new(key.clone())),
                    layer.source.source_at,
                ));
                if let Some(next) = next {
                    let after = match after.take() {
                        Some(after) => after,
                        None => frame_at(next)?,
                    };
                    frame = frame.mixed(&after, layer.source.next)?;
                    // No one source frame has these pixels.
                    identity = None;
                }
                Ok(DecodedLayer {
                    identity,
                    clip: layer.source.clip,
                    frame,
                    effects: layer.effects,
                    transition: layer.transition,
                    mode: pixels(layer.blend_mode),
                    recycle_on_drop: matches!(video, Video::Decode(_)),
                    shot: None,
                    matte: None,
                    drawing: None,
                })
            }
            TimelineVisualLayer::Title(layer) => {
                let content = Generated::Title(layer.title.settled(resolution));
                let key = generated_key(document, layer.clip, resolution, content);
                Ok(DecodedLayer {
                    identity: Some((ResidentContent::Generated(key.clone()), TimeCode::ZERO)),
                    clip: layer.clip,
                    frame: self.generated_frame(key)?,
                    effects: layer.effects,
                    transition: layer.transition,
                    mode: pixels(layer.blend_mode),
                    recycle_on_drop: false,
                    shot: None,
                    matte: None,
                    drawing: None,
                })
            }
            TimelineVisualLayer::Solid(layer) => {
                let content = Generated::Solid([layer.color.r, layer.color.g, layer.color.b]);
                let key = generated_key(document, layer.clip, resolution, content);
                Ok(DecodedLayer {
                    identity: Some((ResidentContent::Generated(key.clone()), TimeCode::ZERO)),
                    clip: layer.clip,
                    frame: self.generated_frame(key)?,
                    effects: layer.effects,
                    transition: layer.transition,
                    mode: pixels(layer.blend_mode),
                    recycle_on_drop: false,
                    shot: None,
                    matte: None,
                    drawing: None,
                })
            }
            // MO2 R18: the compositor ignores an adjustment's frame and
            // samples the composite below it instead.
            TimelineVisualLayer::Adjustment(layer) => Ok(DecodedLayer {
                identity: None,
                clip: layer.clip,
                frame: PLACEHOLDER_FRAME.clone(),
                effects: layer.effects,
                transition: layer.transition,
                mode: LayerMode {
                    blend: layer.blend_mode,
                    role: LayerRole::Adjustment,
                },
                recycle_on_drop: false,
                shot: None,
                matte: None,
                drawing: None,
            }),
            TimelineVisualLayer::Shape(layer) => Ok(DecodedLayer {
                identity: None,
                clip: layer.clip,
                frame: PLACEHOLDER_FRAME.clone(),
                effects: layer.effects,
                transition: layer.transition,
                mode: pixels(layer.blend_mode),
                recycle_on_drop: false,
                shot: None,
                matte: None,
                drawing: Some(Drawing::Shape(layer.kind)),
            }),
            TimelineVisualLayer::Model(layer) => {
                let frame = self.model_frame(document, &layer)?;
                Ok(DecodedLayer {
                    identity: None,
                    clip: layer.clip,
                    frame: PLACEHOLDER_FRAME.clone(),
                    effects: layer.effects,
                    transition: layer.transition,
                    mode: pixels(layer.blend_mode),
                    recycle_on_drop: false,
                    shot: None,
                    matte: None,
                    drawing: Some(Drawing::Model {
                        frame: Box::new(frame),
                        resolution,
                        screen,
                    }),
                })
            }
            TimelineVisualLayer::Particles(layer) => Ok(DecodedLayer {
                identity: None,
                clip: layer.clip,
                frame: PLACEHOLDER_FRAME.clone(),
                effects: layer.effects,
                transition: layer.transition,
                mode: pixels(layer.blend_mode),
                recycle_on_drop: false,
                shot: None,
                matte: None,
                drawing: Some(Drawing::Particles {
                    preset: layer.preset,
                    at: layer.at,
                    fps: layer.fps,
                    resolution,
                }),
            }),
            TimelineVisualLayer::Composite(_) | TimelineVisualLayer::Matted(_) => {
                unreachable!("staged above")
            }
        }
    }

    fn model_frame(
        &mut self,
        document: &Document,
        layer: &crate::TimelineModelLayer,
    ) -> Result<crate::ModelFrame, MediaError> {
        let grant = self
            .legacy_media
            .as_ref()
            .ok_or(MediaError::MediaAdmissionRequired)?;
        let asset = document.model_asset(layer.model_asset).ok_or_else(|| {
            MediaError::Backend(format!("Unknown 3D model {}.", layer.model_asset))
        })?;
        self.models.frame(
            &self.lut_library.models,
            grant,
            asset,
            layer,
            self.export_stop.as_deref(),
        )
    }

    #[cfg(feature = "blood-smear")]
    pub(crate) fn prepare_title(&mut self, key: &TitleCacheKey) -> bool {
        if let Some(frame) = self.title_cache.get(key) {
            return self.compositor.prefetch_title(key, frame);
        }
        if self
            .total_cache_bytes()
            .saturating_add(working_bytes(key.1))
            > self.cache_budget
        {
            return false;
        }
        self.generated_frame(key.clone()).is_ok()
    }

    /// A title raster or (MO2 R3) an opaque solid fill, converted to working
    /// space by the shared generated-content path and cached.
    fn generated_frame(&mut self, key: TitleCacheKey) -> Result<WorkingFrame, MediaError> {
        let resolution = key.1;
        if let Some(used) = &mut self.used_titles {
            used.insert(key.clone());
        }
        if let Some(frame) = self.title_cache.get(&key).cloned() {
            self.touch_title(key);
            return Ok(frame);
        }
        let display_frame = match &key.2 {
            Generated::Title(title) => self.title_rasterizer.rasterize(title, resolution)?,
            Generated::Solid([r, g, b]) => FrameTexture {
                width: resolution.0,
                height: resolution.1,
                rgba: Arc::new([*r, *g, *b, u8::MAX].repeat(rgba_bytes(resolution) / 4)),
            },
        };
        let frame = WorkingFrame::from_display_with_reference(&display_frame, key.3)?;
        #[cfg(test)]
        {
            self.rasterized += 1;
        }
        self.cache_title_frame(key, frame.clone());
        Ok(frame)
    }

    /// Release every optional extra sequential-export decoder slot (`slot > 0`)
    /// so its certified cursor/decoder reservation returns to the shared budget.
    fn release_optional_slots(&mut self) -> bool {
        let optional: Vec<DecoderSlotKey> = self
            .video_sources
            .keys()
            .filter(|key| key.slot > 0)
            .cloned()
            .collect();
        if optional.is_empty() {
            return false;
        }
        for key in optional {
            self.video_sources.remove(&key);
            self.source_order.retain(|existing| existing != &key);
            self.single_slot_sources.insert(key.source);
        }
        true
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "One source key covers opening, decoding and caching"
    )]
    fn decode_video_frame(
        &mut self,
        asset: AssetId,
        path: &Path,
        fps: Rational,
        source_resolution: Option<(u32, u32)>,
        source_at: TimeCode,
        source_end: TimeCode,
        scale: RenderScale,
        strategy: DecodeStrategy,
        key: &VideoSourceKey,
        input: &ResolvedInput,
        slot: u32,
        active_streams: usize,
        reports: Option<&mut InputReports>,
    ) -> Result<WorkingFrame, MediaError> {
        #[cfg(test)]
        {
            self.video_requests += 1;
        }
        let _access = if self.inputs.is_none() {
            Some(crate::locator::LocatorAccess::enter(
                self.legacy_media
                    .as_ref()
                    .ok_or(MediaError::MediaAdmissionRequired)?,
            )?)
        } else {
            None
        };
        let effective_slot = if self.single_slot_sources.contains(key) {
            0
        } else {
            slot
        };
        let mut slot_key = DecoderSlotKey {
            source: key.clone(),
            slot: effective_slot,
        };
        // Delivery walks the timeline once. Bound its decoded-frame residency
        // while keeping a short forward window for the shared sequential decoder.
        let capacity = if self.inputs.is_some() && self.export_stop.is_some() {
            OWNED_EXPORT_CACHE_FRAMES
        } else {
            FRAME_CACHE_CAPACITY
        };
        if !self.video_sources.contains_key(&slot_key) {
            let threads = crate::decode::default_threads();
            let opened = if let Some(inputs) = &self.inputs {
                let certified = inputs.source(asset)?;
                let is_export = self.export_stop.is_some();
                let wrap_refusal = |error| {
                    if is_export {
                        crate::export::name_owned_refusal(error, asset)
                    } else {
                        error
                    }
                };
                match VideoDecoder::open_resolved_certified(
                    path,
                    fps,
                    scale.max_width(),
                    input,
                    &certified,
                    self.export_stop.as_ref(),
                ) {
                    Ok(decoder) => Some(decoder),
                    Err(error)
                        if slot_key.slot > 0
                            && crate::owned_io::is_capacity_error(&error)
                            && self.video_sources.contains_key(&DecoderSlotKey {
                                source: key.clone(),
                                slot: 0,
                            }) =>
                    {
                        self.single_slot_sources.insert(key.clone());
                        slot_key.slot = 0;
                        None
                    }
                    Err(error)
                        if slot_key.slot == 0
                            && crate::owned_io::is_capacity_error(&error)
                            && self.release_optional_slots() =>
                    {
                        Some(
                            VideoDecoder::open_resolved_certified(
                                path,
                                fps,
                                scale.max_width(),
                                input,
                                &certified,
                                self.export_stop.as_ref(),
                            )
                            .map_err(wrap_refusal)?,
                        )
                    }
                    Err(error) => return Err(wrap_refusal(error)),
                }
            } else {
                self.legacy_media
                    .as_ref()
                    .ok_or(MediaError::MediaAdmissionRequired)?
                    .check()?;
                Some(open_managed(
                    asset,
                    path,
                    fps,
                    key.max_width,
                    input,
                    (threads, None),
                )?)
            };
            if let Some(decoder) = opened {
                let mut cache = FrameCache::new(capacity);
                let demand = self
                    .preview
                    .as_ref()
                    .and_then(|demand| demand.sources.get(key));
                if let Some(points) = demand {
                    cache.set_demand(points);
                }
                self.video_sources.insert(
                    slot_key.clone(),
                    VideoSource {
                        decoder,
                        cache,
                        travel: backwards::Travel::new(source_at, self.frame_count),
                        _counted: self.decoders.as_ref().map(DecoderGauge::hold),
                    },
                );
            }
        }

        self.video_sources
            .get_mut(&slot_key)
            .expect("opened source")
            .decoder
            .check_certified()?;
        let cache_miss = !self
            .video_sources
            .get(&slot_key)
            .is_some_and(|source| source.cache.contains(source_at));
        let sequential = matches!(strategy, DecodeStrategy::Sequential) && self.preview.is_none();
        let served = cache_miss
            && sequential
            && self.decode_backward_frame(&slot_key, source_at, active_streams)?;
        if cache_miss && !served {
            let frame_bytes = source_resolution
                .map(|resolution| bounded_resolution(resolution, key.max_width))
                .map_or(0, working_bytes);
            let prefetch = match strategy {
                DecodeStrategy::Seek => 0,
                DecodeStrategy::Sequential => match &self.preview {
                    Some(demand) => demand.prefetch(self.cache_budget, frame_bytes),
                    None if self.sequential_export => {
                        prefetch_frames_for_streams(self.cache_budget, frame_bytes, active_streams)
                    }
                    None => prefetch_frames(frame_bytes),
                },
            };
            let prefetch = prefetch.min(i64::try_from(capacity - 1).unwrap_or(i64::MAX));
            let end = TimeCode(
                source_at
                    .0
                    .saturating_add(prefetch)
                    .min(source_end.0.saturating_sub(1)),
            );
            let window_frames =
                usize::try_from(end.0.saturating_sub(source_at.0).saturating_add(1))
                    .unwrap_or(usize::MAX);
            self.reserve_for(frame_bytes.saturating_mul(window_frames), Some(&slot_key));
            let source = self
                .video_sources
                .get_mut(&slot_key)
                .ok_or_else(|| MediaError::Backend("video decoder cache disappeared".to_owned()))?;
            match strategy {
                DecodeStrategy::Seek => {
                    source
                        .decoder
                        .decode_window(source_at, end, &mut source.cache)?;
                }
                DecodeStrategy::Sequential => {
                    source
                        .decoder
                        .decode_window_sequential(source_at, end, &mut source.cache)?;
                }
            }
        }

        let SourceFrame { frame, counts } = self
            .video_sources
            .get_mut(&slot_key)
            .and_then(|source| {
                source
                    .cache
                    .frame_at_or_before_bounded(source_at, self.cache_budget)
            })
            .ok_or_else(|| no_frame(asset, source_at))?;
        if let Some(reports) = reports
            && input.converts_hdr_to_sdr()
        {
            reports.record(InputTransformReport {
                asset,
                source_frame: source_at,
                decoded_pixels: u64::from(frame.width) * u64::from(frame.height),
                below_black_channels: counts.below_black_channels,
                clipped_channels: counts.clipped_channels,
                compressed_pixels: counts.compressed_pixels,
                clamped_luma_pixels: counts.clamped_luma_pixels,
            });
        }
        self.touch_source(slot_key);
        self.reserve_for(0, None);
        Ok(frame)
    }

    /// PF1 K-6: the preview's demand for this frame (its active sources with
    /// their demand points, and its generated raster bytes), handed to the
    /// source caches as pins; outside the preview every cache pins nothing.
    fn set_demand(
        &mut self,
        document: &Document,
        layer_specs: &[TimelineVisualLayer],
        resolution: (u32, u32),
        scale: RenderScale,
    ) {
        if let Some(demand) = &mut self.preview {
            *demand = PreviewDemand::default();
            for (layer, resolution) in content_rasters(layer_specs, document.resolution, resolution)
            {
                match layer {
                    TimelineVisualLayer::Video(layer) => {
                        let Some(asset) = document.asset(layer.source.asset) else {
                            continue;
                        };
                        let key = source_key(
                            &document.color_context.management,
                            asset,
                            scale,
                            self.inputs.as_deref(),
                            self.legacy_media.as_ref(),
                        );
                        let points = demand.sources.entry(key).or_default();
                        points.extend(source_times(&layer.source).map(TimeCode));
                    }
                    TimelineVisualLayer::Title(_) | TimelineVisualLayer::Solid(_) => {
                        demand.generated += working_bytes(resolution);
                    }
                    TimelineVisualLayer::Adjustment(_)
                    | TimelineVisualLayer::Composite(_)
                    | TimelineVisualLayer::Matted(_)
                    | TimelineVisualLayer::Shape(_)
                    | TimelineVisualLayer::Model(_)
                    | TimelineVisualLayer::Particles(_) => {}
                }
            }
        }
        self.pin_demand();
    }

    /// PF1 K-5/K-6: hand each source cache this render's demand points, so
    /// the frames they show are pinned and eviction knows the travel; a
    /// source with no demand, and every source outside the preview, pins
    /// nothing.
    fn pin_demand(&mut self) {
        let demand = self.preview.as_ref().map(|demand| &demand.sources);
        for (key, source) in &mut self.video_sources {
            match demand.and_then(|sources| sources.get(&key.source)) {
                Some(points) => source.cache.set_demand(points),
                None => source.cache.clear_demand(),
            }
        }
    }

    fn touch_source(&mut self, key: DecoderSlotKey) {
        self.source_order.retain(|entry| entry != &key);
        self.source_order.push_back(key);
    }

    fn touch_title(&mut self, key: TitleCacheKey) {
        self.title_order.retain(|entry| *entry != key);
        self.title_order.push_back(key);
    }

    fn cache_bytes(&self) -> usize {
        self.video_sources
            .values()
            .map(|source| (source.cache.byte_len()).saturating_add(source.decoder.kept_bytes()))
            .fold(0, usize::saturating_add)
    }

    fn title_cache_bytes(&self) -> usize {
        self.title_cache
            .values()
            .map(WorkingFrame::byte_len)
            .fold(0, usize::saturating_add)
    }

    fn total_cache_bytes(&self) -> usize {
        self.cache_bytes().saturating_add(self.title_cache_bytes())
    }

    fn cache_title_frame(&mut self, key: TitleCacheKey, frame: WorkingFrame) -> bool {
        let incoming = frame.byte_len();
        if incoming > self.cache_budget {
            return false;
        }
        if self.title_cache.remove(&key).is_some() {
            self.title_order.retain(|entry| *entry != key);
        }
        // An animated title has a raster for each frame. Keep the latest one,
        // so that they never push decoded footage out.
        let animated = |generated: &Generated| match generated {
            Generated::Title(title) => title.lettering.is_some(),
            Generated::Solid(_) => false,
        };
        if self.used_titles.is_none() && animated(&key.2) {
            let replaced =
                |entry: &TitleCacheKey| (entry.0, entry.1) == (key.0, key.1) && animated(&entry.2);
            self.title_cache.retain(|entry, _| !replaced(entry));
            self.title_order.retain(|entry| !replaced(entry));
        }
        self.reserve_cache_bytes(incoming);
        if self.total_cache_bytes().saturating_add(incoming) > self.cache_budget {
            return false;
        }
        self.title_cache.insert(key.clone(), frame);
        self.touch_title(key);
        true
    }

    fn reserve_cache_bytes(&mut self, incoming: usize) {
        self.reserve_for(incoming, None);
    }

    /// Make room for `incoming` bytes that `requesting` is about to decode.
    /// Return how much fits while other layers still hold frames.
    fn reserve_for(&mut self, incoming: usize, requesting: Option<&DecoderSlotKey>) -> usize {
        while self.total_cache_bytes().saturating_add(incoming) > self.cache_budget {
            if self.drop_idle_runs()
                || self.evict_video_frame(incoming, requesting)
                || self.evict_oldest_title_frame()
            {
                continue;
            }
            return self.cache_budget.saturating_sub(self.total_cache_bytes());
        }
        incoming
    }

    /// Today's round-robin eviction, or (K-6, preview) inactive sources
    /// first, then the sources over their share, farthest frame first.
    fn evict_video_frame(&mut self, incoming: usize, requesting: Option<&DecoderSlotKey>) -> bool {
        let Some(demand) = &self.preview else {
            return self.evict_oldest_video_frame();
        };
        let inactive = self.video_sources.iter_mut().find(|(key, source)| {
            !demand.sources.contains_key(&key.source) && source.cache.len() > 0
        });
        if let Some((_, source)) = inactive {
            return source.cache.evict_oldest();
        }
        let share =
            self.cache_budget.saturating_sub(demand.generated) / demand.sources.len().max(1);
        let mut over = demand
            .sources
            .keys()
            .filter_map(|key| {
                let slot_key = DecoderSlotKey::primary(key.clone());
                let held = self.video_sources.get(&slot_key)?.cache.byte_len();
                let bytes = held.saturating_add(if requesting == Some(&slot_key) {
                    incoming
                } else {
                    0
                });
                (bytes > share).then_some((bytes, slot_key))
            })
            .collect::<Vec<_>>();
        over.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
        over.into_iter().any(|(_, key)| {
            self.video_sources
                .get_mut(&key)
                .is_some_and(|source| source.cache.evict_farthest())
        })
    }

    fn evict_oldest_video_frame(&mut self) -> bool {
        let Some(key) = self.source_order.pop_front() else {
            return false;
        };
        let Some(source) = self.video_sources.get_mut(&key) else {
            return true;
        };
        let _ = source.cache.evict_oldest();
        if source.cache.byte_len() > 0 {
            self.source_order.push_back(key);
        }
        true
    }

    fn evict_oldest_title_frame(&mut self) -> bool {
        let Some(key) = self.title_order.pop_front() else {
            return false;
        };
        self.title_cache.remove(&key);
        true
    }
}

/// Render the CC1 2.1 structured source-colour status for one asset.
///
/// The spec requires the asset, the unsupported field, the observed value,
/// the allowed values, and a recovery action. Core owns the classifier and
/// the allowed-value policy, so this only formats its structured accessors;
/// a supported description still reports so, because the wrapped failure may
/// be a decoder-format problem rather than a metadata problem.
fn managed_source_color_status(
    description: &ColorDescription,
    assumption: Option<ColorSourceProfileAssumption>,
) -> String {
    match classify_source_with_assumption(description, assumption) {
        Ok(profile) => format!("source_profile={profile:?}, source_color=supported"),
        Err(error) => format!(
            "source_color={}, field={}, observed={}, allowed={}, recovery={}",
            error.code(),
            error.field(),
            error.observed(),
            error.allowed_values(),
            error.recovery_action(),
        ),
    }
}

pub(crate) fn contextual_managed_decode_error(
    asset: AssetId,
    path: &Path,
    description: &ColorDescription,
    assumption: Option<ColorSourceProfileAssumption>,
    error: MediaError,
) -> MediaError {
    match error {
        MediaError::UnsupportedDecoderFormat {
            path: error_path,
            format,
            declared_bit_depth,
            decoder_bit_depth,
            reason,
        } => MediaError::UnsupportedDecoderFormat {
            path: error_path,
            format,
            declared_bit_depth,
            decoder_bit_depth,
            reason: format!(
                "managed decode for asset {asset} ({}) failed: {reason} [{}, assumption={assumption:?}, description={description:?}]. Recovery: apply an explicit supported source-colour override, transcode to a supported integer format, or relink to compatible media.",
                path.display(),
                managed_source_color_status(description, assumption)
            ),
        },
        // IN1 §4.2 rule 9. Placed before the catch-all so the typed refusal
        // keeps its type: carrying `description` and `assumption` on the
        // variant is what lets the app build the incident without re-probing
        // and without parsing (§5.2 rule 5), and what lets
        // `SourceColorRefusal`'s template render the same `[source_color=…]`
        // tail from the variant alone rather than by re-running the classifier
        // — which is why `managed_source_color_status` is now called inside the
        // two arms that need it rather than once above the `match`.
        MediaError::SourceColor(error) => {
            MediaError::SourceColorForAsset(Box::new(SourceColorRefusal {
                asset,
                path: path.to_path_buf(),
                error,
                description: description.clone(),
                assumption,
            }))
        }
        error @ MediaError::ColorContextInvalid { .. } => error,
        error => MediaError::Backend(format!(
            "managed decode for asset {asset} ({}) failed: {error} [{}, assumption={assumption:?}, description={description:?}]. Recovery: apply an explicit supported source-colour override, transcode to a supported integer format, or relink to compatible media.",
            path.display(),
            managed_source_color_status(description, assumption)
        )),
    }
}

/// Check whether the renderer can use this project's working and output settings.
///
/// # Errors
/// Returns the same colour refusal as a frame render for unsupported settings.
pub fn validate_managed_context(document: &Document) -> Result<(), MediaError> {
    let context = &document.color_context;
    if context.is_managed_sdr_compatible() {
        return Ok(());
    }
    let problem = |field, observed, allowed| MediaError::ColorContextInvalid {
        field,
        observed,
        allowed,
        location: None,
        reason: kinewright_core::ColorFailureKind::Settings,
    };
    context.validate_management().map_err(|error| match error {
        kinewright_core::OpError::InvalidColorManagement {
            field,
            observed,
            allowed,
            ..
        } => problem(field, observed, allowed),
        other => MediaError::Backend(other.to_string()),
    })?;
    if !context.monitoring_matches_managed_sdr() {
        return Err(problem(
            "monitoring",
            format!("{:?}", context.monitoring),
            "the Rec.709 monitor target",
        ));
    }
    if !context.delivery_matches_managed_sdr() {
        return Err(problem(
            "delivery",
            format!("{:?}", context.delivery),
            "the Rec.709 delivery descriptor",
        ));
    }
    Ok(())
}

/// Staged visual layers for a single frame, tagged with document track order for L14
/// with/without-overlay delivery renders.
pub(crate) struct StagedDeliveryLayers {
    layers: Vec<(usize, DecodedLayer)>,
}

mod backwards;
mod isolated;
mod model_pick;
mod staged_shots;
#[cfg(test)]
mod still_titles;
pub(crate) use staged_shots::{FrameTarget, boundary_layer};

/// One staged overlay clip layer with its document track order for outside-cue timing probes.
pub(crate) struct StagedClipLayer {
    track_order: usize,
    layer: DecodedLayer,
}

fn clip_track_order(document: &Document, clip_id: ClipId) -> usize {
    document
        .tracks
        .iter()
        .enumerate()
        .find_map(|(track_index, track)| {
            track
                .clips
                .iter()
                .any(|clip| clip.id == clip_id)
                .then_some(track_index)
        })
        .unwrap_or(usize::MAX)
}

/// Whether a uniform says where a layer is, or which part of it is there.
const fn is_spatial_uniform(uniform: EffectUniform) -> bool {
    matches!(
        uniform,
        EffectUniform::CornerPin
            | EffectUniform::Scale
            | EffectUniform::ScaleX
            | EffectUniform::ScaleY
            | EffectUniform::ScaleFine
            | EffectUniform::OffsetX
            | EffectUniform::OffsetY
            | EffectUniform::OffsetXBasisPoints
            | EffectUniform::OffsetYBasisPoints
            | EffectUniform::Rotation
            | EffectUniform::AnchorX
            | EffectUniform::AnchorY
            | EffectUniform::CropLeft
            | EffectUniform::CropRight
            | EffectUniform::CropTop
            | EffectUniform::CropBottom
    )
}

fn effect_is_spatial_only(effect: &Effect) -> bool {
    effect_descriptor(&effect.name).is_some_and(|desc| {
        !desc.parameters.is_empty()
            && desc
                .parameters
                .iter()
                .all(|param| is_spatial_uniform(param.uniform))
    })
}

fn effect_has_spatial_param(effect: &Effect) -> bool {
    effect_descriptor(&effect.name).is_some_and(|desc| {
        desc.parameters
            .iter()
            .any(|param| is_spatial_uniform(param.uniform))
    })
}

fn layer_effects_and_transition_mut(
    layer: &mut TimelineVisualLayer,
) -> (&mut Vec<Effect>, &mut TransitionRenderParams) {
    match layer {
        TimelineVisualLayer::Video(v) => (&mut v.effects, &mut v.transition),
        TimelineVisualLayer::Title(t) => (&mut t.effects, &mut t.transition),
        TimelineVisualLayer::Solid(s) => (&mut s.effects, &mut s.transition),
        TimelineVisualLayer::Adjustment(a) => (&mut a.effects, &mut a.transition),
        TimelineVisualLayer::Composite(c) => (&mut c.effects, &mut c.transition),
        TimelineVisualLayer::Matted(m) => layer_effects_and_transition_mut(&mut m.layer),
        TimelineVisualLayer::Shape(s) => (&mut s.effects, &mut s.transition),
        TimelineVisualLayer::Model(m) => (&mut m.effects, &mut m.transition),
        TimelineVisualLayer::Particles(p) => (&mut p.effects, &mut p.transition),
    }
}

fn layer_effects_and_transition(
    layer: &TimelineVisualLayer,
) -> (&[Effect], &TransitionRenderParams) {
    match layer {
        TimelineVisualLayer::Video(v) => (&v.effects, &v.transition),
        TimelineVisualLayer::Title(t) => (&t.effects, &t.transition),
        TimelineVisualLayer::Solid(s) => (&s.effects, &s.transition),
        TimelineVisualLayer::Adjustment(a) => (&a.effects, &a.transition),
        TimelineVisualLayer::Composite(c) => (&c.effects, &c.transition),
        TimelineVisualLayer::Matted(m) => layer_effects_and_transition(&m.layer),
        TimelineVisualLayer::Shape(s) => (&s.effects, &s.transition),
        TimelineVisualLayer::Model(m) => (&m.effects, &m.transition),
        TimelineVisualLayer::Particles(p) => (&p.effects, &p.transition),
    }
}

/// Apply spatial placement (transform and crop effects and transition slide offset) from `placement`
/// onto `visibility`, preserving the maximally visible opacity, coverage, and colour state.
fn merge_boundary_placement(visibility: &mut TimelineVisualLayer, placement: &TimelineVisualLayer) {
    let (vis_effects, vis_transition) = layer_effects_and_transition_mut(visibility);
    let (place_effects, place_transition) = layer_effects_and_transition(placement);
    vis_transition.offset = place_transition.offset;
    vis_transition.carrier = place_transition.carrier;

    // Remove spatial-only effects from the visibility frame; they will be replaced by the
    // placement frame's evaluated spatial transforms.
    vis_effects.retain(|effect| !effect_is_spatial_only(effect));

    for place_effect in place_effects {
        if !effect_has_spatial_param(place_effect) {
            continue;
        }
        if effect_is_spatial_only(place_effect) {
            vis_effects.push(place_effect.clone());
            continue;
        }
        if let Some(desc) = effect_descriptor(&place_effect.name) {
            if let Some(existing) = vis_effects.iter_mut().find(|e| e.id == place_effect.id) {
                for param in desc
                    .parameters
                    .iter()
                    .filter(|p| is_spatial_uniform(p.uniform))
                {
                    if let Some(val) = place_effect.parameters.get(param.name) {
                        existing
                            .parameters
                            .insert(param.name.to_owned(), val.clone());
                    } else {
                        existing.parameters.remove(param.name);
                    }
                    if let Some(curve) = place_effect.keyframes.get(param.name) {
                        existing
                            .keyframes
                            .insert(param.name.to_owned(), curve.clone());
                    } else {
                        existing.keyframes.remove(param.name);
                    }
                }
            } else {
                vis_effects.push(place_effect.clone());
            }
        }
    }
}

/// MO3: the raster a composite shot is drawn at inside a timeline authored at
/// `authored` and drawn at `drawn`. A shot of the timeline's own size takes
/// exactly the timeline's raster, so its layers land on the same pixels they
/// would without the shot.
pub(crate) fn shot_raster(shot: (u32, u32), authored: (u32, u32), drawn: (u32, u32)) -> (u32, u32) {
    let scale = |shot: u32, authored: u32, drawn: u32| {
        let authored = u64::from(authored.max(1));
        let scaled = (u64::from(shot) * u64::from(drawn) + authored / 2) / authored;
        u32::try_from(scaled).unwrap_or(u32::MAX).max(1)
    };
    (
        scale(shot.0, authored.0, drawn.0),
        scale(shot.1, authored.1, drawn.1),
    )
}

/// Every layer with content of its own and the raster it is drawn at, reaching
/// into composite shots, in drawing order: a shot's layers stand where the
/// shot does, and what shapes a layer comes right after it.
fn content_rasters(
    layers: &[TimelineVisualLayer],
    authored: (u32, u32),
    drawn: (u32, u32),
) -> Vec<(&TimelineVisualLayer, (u32, u32))> {
    fn add<'a>(
        layers: &'a [TimelineVisualLayer],
        authored: (u32, u32),
        drawn: (u32, u32),
        found: &mut Vec<(&'a TimelineVisualLayer, (u32, u32))>,
    ) {
        for layer in layers {
            match layer {
                TimelineVisualLayer::Composite(shot) => {
                    let raster = shot_raster(shot.resolution, authored, drawn);
                    add(&shot.layers, shot.resolution, raster, found);
                }
                TimelineVisualLayer::Matted(matted) => {
                    add(slice::from_ref(&matted.layer), authored, drawn, found);
                    if let Some(source) = &matted.matte.source {
                        add(slice::from_ref(source), authored, drawn, found);
                    }
                }
                TimelineVisualLayer::Model(model) => {
                    if let Some(screen) = &model.screen {
                        let raster = shot_raster(screen.resolution, authored, drawn);
                        add(&screen.layers, screen.resolution, raster, found);
                    }
                    found.push((layer, drawn));
                }
                _ => found.push((layer, drawn)),
            }
        }
    }
    let mut found = Vec::with_capacity(layers.len());
    add(layers, authored, drawn, &mut found);
    found
}

fn compositor_layer(layer: &DecodedLayer) -> CompositorLayer<'_, DecodedLayer> {
    CompositorLayer {
        frame: layer,
        effects: &layer.effects,
        transition: layer.transition,
        mode: layer.mode,
    }
}

/// Borrow the staged layers as compositor layers, preserving z-order.
fn compositor_layers(layers: &[DecodedLayer]) -> Vec<CompositorLayer<'_, DecodedLayer>> {
    layers.iter().map(compositor_layer).collect()
}

fn compositor_layers_from_refs<'a>(
    layers: &[&'a DecodedLayer],
) -> Vec<CompositorLayer<'a, DecodedLayer>> {
    layers.iter().map(|layer| compositor_layer(layer)).collect()
}

fn attribute_layer_refs(layers: &[&DecodedLayer], at: TimeCode, error: MediaError) -> MediaError {
    match error {
        MediaError::NonFiniteRender { layer, .. } => MediaError::NonFiniteRender {
            layer,
            clip: layers.get(layer).map(|decoded| decoded.clip),
            at: Some(at),
        },
        other => other,
    }
}

const fn pixels(blend: kinewright_core::BlendMode) -> LayerMode {
    LayerMode {
        blend,
        role: LayerRole::Pixels,
    }
}

fn bounded_resolution(source: (u32, u32), max_width: Option<u32>) -> (u32, u32) {
    let source_width = source.0.max(1);
    let source_height = source.1.max(1);
    let width = max_width.unwrap_or(source_width).min(source_width).max(1);
    let height = u32::try_from(
        u64::from(source_height).saturating_mul(u64::from(width)) / u64::from(source_width),
    )
    .unwrap_or(source_height)
    .max(1);
    (width, height)
}

fn rgba_bytes(resolution: (u32, u32)) -> usize {
    usize::try_from(resolution.0)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::try_from(resolution.1).unwrap_or(usize::MAX))
        .saturating_mul(4)
}

pub(crate) fn working_bytes(resolution: (u32, u32)) -> usize {
    rgba_bytes(resolution).saturating_mul(2)
}

pub(crate) fn d65_assumption(
    description: &ColorDescription,
) -> Option<ColorSourceProfileAssumption> {
    kinewright_core::normative_d65_assumption(description)
}

fn prefetch_frames(frame_bytes: usize) -> i64 {
    prefetch_frames_for_streams(FRAME_CACHE_BYTE_BUDGET, frame_bytes, 1)
}

fn prefetch_frames_for_streams(budget: usize, frame_bytes: usize, streams: usize) -> i64 {
    if frame_bytes == 0 {
        return 0;
    }
    let per_stream = frame_bytes.saturating_mul(streams.max(1));
    let budget_frames = (budget / per_stream).clamp(1, FRAME_CACHE_CAPACITY);
    i64::try_from(budget_frames.saturating_sub(1))
        .unwrap_or(i64::MAX)
        .min(PREFETCH_FRAMES)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::collections::BTreeMap;

    use half::f16;
    use kinewright_core::{
        Analysis, AssetId, Clip, ClipContent, ColorTransfer, EffectId, LutAssetId, MediaAsset,
        ParamValue, Track, TrackId, TrackKind,
    };

    use super::*;
    use crate::{
        decode::probe_path,
        gpu_test_support::fixture_gpu_or_skip,
        initialize_ffmpeg,
        lut_store::LutStore,
        test_support::{GeneratedMedia, TempDirectory, single_clip_document},
    };

    mod cc8_integration;

    #[test]
    fn cc8_video_cache_includes_each_interpretation_input() {
        use kinewright_core::{
            ColorContext, Insertion, IntentId, SourceInterpretation, VersionedIntent,
        };

        let asset = MediaAsset {
            id: AssetId(1),
            path: "colour.mov".into(),
            name: "colour".into(),
            kind: kinewright_core::MediaKind::Video,
            fps: Rational::new(30, 1).unwrap(),
            duration: TimeCode(10),
            color_description: pq_source(),
            resolution: Some((320, 180)),
            remote_locator: None,
            source_fingerprint: MediaSourceFingerprint::unknown(),
            assumed_from: None,
            hdr_source_metadata: Vec::new(),
        };
        let mut doc = single_clip_document(asset);
        let key = |doc: &Document| {
            doc.validate().unwrap();
            let mut keys = document_source_keys(doc, RenderScale::FullResolution, None, None);
            assert_eq!(keys.len(), 1);
            keys.drain().next().unwrap()
        };
        let sdr = key(&doc);
        doc.color_context = ColorContext::hdr_rec2020();
        let hdr = key(&doc);
        assert_ne!(sdr, hdr, "project space");
        doc.color_context
            .management
            .working_reference
            .reference_white_nits = 160;
        let white = key(&doc);
        assert_ne!(hdr, white, "reference white");
        doc.color_context.management.working_reference.peak_nits = 2000;
        let peak = key(&doc);
        assert_ne!(white, peak, "reference peak");
        doc.color_context.management.sources.insert(
            AssetId(1),
            SourceInterpretation::Explicit {
                transfer: ColorTransfer::AribStdB67,
                primaries: ColorPrimaries::Bt2020,
                white: ColorWhitePoint::D65,
                ref_white_nits: 160,
                ref_peak_nits: 2000,
                gamma_rule_version: 1,
                insertion: Insertion::AppearancePreserving,
                input_intent: VersionedIntent::new(IntentId::None),
            },
        );
        assert_ne!(
            peak,
            key(&doc),
            "locked HLG interpretation of the same bytes"
        );
        doc.color_context.management.sources.clear();
        assert_eq!(key(&doc), peak, "undo lock");
        doc.color_context = ColorContext::sdr_rec709();
        assert_eq!(key(&doc), sdr, "undo project space");
        doc.color_context.management.preview.target_peak_nits = Some(1_000);
        assert_eq!(key(&doc), sdr, "monitor-only change");
    }

    #[test]
    fn cc8_generated_demand_drops_incompatible_rasters_and_reuses_undo() {
        let mut doc = title_document(vec![]);
        let keys = |doc: &Document| {
            let demand = reader_demand(
                doc,
                TimeCode::ZERO,
                doc.resolution,
                RenderScale::FullResolution,
                0,
                &mut FrameSizes::default(),
            )
            .unwrap();
            assert_eq!(demand.generated_keys.len(), 1);
            demand.generated_keys
        };
        let original = keys(&doc);
        doc.color_context = kinewright_core::ColorContext::hdr_rec2020();
        let hdr = keys(&doc);
        assert_ne!(original, hdr);
        doc.color_context.management.working_reference.peak_nits = 2000;
        assert_ne!(hdr, keys(&doc));
        doc.color_context = kinewright_core::ColorContext::sdr_rec709();
        assert_eq!(original, keys(&doc));
    }

    #[test]
    fn s3b_u2_second_paused_upload_moves_zero_bytes() {
        let mut renderer = test_renderer().expect("actual GPU required");
        let document = title_document(vec![]);
        let draw = |renderer: &mut FrameRenderer| {
            renderer
                .render_live(
                    &document,
                    TimeCode::ZERO,
                    document.resolution,
                    RenderScale::FullResolution,
                    DecodeStrategy::Seek,
                )
                .unwrap()
        };
        let (first, first_bytes) =
            crate::compositor::s3b_tests::uploaded_bytes(|| draw(&mut renderer));
        let (second, second_bytes) =
            crate::compositor::s3b_tests::uploaded_bytes(|| draw(&mut renderer));
        assert_eq!(*first.rgba, *second.rgba, "native working input parity");
        assert_eq!(first_bytes, 320 * 180 * 8, "real first submitted upload");
        assert_eq!(second_bytes, 0, "same paused CPU allocation is resident");
    }

    #[test]
    fn s3b_u2_semantic_key_uses_the_production_source_and_title_identity() {
        let frame = WorkingFrame {
            width: 1,
            height: 1,
            pixels: Arc::new(vec![f16::from_f32(0.5); 4]),
        };
        let source = VideoSourceKey::new(
            AssetId(1),
            Path::new("old.mkv"),
            &MediaSourceFingerprint {
                content_sha256: Some("a".repeat(64)),
                byte_len: Some(7),
            },
            Rational::new(30, 1).unwrap(),
            &ColorDescription::unknown(),
            None,
            Some(640),
        );
        let make = |content| {
            DecodedLayer {
                identity: Some((content, TimeCode(3))),
                clip: ClipId(1),
                frame: frame.clone(),
                effects: vec![],
                transition: TransitionRenderParams::default(),
                mode: LayerMode::NORMAL,
                recycle_on_drop: false,
                shot: None,
                matte: None,
                drawing: None,
            }
            .residency()
            .unwrap()
            .0
        };
        let key = make(ResidentContent::Video(Arc::new(source.clone())));
        let mut variants = vec![];
        let mut changed = source.clone();
        changed.asset = AssetId(2);
        variants.push(changed);
        let mut changed = source.clone();
        changed.path = "relinked.mkv".into();
        variants.push(changed);
        let mut changed = source.clone();
        changed.fingerprint = (&MediaSourceFingerprint {
            content_sha256: Some("b".repeat(64)),
            byte_len: Some(8),
        })
            .into();
        variants.push(changed);
        let mut changed = source.clone();
        changed.description = (&ColorDescription {
            transfer: ColorTransfer::Srgb,
            ..ColorDescription::unknown()
        })
            .into();
        variants.push(changed);
        let mut changed = source.clone();
        changed.assumption = Some(ColorSourceProfileAssumption::D65);
        variants.push(changed);
        let mut changed = source.clone();
        changed.fps = Rational::new(24, 1).unwrap();
        variants.push(changed);
        let mut changed = source;
        changed.max_width = Some(1280);
        variants.push(changed);
        for source in variants {
            assert_ne!(
                key,
                make(ResidentContent::Video(Arc::new(source))),
                "same allocation, changed source input"
            );
        }
        let original = make(ResidentContent::Generated((
            ClipId(1),
            (1, 1),
            Generated::Title(Title::default()),
            WorkingReference::default(),
        )));
        let changed = make(ResidentContent::Generated((
            ClipId(1),
            (1, 1),
            Generated::Title(Title {
                text: "changed".into(),
                ..Title::default()
            }),
            WorkingReference::default(),
        )));
        assert_ne!(
            original, changed,
            "same allocation, same clip, changed title"
        );
    }

    #[test]
    fn s3b_u2_document_replacement_with_reused_ids_clears_eligibility() {
        let mut renderer = test_renderer().expect("actual GPU required");
        let document = title_document(vec![]);
        let first = renderer
            .render_live(
                &document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .unwrap();
        assert_eq!(
            crate::compositor::s3b_tests::residents(&renderer.compositor).0,
            1
        );
        renderer.clear();
        assert_eq!(
            crate::compositor::s3b_tests::residents(&renderer.compositor).0,
            0,
            "new document never inherits eligibility"
        );
        let (second, bytes) = crate::compositor::s3b_tests::uploaded_bytes(|| {
            renderer
                .render_live(
                    &document,
                    TimeCode::ZERO,
                    document.resolution,
                    RenderScale::FullResolution,
                    DecodeStrategy::Seek,
                )
                .unwrap()
        });
        assert_eq!(*first.rgba, *second.rgba);
        assert_eq!(bytes, 320 * 180 * 8, "reused IDs upload the new allocation");
    }

    impl FrameRenderer {
        pub(crate) fn s3b_park_maps(&self) -> Vec<crate::compositor::s3b_tests::Deferred> {
            crate::compositor::s3b_tests::parked_maps(&self.compositor)
        }
        pub(crate) fn s3b_residents(&self) -> (usize, u64, Vec<std::sync::Weak<Vec<f16>>>) {
            crate::compositor::s3b_tests::residents(&self.compositor)
        }
    }

    fn test_renderer() -> Option<FrameRenderer> {
        Some(FrameRenderer::legacy_fixture(fixture_gpu_or_skip()?))
    }

    impl FrameRenderer {
        /// MO2 R16: the CPU twin over the production resolution and decode.
        pub(crate) fn twin_working(
            &mut self,
            document: &Document,
            project_at: TimeCode,
            resolution: (u32, u32),
        ) -> Result<LinearRgbaImage, MediaError> {
            let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
            let decoded = self.decoded_layers(
                document,
                project_at,
                resolution,
                scale,
                Video::Decode(strategy),
            )?;
            let layers = compositor_layers(&decoded);
            crate::compositor::twin::render_working(resolution, &layers, Some(&self.lut_library))
                .map_err(attribute_layer(&decoded, project_at))
        }

        /// MO2 ME9: the twin's 8-bit sub-texel envelope for the same frame.
        pub(crate) fn twin_envelope(
            &mut self,
            document: &Document,
            project_at: TimeCode,
            resolution: (u32, u32),
        ) -> Result<Vec<f32>, MediaError> {
            let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
            let decoded = self.decoded_layers(
                document,
                project_at,
                resolution,
                scale,
                Video::Decode(strategy),
            )?;
            let layers = compositor_layers(&decoded);
            let library = Some(&*self.lut_library);
            crate::compositor::twin::subtexel_envelope(resolution, &layers, library)
        }

        /// MO2 R12/R13: accumulator snapshots this renderer has taken.
        pub(crate) fn accumulator_copies(&self) -> u64 {
            self.compositor.accumulator_copies()
        }
    }

    fn working_frame_with_bytes(bytes: usize) -> WorkingFrame {
        assert_eq!(bytes % std::mem::size_of::<f16>(), 0);
        WorkingFrame {
            width: 1,
            height: 1,
            pixels: Arc::new(vec![f16::from_f32(0.0); bytes / std::mem::size_of::<f16>()]),
        }
    }

    fn title_key(id: u64) -> TitleCacheKey {
        (
            ClipId(id),
            (1, 1),
            Generated::Title(Title::default()),
            WorkingReference::default(),
        )
    }

    /// A one-clip title timeline, so the LUT plumbing can be exercised without
    /// a decoder in the path.
    fn title_document(effects: Vec<Effect>) -> Document {
        Document {
            resolution: (320, 180),
            duration: TimeCode(4),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId::default(),
                    source_range: TimeCode(0)..TimeCode(4),
                    content: ClipContent::Title(Title {
                        text: "CC4".into(),
                        ..Title::default()
                    }),
                    timeline_start: TimeCode::ZERO,
                    effects,
                    transition_in: None,
                    link: None,
                    picture_only: false,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                }],
            }],
            ..Document::default()
        }
    }

    #[test]
    fn a_published_lut_library_reaches_the_compositor_through_the_frame_renderer() {
        let Some(mut renderer) = test_renderer() else {
            return;
        };
        let mut look = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "creative_look".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        };
        look.parameters
            .insert("lut_asset_id".to_owned(), ParamValue::Integer(1));
        // MO2 R8: the render entry validates the document, so the look's
        // asset is registered; only the renderer's library is unpublished.
        let mut document = title_document(vec![look]);

        let directory = TempDirectory::new("cc4-renderer-library");
        let store = LutStore::for_project(&directory.path("project.kinewright"))
            .expect("a temporary project derives a store root");
        let source = directory.path("identity.cube");
        std::fs::write(
            &source,
            "LUT_3D_SIZE 2
             0.000000 0.000000 0.000000
1.000000 0.000000 0.000000
             0.000000 1.000000 0.000000
1.000000 1.000000 0.000000
             0.000000 0.000000 1.000000
1.000000 0.000000 1.000000
             0.000000 1.000000 1.000000
1.000000 1.000000 1.000000
",
        )
        .expect("the fixture LUT is written");
        let asset = store
            .import_lut_asset(&source)
            .expect("the fixture LUT imports")
            .into_lut_asset(LutAssetId(1));
        document.lut_assets.push(asset.clone());

        let error = renderer
            .render(
                &document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect_err("an unpublished library blocks an active LUT node");
        let MediaError::Backend(message) = error else {
            panic!("expected a backend error");
        };
        assert!(
            message.starts_with("missing_lut_asset:"),
            "unexpected message: {message}"
        );

        let (library, _) = LutLibrary::build(&[asset], Some(&store));
        assert_eq!(library.len(), 1);
        renderer.set_lut_library(Arc::new(library));

        let frame = renderer
            .render(
                &document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect("a published library resolves the node");
        assert_eq!((frame.width, frame.height), document.resolution);

        renderer
            .render_delivery(
                &document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect("the delivery path resolves the node too");
    }

    /// A hand-written `S = 2` `.cube` whose corner samples are chosen by
    /// `map`, so two fixtures are different *looks* rather than two spellings
    /// of one lattice.
    fn corner_cube(map: impl Fn([f32; 3]) -> [f32; 3]) -> String {
        use std::fmt::Write as _;
        let mut text = String::from("LUT_3D_SIZE 2\n");
        for blue in [0.0_f32, 1.0] {
            for green in [0.0_f32, 1.0] {
                for red in [0.0_f32, 1.0] {
                    let [r, g, b] = map([red, green, blue]);
                    let _ = writeln!(text, "{r:.6} {g:.6} {b:.6}");
                }
            }
        }
        text
    }

    #[test]
    fn two_documents_sharing_one_asset_id_render_to_their_own_lattices() {
        let Some(mut renderer) = test_renderer() else {
            return;
        };
        let directory = TempDirectory::new("cc4-per-document-library");
        let store = LutStore::for_project(&directory.path("project.kinewright"))
            .expect("a temporary project derives a store root");

        let import = |name: &str, text: &str| {
            let source = directory.path(name);
            std::fs::write(&source, text).expect("the fixture LUT is written");
            store
                .import_lut_asset(&source)
                .expect("the fixture LUT imports")
                .into_lut_asset(LutAssetId(1))
        };
        let identity = import("identity.cube", &corner_cube(|rgb| rgb));
        let inverted = import(
            "inverted.cube",
            &corner_cube(|[r, g, b]| [1.0 - r, 1.0 - g, 1.0 - b]),
        );
        assert_eq!(identity.id, inverted.id, "the ids collide on purpose");
        assert_ne!(identity.sha256, inverted.sha256, "the looks differ");

        let mut published = std::collections::HashMap::new();
        for asset in [&identity, &inverted] {
            let (library, _) = LutLibrary::build(std::slice::from_ref(asset), Some(&store));
            for (_, sha256, lut) in library.entries() {
                published.insert(sha256.to_owned(), Arc::clone(lut));
            }
        }
        assert_eq!(published.len(), 2);

        let mut look = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "creative_look".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        };
        look.parameters
            .insert("lut_asset_id".to_owned(), ParamValue::Integer(1));

        let mut render_with = |asset: &kinewright_core::LutAsset| {
            let mut document = title_document(vec![look.clone()]);
            document.lut_assets = vec![asset.clone()];
            let (library, unbound) =
                LutLibrary::from_document_assets(&document.lut_assets, &published);
            assert!(unbound.is_empty(), "both looks were published");
            renderer.set_lut_library(Arc::new(library));
            renderer
                .render(
                    &document,
                    TimeCode::ZERO,
                    document.resolution,
                    RenderScale::FullResolution,
                    DecodeStrategy::Seek,
                )
                .expect("the document-local library resolves its own node")
        };

        let first = render_with(&identity);
        let second = render_with(&inverted);
        assert_eq!((first.width, first.height), (second.width, second.height));
        assert_ne!(
            *first.rgba, *second.rgba,
            "two documents that both call their look asset 1 must not render the same frame"
        );

        let again = render_with(&identity);
        assert_eq!(*again.rgba, *first.rgba);
    }

    #[test]
    fn title_bytes_are_reserved_before_video_cache_growth() {
        let Some(mut renderer) = test_renderer() else {
            return;
        };
        renderer.cache_budget = 100;
        assert!(renderer.cache_title_frame(title_key(1), working_frame_with_bytes(80)));
        assert_eq!(renderer.cache_stats().bytes, 80);

        renderer.reserve_cache_bytes(30);
        assert!(renderer.title_cache.is_empty());
        assert!(renderer.total_cache_bytes().saturating_add(30) <= renderer.cache_budget);
    }

    #[test]
    fn oversized_title_is_rendered_without_being_cached() {
        let Some(mut renderer) = test_renderer() else {
            return;
        };
        renderer.cache_budget = 100;
        assert!(!renderer.cache_title_frame(title_key(1), working_frame_with_bytes(120)));
        assert!(renderer.title_cache.is_empty());
        assert_eq!(renderer.cache_stats().bytes, 0);
    }

    #[test]
    fn managed_renderer_resolves_hdr_only_for_visible_layers_in_sdr() {
        let asset = MediaAsset {
            id: AssetId(1),
            path: "hdr.mov".into(),
            name: "hdr".into(),
            kind: kinewright_core::MediaKind::Video,
            fps: Rational::new(30, 1).unwrap(),
            duration: TimeCode(10),
            color_description: pq_source(),
            resolution: Some((320, 180)),
            remote_locator: None,
            source_fingerprint: MediaSourceFingerprint::unknown(),
            assumed_from: None,
            hdr_source_metadata: Vec::new(),
        };
        let mut doc = single_clip_document(asset);
        doc.validate().unwrap();
        validate_managed_context(&doc).unwrap();
        let layers = visual_layers_at(&doc, TimeCode(3)).unwrap();
        let TimelineVisualLayer::Video(layer) = &layers[0] else {
            panic!("the recording must be visible")
        };
        let asset = doc.asset(layer.source.asset).unwrap();
        let management = &doc.color_context.management;
        assert_eq!(
            management.resolve_source(asset).unwrap().input_intent.id,
            kinewright_core::IntentId::EetfToTarget
        );
        let input = resolve_input(management, asset).unwrap();
        assert_eq!(input.description, pq_source());
        assert!(visual_layers_at(&doc, TimeCode(10)).unwrap().is_empty());
        doc.tracks[0].clips[0].enabled = false;
        assert!(visual_layers_at(&doc, TimeCode(3)).unwrap().is_empty());
    }

    #[test]
    fn managed_renderer_accepts_a_valid_hdr_working_reference() {
        let doc = Document {
            color_context: kinewright_core::ColorContext::hdr_rec2020(),
            ..Document::default()
        };
        doc.validate().unwrap();
        validate_managed_context(&doc).unwrap();
    }

    #[test]
    fn managed_renderer_rejects_incompatible_working_or_monitoring_targets() {
        let mut working = Document::default();
        working.color_context.working.transfer = ColorTransfer::Bt709;
        let error = validate_managed_context(&working).expect_err("working target must match");
        assert!(error.to_string().contains("working="));

        let mut monitoring = Document::default();
        monitoring.color_context.monitoring.transfer = ColorTransfer::Srgb;
        let error =
            validate_managed_context(&monitoring).expect_err("monitoring target must match");
        assert!(error.to_string().contains("monitoring="));
    }

    #[test]
    fn managed_renderer_accepts_exact_user_override_targets() {
        let mut document = Document::default();
        document.color_context.working.provenance = kinewright_core::ColorProvenance::UserOverride;
        document.color_context.monitoring.provenance =
            kinewright_core::ColorProvenance::UserOverride;
        document.color_context.delivery.provenance = kinewright_core::ColorProvenance::UserOverride;
        assert!(document.color_context.is_managed_sdr_compatible());
        validate_managed_context(&document).expect("exact user overrides remain executable");
    }

    #[test]
    fn preview_resolution_preserves_aspect_and_never_upscales() {
        let proxy = RenderScale::Proxy {
            max_width: PREVIEW_MAX_WIDTH,
        };
        assert_eq!(proxy.output_resolution((3840, 2160)), (1280, 720));
        assert_eq!(proxy.output_resolution((640, 360)), (640, 360));
        assert_eq!(proxy.output_resolution((2160, 3840)), (1280, 2275));
    }

    #[test]
    fn proxy_resolution_is_capped_at_the_memory_proxy_width() {
        let proxy = RenderScale::Proxy { max_width: 8_192 };
        assert_eq!(proxy.output_resolution((3_840, 2_160)), (1_280, 720));
    }

    #[test]
    fn proxy_width_is_part_of_decoder_and_cache_identity() {
        let asset = AssetId(7);
        let path = Path::new("fixture.mkv");
        let fingerprint = MediaSourceFingerprint::unknown();
        let description = ColorDescription::unknown();
        assert_ne!(
            VideoSourceKey::new(
                asset,
                path,
                &fingerprint,
                Rational::new(30, 1).unwrap(),
                &description,
                None,
                Some(1280),
            ),
            VideoSourceKey::new(
                asset,
                path,
                &fingerprint,
                Rational::new(30, 1).unwrap(),
                &description,
                None,
                Some(640),
            )
        );
    }

    #[test]
    fn source_identity_changes_for_same_asset_id_when_runtime_inputs_change() {
        let asset = AssetId(7);
        let path = Path::new("fixture.mkv");
        let fingerprint = MediaSourceFingerprint {
            content_sha256: Some(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            ),
            byte_len: Some(123),
        };
        let description = ColorDescription::unknown();
        let baseline = VideoSourceKey::new(
            asset,
            path,
            &fingerprint,
            Rational::new(30, 1).unwrap(),
            &description,
            None,
            Some(640),
        );

        let changed_path = VideoSourceKey::new(
            asset,
            Path::new("relinked.mkv"),
            &fingerprint,
            Rational::new(30, 1).unwrap(),
            &description,
            None,
            Some(640),
        );
        assert_ne!(baseline, changed_path, "relinks need a fresh decoder");

        let changed_fingerprint = VideoSourceKey::new(
            asset,
            path,
            &MediaSourceFingerprint {
                content_sha256: Some(
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                ),
                byte_len: Some(456),
            },
            Rational::new(30, 1).unwrap(),
            &description,
            None,
            Some(640),
        );
        assert_ne!(
            baseline, changed_fingerprint,
            "a verified content change needs a fresh decoder"
        );

        let changed_description = ColorDescription {
            transfer: kinewright_core::ColorTransfer::Srgb,
            ..description.clone()
        };
        let changed_color = VideoSourceKey::new(
            asset,
            path,
            &fingerprint,
            Rational::new(30, 1).unwrap(),
            &changed_description,
            None,
            Some(640),
        );
        assert_ne!(
            baseline, changed_color,
            "a same-id colour override needs a fresh managed decoder"
        );

        let mut decoder_cache = HashMap::new();
        decoder_cache.insert(baseline, "old");
        decoder_cache.insert(changed_path, "relinked");
        decoder_cache.insert(changed_fingerprint, "changed content");
        decoder_cache.insert(changed_color, "changed colour");
        assert_eq!(
            decoder_cache.len(),
            4,
            "each candidate document must resolve a distinct source cache entry"
        );
    }

    fn generated_solid_source(label: &str, color: &str) -> GeneratedMedia {
        let filter = format!("color=c={color}:size=16x16:rate=1:duration=1");
        GeneratedMedia::ffmpeg(
            label,
            &[
                "-f",
                "lavfi",
                "-i",
                &filter,
                "-frames:v",
                "1",
                "-c:v",
                "ffv1",
                "-pix_fmt",
                "yuv444p",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
            ],
            "mkv",
        )
    }

    fn mean_channel(pixels: &[u8], channel: usize) -> f32 {
        let count = u16::try_from(pixels.len() / 4).expect("test image fits in u16");
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| f32::from(pixel[channel]))
            .sum::<f32>()
            / f32::from(count)
    }

    #[test]
    fn thumbnail_for_document_reopens_same_id_after_relink() {
        initialize_ffmpeg().expect("FFmpeg should initialize for relink identity fixture");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let red = generated_solid_source("source-identity-red", "red");
        let blue = generated_solid_source("source-identity-blue", "blue");
        let mut red_asset = probe_path(red.path(), AssetId(11)).expect("red source should probe");
        let mut blue_asset =
            probe_path(blue.path(), AssetId(11)).expect("blue source should probe");
        let description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: kinewright_core::ColorMatrix::Bt709,
            range: kinewright_core::ColorRange::Limited,
            white_point: kinewright_core::ColorWhitePoint::D65,
            bit_depth: kinewright_core::ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: kinewright_core::ColorProvenance::UserOverride,
        };
        red_asset.color_description = description.clone();
        blue_asset.color_description = description;
        let red_document = Arc::new(single_clip_document(red_asset));
        let blue_document = Arc::new(single_clip_document(blue_asset));
        let engine = crate::engine::FfmpegMediaEngine::new_with_test_data_dir(
            gpu,
            crate::test_support::TempDirectory::new("dq1-test-engine"),
        )
        .expect("media engine should start for relink identity fixture")
        .into_legacy_fixture();

        let red_thumbnail = engine
            .thumbnail_for_document(Arc::clone(&red_document), TimeCode::ZERO, 16)
            .expect("red thumbnail should render");
        let blue_thumbnail = engine
            .thumbnail_for_document(Arc::clone(&blue_document), TimeCode::ZERO, 16)
            .expect("blue thumbnail should render");
        assert_eq!(
            (red_thumbnail.width, red_thumbnail.height),
            (blue_thumbnail.width, blue_thumbnail.height)
        );
        assert_ne!(
            red_thumbnail.pixels, blue_thumbnail.pixels,
            "thumbnail_for_document must not reuse a same-id decoder after relink"
        );
        assert!(
            mean_channel(&red_thumbnail.pixels, 0) > mean_channel(&red_thumbnail.pixels, 2),
            "red relink candidate should render red content"
        );
        assert!(
            mean_channel(&blue_thumbnail.pixels, 2) > mean_channel(&blue_thumbnail.pixels, 0),
            "blue relink candidate should render blue content"
        );
    }

    #[test]
    fn proxy_prefetch_stays_below_the_cache_byte_budget() {
        let bytes = rgba_bytes((1280, 720));
        let cached_frames = usize::try_from(prefetch_frames(bytes) + 1).unwrap();
        assert_eq!(cached_frames, 16);
        assert!(bytes.saturating_mul(cached_frames) < FRAME_CACHE_BYTE_BUDGET);
    }

    #[test]
    fn full_resolution_prefetch_shrinks_to_fit_the_same_budget() {
        let bytes = rgba_bytes((3840, 2160));
        let cached_frames = usize::try_from(prefetch_frames(bytes) + 1).unwrap();
        assert_eq!(cached_frames, 7);
        assert!(bytes.saturating_mul(cached_frames) < FRAME_CACHE_BYTE_BUDGET);
    }

    fn unsupported_source() -> ColorDescription {
        ColorDescription {
            transfer: ColorTransfer::Bt709,
            ..pq_source()
        }
    }

    fn pq_source() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Smpte2084,
            matrix: ColorMatrix::Bt2020Ncl,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Ten,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        }
    }

    #[test]
    fn managed_decode_error_names_asset_field_observed_allowed_and_recovery() {
        // IN1 §4.2 rule 10, nit 5: the input is the typed refusal the decoder
        // now raises. The old `MediaError::Backend("managed source profile
        // rejected")` still lands in the `error =>` catch-all after rule 9 and
        // still produces a `Backend`, so the two new assertions below could
        // not hold on it.
        let error = contextual_managed_decode_error(
            AssetId(7),
            Path::new("/media/hdr-master.mov"),
            &unsupported_source(),
            None,
            MediaError::SourceColor(kinewright_core::ColorSourceError::UnsupportedPrimaries(
                ColorPrimaries::Bt2020,
            )),
        );
        assert_eq!(error.recovery_code(), Some("unsupported_source_primaries"));
        assert!(
            matches!(error, MediaError::SourceColorForAsset(_)),
            "the typed refusal must keep its type through the contextual wrap"
        );
        let message = error.to_string();
        assert!(message.contains("asset 7"), "{message}");
        assert!(message.contains("/media/hdr-master.mov"), "{message}");
        assert!(
            message.contains("source_color=unsupported_source_"),
            "{message}"
        );
        assert!(message.contains("field="), "{message}");
        assert!(message.contains("observed="), "{message}");
        assert!(message.contains("allowed="), "{message}");
        assert!(message.contains("recovery="), "{message}");
        assert!(
            message.contains("Apply an explicit supported source-colour override"),
            "{message}"
        );
    }

    #[test]
    fn managed_decode_error_keeps_the_typed_decoder_format_variant_and_its_fields() {
        let error = contextual_managed_decode_error(
            AssetId(3),
            Path::new("/media/ten-bit.mov"),
            &unsupported_source(),
            None,
            MediaError::UnsupportedDecoderFormat {
                path: Path::new("/media/ten-bit.mov").into(),
                format: "yuv420p10le".to_owned(),
                declared_bit_depth: Some(10),
                decoder_bit_depth: Some(8),
                reason: "swscale would discard the declared depth".to_owned(),
            },
        );
        assert_eq!(error.recovery_code(), Some("unsupported_decoder_format"));
        let message = error.to_string();
        assert!(message.contains("unsupported_decoder_format"), "{message}");
        assert!(message.contains("asset 3"), "{message}");
        assert!(message.contains("field=primaries"), "{message}");
        assert!(message.contains("observed=Bt2020"), "{message}");
        assert!(message.contains("allowed=bt709"), "{message}");
        assert!(message.contains("Recovery:"), "{message}");
    }

    #[test]
    fn managed_decode_error_reports_a_supported_source_profile_when_metadata_is_fine() {
        let mut description = pq_source();
        description.primaries = ColorPrimaries::Bt709;
        description.transfer = ColorTransfer::Bt709;
        description.matrix = ColorMatrix::Bt709;
        let error = contextual_managed_decode_error(
            AssetId(1),
            Path::new("/media/ok.mov"),
            &description,
            None,
            MediaError::Backend("decoder could not open the stream".to_owned()),
        );
        let message = error.to_string();
        assert!(message.contains("source_color=supported"), "{message}");
        assert!(message.contains("source_profile="), "{message}");
    }

    /// Review-1 B1 (MO2 R8), ported from the reviewer's failing probe: the
    /// render entry refuses an invalid document even when the offending clip
    /// is disabled, and still omits a valid disabled clip.
    #[test]
    fn reviewer1_render_must_defensively_reject_disabled_invalid_adjustment() {
        use kinewright_core::{OpError, Operation, Transition};
        let Some(mut renderer) = test_renderer() else {
            return;
        };
        let mut document = Document {
            resolution: (32, 18),
            ..Document::default()
        };
        Operation::AddTrack {
            track: Track {
                id: TrackId(901),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
        .apply(&mut document)
        .unwrap();
        Operation::AddAdjustmentClip {
            track: TrackId(901),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        }
        .apply(&mut document)
        .unwrap();
        let clip = &mut document.tracks[0].clips[0];
        clip.enabled = false;
        let valid = document.clone();
        let mut pixels = [0; 32 * 18 * 8];
        let mut deliver = |doc: &Document| {
            renderer.render_delivery_into(
                doc,
                TimeCode::ZERO,
                doc.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Sequential,
                &mut pixels,
                32 * 8,
            )
        };
        deliver(&document).unwrap();
        let clip = &mut document.tracks[0].clips[0];
        clip.transition_in = Some(Transition {
            name: "fade_from_black".into(),
            duration: TimeCode(5),
        });
        let expected = OpError::TransitionUnsupportedOnAdjustment {
            clip: clip.id,
            transition: "fade_from_black".into(),
        };
        assert_eq!(document.validate(), Err(expected.clone()));
        assert_eq!(
            deliver(&document),
            Err(MediaError::InvalidDocument(Box::new(expected.clone())))
        );
        let (at, full) = (TimeCode(0), RenderScale::FullResolution);
        let refused = renderer.render(&document, at, (32, 18), full, DecodeStrategy::Seek);
        assert_eq!(
            refused.err(),
            Some(MediaError::InvalidDocument(Box::new(expected))),
            "invalid disabled adjustment rendered a frame successfully"
        );
        let working = renderer.render_working(&document, at, (32, 18), full, DecodeStrategy::Seek);
        assert!(matches!(working, Err(MediaError::InvalidDocument(_))));
        let omitted = renderer.render_working(&valid, at, (32, 18), full, DecodeStrategy::Seek);
        assert!(
            omitted
                .unwrap()
                .pixels
                .chunks(4)
                .all(|p| p == [0.0, 0.0, 0.0, 1.0])
        );
    }

    /// Three video tracks showing one source at once, from source frames 0,
    /// 100 and 200: one source cache, three demand points.
    fn three_demands_on_one_source(asset: MediaAsset) -> Document {
        let mut document = single_clip_document(asset);
        let track = document.tracks[0].clone();
        document.tracks.clear();
        for (index, start) in [0_i64, 100, 200].into_iter().enumerate() {
            let mut track = track.clone();
            let id = u64::try_from(index).expect("small") + 1;
            (track.id, track.clips[0].id) = (TrackId(id), ClipId(id));
            track.clips[0].source_range = TimeCode(start)..TimeCode(start + 40);
            document.tracks.push(track);
        }
        document.duration = TimeCode(40);
        document
    }

    /// The frames of the one source cache, and its charged bytes.
    fn resident(renderer: &FrameRenderer, frames: &[i64]) -> (Vec<i64>, usize) {
        let [source] = renderer.video_sources.values().collect::<Vec<_>>()[..] else {
            panic!("one source cache");
        };
        let held = frames.iter().copied();
        let held = held
            .filter(|at| source.cache.contains(TimeCode(*at)))
            .collect();
        (held, source.cache.byte_len())
    }

    /// PF1 K-5 (review B F3): three demand windows on one source overflow
    /// its 32-entry ring; capacity eviction must keep every frame the render
    /// shows resident and charged, the first window's frame 0 included.
    #[test]
    fn capacity_eviction_keeps_every_shown_frame_of_one_source() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_media, asset) = small_source("pf1-pins", "testsrc2", 1, 8);
        let document = three_demands_on_one_source(asset);
        let frame = working_bytes((64, 36));
        let mut renderer = FrameRenderer::legacy_preview_fixture(gpu);
        renderer.set_cache_budget(64 * frame);
        let scale = RenderScale::Proxy { max_width: 1280 };
        let strategy = DecodeStrategy::Sequential;
        let shown = renderer.render_live(&document, TimeCode(0), (64, 36), scale, strategy);
        shown.expect("a frame renders");
        let (held, bytes) = resident(&renderer, &[0, 100, 200]);
        assert_eq!(held, [0, 100, 200], "every shown frame is resident");
        let source = renderer.video_sources.values().next().expect("one source");
        assert!(
            source.cache.eviction_count() > 0,
            "the windows overflowed the ring"
        );
        assert_eq!(source.cache.len(), FRAME_CACHE_CAPACITY);
        // Charged once per distinct allocation (grid frames share one), the
        // three shown frames among them, within the budget.
        let charged = 3 * frame..=64 * frame;
        assert!(charged.contains(&bytes), "the shown frames are charged");
    }

    /// PF1 K-6 (review B S2): the preview's overshoot is bounded by demand
    /// points, not sources: with a one-frame budget and three points on one
    /// source, the three shown frames stay, live = max(C, P·f) = 3f.
    #[test]
    fn overshoot_is_bounded_by_the_demand_points() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_media, asset) = small_source("pf1-overshoot", "testsrc2", 1, 8);
        let document = three_demands_on_one_source(asset);
        let frame = working_bytes((64, 36));
        let mut renderer = FrameRenderer::legacy_preview_fixture(gpu);
        renderer.set_cache_budget(frame);
        let scale = RenderScale::Proxy { max_width: 1280 };
        for at in [0, 1, 2] {
            let strategy = DecodeStrategy::Sequential;
            let composed = renderer.render_live(&document, TimeCode(at), (64, 36), scale, strategy);
            composed.expect("a frame renders");
            let shown = [at, 100 + at, 200 + at];
            let (held, bytes) = resident(&renderer, &shown);
            assert_eq!(held, shown, "the shown frames stay");
            assert_eq!(renderer.total_cache_bytes(), bytes);
            assert_eq!(bytes, 3 * frame, "live = max(C, P·f) with P = 3");
        }
    }

    /// PF1 K-6 (re-review D4): documents S1's bound across sources, not a
    /// fix. C = 4f; source A demands 0/100/200 (three pins), B demands 0.
    /// Each share is 2f: A cannot evict a pin and B, at exactly its share,
    /// is not over it, so 5f stay resident: over C and over max(C, P·f) =
    /// 4f, and equal to the sum over sources of max(share, pinned) =
    /// 3f + 2f. S2b-3's I12 must close this.
    #[test]
    fn mixed_sources_hold_their_shares_and_pins_over_the_budget() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_a, a) = small_source("pf1-mixed-a", "testsrc2", 1, 8);
        let (_b, b) = small_source("pf1-mixed-b", "smptebars", 2, 8);
        let mut document = three_demands_on_one_source(a);
        let mut track = document.tracks[0].clone();
        (track.id, track.clips[0].id, track.clips[0].asset) = (TrackId(4), ClipId(4), b.id);
        track.clips[0].source_range = TimeCode(0)..TimeCode(40);
        document.tracks.push(track);
        document.media_pool.push(b);
        let frame = working_bytes((64, 36));
        let mut renderer = FrameRenderer::legacy_preview_fixture(gpu);
        renderer.set_cache_budget(4 * frame);
        let scale = RenderScale::Proxy { max_width: 1280 };
        let strategy = DecodeStrategy::Sequential;
        let shown = renderer.render_live(&document, TimeCode(0), (64, 36), scale, strategy);
        shown.expect("a frame renders");
        let mut held = renderer
            .video_sources
            .values()
            .map(|source| source.cache.byte_len() / frame)
            .collect::<Vec<_>>();
        held.sort_unstable();
        assert_eq!(held, [2, 3], "B its 2f share, A its three pins");
        assert_eq!(renderer.total_cache_bytes(), 5 * frame);
    }

    /// A 64×36 ffv1 BT.709 source of `seconds` at 30 fps.
    fn small_source(
        label: &str,
        filter: &str,
        id: u64,
        seconds: u32,
    ) -> (GeneratedMedia, MediaAsset) {
        let filter = format!("{filter}=size=64x36:rate=30:duration={seconds}");
        let args = [
            "-f", "lavfi", "-i", &filter, "-c:v", "ffv1", "-pix_fmt", "yuv420p",
        ];
        let media = GeneratedMedia::ffmpeg(label, &args, "mkv");
        let mut asset = probe_path(media.path(), AssetId(id)).expect("source probes");
        asset.color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: kinewright_core::ColorMatrix::Bt709,
            range: kinewright_core::ColorRange::Limited,
            white_point: kinewright_core::ColorWhitePoint::D65,
            bit_depth: kinewright_core::ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: kinewright_core::ColorProvenance::UserOverride,
        };
        (media, asset)
    }

    /// PF1 K-6 (review B F5): a thumbnail on the preview renderer keeps
    /// today's policy: the preview's demand is not rebuilt by it.
    #[test]
    fn a_thumbnail_leaves_the_preview_demand_alone() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_media, asset) = small_source("pf1-thumb", "testsrc2", 1, 2);
        let document = single_clip_document(asset);
        let scale = RenderScale::Proxy { max_width: 1280 };
        let mut renderer = FrameRenderer::legacy_preview_fixture(gpu);
        let strategy = DecodeStrategy::Sequential;
        let live = renderer.render_live(&document, TimeCode(5), (64, 36), scale, strategy);
        live.expect("a preview frame");
        let demand = |renderer: &FrameRenderer| {
            let demand = renderer.preview.as_ref().expect("the preview renderer");
            (demand.sources.clone(), demand.generated)
        };
        let before = demand(&renderer);
        assert_eq!(before.0.values().collect::<Vec<_>>(), [&[TimeCode(5)]]);
        let thumbnail = renderer.render_thumbnail(&document, TimeCode(40), (64, 36), scale);
        thumbnail.expect("a thumbnail");
        assert_eq!(demand(&renderer), before);

        // An error return restores the demand too (re-review nit).
        let mut missing = document.clone();
        missing.media_pool[0].path = "/nonexistent/pf1-thumbnail.mkv".into();
        let failed = renderer.render_thumbnail(&missing, TimeCode(40), (64, 36), scale);
        assert!(failed.is_err(), "the source is missing");
        assert_eq!(demand(&renderer), before, "restored after an error");

        // And so does unwinding: the restoration is scoped.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let aside = PreviewAside::new(&mut renderer);
            assert!(aside.renderer.preview.is_none(), "set aside");
            panic!("a thumbnail render unwinds");
        }));
        assert!(unwound.is_err());
        assert_eq!(demand(&renderer), before, "restored while unwinding");
    }

    /// PF1 G5 (K-6): two continuous sources under a binding budget decode
    /// with 0 seeks after warm-up on the preview renderer; today's policy
    /// thrashes on the same budget (the control).
    #[test]
    fn preview_window_plays_two_continuous_sources_without_seeking() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_a, lower) = small_source("pf1-g5-a", "testsrc2", 1, 2);
        let (_b, upper) = small_source("pf1-g5-b", "smptebars", 2, 2);
        let mut document = single_clip_document(lower);
        let mut track = document.tracks[0].clone();
        (track.id, track.clips[0].id, track.clips[0].asset) = (TrackId(2), ClipId(2), upper.id);
        document.tracks.push(track);
        document.media_pool.push(upper);
        let scale = RenderScale::Proxy { max_width: 1280 };
        let seeks_after_warm_up = |mut renderer: FrameRenderer| {
            renderer.set_cache_budget(12 * working_bytes((64, 36)));
            let mut warm = 0;
            for at in 0..60 {
                let strategy = DecodeStrategy::Sequential;
                let frame = renderer.render(&document, TimeCode(at), (64, 36), scale, strategy);
                frame.expect("frame renders");
                warm = if at == 0 {
                    renderer.video_seek_count()
                } else {
                    warm
                };
            }
            renderer.video_seek_count() - warm
        };
        assert_eq!(
            seeks_after_warm_up(FrameRenderer::legacy_preview_fixture(gpu.clone())),
            0
        );
        assert!(
            seeks_after_warm_up(FrameRenderer::legacy_fixture(gpu)) > 0,
            "the control"
        );
    }

    #[test]
    fn the_inset_keeps_pace_so_the_main_reader_can_prefetch_the_cut() {
        let required = vec![410, 1947];
        let future = (148..=152).flat_map(|frame| {
            let main = if frame < 151 {
                263 + frame
            } else {
                1047 + frame - 151
            };
            [main, 1800 + frame].map(|time| backwards::Ahead { time, frame })
        });
        let ahead = source_lookahead(147, &required, 11, future);
        assert!(consecutive_pairs(147, &ahead));
        let lookahead = ahead.into_iter().map(|it| it.time).collect();
        let plan = crate::sched::plan_playback(&[(0, required, lookahead)], 2, &[0]).unwrap();
        assert_eq!(plan.regions[0].1.lookahead, [411, 412, 413, 1047]);
        assert_eq!(plan.regions[1].1.lookahead, [1948, 1949, 1950, 1951]);
    }

    #[test]
    fn sparse_and_blended_frames_keep_the_last_slot() {
        let repeated = [(1, 401), (2, 1047)].map(|(frame, time)| backwards::Ahead { time, frame });
        assert!(!consecutive_pairs(0, &repeated));
        let sparse = [
            (146, 411),
            (146, 1946),
            (147, 1947),
            (148, 412),
            (148, 1948),
            (149, 1949),
            (150, 413),
            (150, 1950),
            (151, 1047),
            (151, 1951),
        ]
        .map(|(frame, time)| backwards::Ahead { time, frame });
        assert_eq!(
            source_lookahead(145, &[410, 1945], 11, sparse.into_iter())
                .last()
                .map(|it| it.time),
            Some(1047)
        );

        let blended = (539..=548).map(|time| backwards::Ahead {
            time,
            frame: 138 + (time - 539) / 2,
        });
        assert_eq!(
            source_lookahead(137, &[537, 538], 11, blended)
                .last()
                .map(|it| it.time),
            Some(547)
        );
    }

    #[test]
    fn sequential_export_of_overlapping_same_source_layers_avoids_ping_pong_seeks() {
        initialize_ffmpeg().expect("FFmpeg should initialize");
        let Some(gpu) = fixture_gpu_or_skip() else {
            return;
        };
        let (_media, asset) = small_source("export-slots", "testsrc2", 1, 3);
        let clip_at = |id: u64, source_start: i64| Clip {
            id: ClipId(id),
            asset: asset.id,
            source_range: TimeCode(source_start)..TimeCode(source_start + 15),
            timeline_start: TimeCode(0),
            content: ClipContent::Media,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            enabled: true,
            enabled_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        let document = Document {
            resolution: (64, 36),
            duration: TimeCode(15),
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip_at(1, 0)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip_at(2, 45)],
                },
            ],
            media_pool: vec![asset],
            ..Document::default()
        };
        document.validate().expect("valid");
        let mut renderer = FrameRenderer::legacy_export_fixture(gpu);
        // Tight budget that holds 4 frames across the 2 streams (2 frames each)
        // so both streams must share the budget without evicting one another.
        renderer.set_cache_budget(4 * working_bytes((64, 36)));
        for frame in 0..15 {
            renderer
                .render_delivery(
                    &document,
                    TimeCode(frame),
                    (64, 36),
                    RenderScale::FullResolution,
                    DecodeStrategy::Sequential,
                )
                .expect("sequential delivery render");
        }
        assert_eq!(
            renderer.video_seek_count(),
            2,
            "each overlapping sequential stream should seek once instead of ping-ponging"
        );
    }
}

/// MO2 R28 (ME14): a resident compositor frame's phases.
#[cfg(test)]
pub(crate) mod phases {
    use std::time::Duration;

    use super::*;

    /// [`FrameRenderer::render_timed`]'s compositor frame, split by
    /// [`crate::compositor::phases::monitor`].
    pub(crate) fn render(
        renderer: &mut FrameRenderer,
        document: &Document,
        at: TimeCode,
        resolution: (u32, u32),
        scale: RenderScale,
    ) -> Result<([Duration; 3], Duration), MediaError> {
        let strategy = DecodeStrategy::Sequential;
        let decoded = renderer.decoded_layers(
            document,
            at,
            resolution,
            scale,
            super::Video::Decode(strategy),
        )?;
        crate::compositor::phases::monitor(
            &renderer.compositor,
            resolution,
            &compositor_layers(&decoded),
            &document.color_context.monitoring,
            Some(&renderer.lut_library),
        )
    }
}

/// K-1 (review B F2): what a render allocates against what admission
/// reserved for it.
#[cfg(test)]
mod k1_allocation {
    use kinewright_core::{BlendMode, ClipContent, SolidColor, Track, TrackId, TrackKind};

    use super::*;
    use crate::{cc1_fixtures::fallback_gpu, engine::monitor_max_width, frame::CachedFrame};

    /// A solid, a title, two adjustments and a shape allocate exactly G, the
    /// generated bytes `reader_demand` reserves; the adjustments and the shape
    /// share one process-wide frame with no pixel buffer (R38 D4: every
    /// layer's frame is counted, none filtered out).
    #[test]
    fn a_render_allocates_exactly_its_generated_reservation() {
        let clip = |id: u64, content| {
            crate::mo2_fixtures::clip(id, content, BlendMode::Normal, Vec::new())
        };
        let solid = ClipContent::Solid(SolidColor { r: 1, g: 2, b: 3 });
        let title = ClipContent::Title(Title {
            text: "K-1".into(),
            ..Title::default()
        });
        let clips = [
            clip(1, solid),
            clip(2, ClipContent::Adjustment),
            clip(3, title),
            clip(4, ClipContent::Adjustment),
            crate::mo2_fixtures::clip(
                5,
                ClipContent::Shape(ShapeKind::Ellipse),
                BlendMode::Normal,
                vec![crate::mo2_fixtures::effect(
                    1,
                    kinewright_core::SHAPE_EFFECT,
                    &[],
                )],
            ),
        ];
        let document = Document {
            resolution: (160, 88),
            duration: TimeCode(9),
            tracks: (1..)
                .zip(clips)
                .map(|(id, clip)| Track {
                    id: TrackId(id),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip],
                })
                .collect(),
            ..Document::default()
        };
        document.validate().expect("valid");
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let sizes = &mut FrameSizes::default();
        let demand = reader_demand(&document, TimeCode(0), resolution, scale, 0, sizes);
        let demand = demand.expect("the demand");
        let mut renderer = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        let supplied = SuppliedFrames::new();
        let video = Video::Supplied(&supplied);
        let layers = (renderer.decoded_layers(&document, TimeCode(0), resolution, scale, video))
            .expect("the layers");
        assert_eq!(layers.len(), 5);
        let adjustments = (layers.iter())
            .filter(|layer| layer.mode.role == LayerRole::Adjustment)
            .map(|layer| layer.frame.pixels.capacity());
        assert_eq!(adjustments.collect::<Vec<_>>(), [0, 0], "no pixel buffer");
        let mut seen = HashSet::new();
        let allocated: usize = (layers.iter().map(|layer| &layer.frame))
            .filter(|frame| seen.insert(frame.shared_buffer_id()))
            .map(CachedFrame::byte_len)
            .sum();
        assert_eq!(allocated, demand.generated, "allocated = reserved G");
        assert_eq!(demand.generated, 2 * working_bytes(resolution));
    }
}
