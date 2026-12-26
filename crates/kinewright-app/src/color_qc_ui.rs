//! CC6 §8.1: the read-only Colour QC window.
//!
//! The window measures a **cloned snapshot** of the focused project at one
//! frame. It holds no edit path, constructs no
//! [`kinewright_core::Operation`], and never marks the project dirty — the
//! same contract the M41 media cache dialog states in the same voice.
//!
//! The worker discipline is the scopes panel's, unchanged: one thread at a
//! time, latest request wins, responses filtered by a monotonic generation
//! and the exact editor context key, so a response that no longer describes
//! the live editor is dropped before it can be painted.

mod hdr;
mod hdr_ui;

pub(crate) use hdr::Source as ProofSource;

use std::{
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
};

#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use kinewright_core::{
    Analysis, ClipId, ColorQcCheck, ColorQcReport, ColorQcRequest, DeliveryEncodeDepth,
    DeliveryLane, Document, EffectId, ExportCancellation, IncidentObservation, IncidentSubject,
    InputTransformEvidence, InputTransformReport, MatteRegionDescription, MatteRegionScope,
    MediaError, NodeDomainReport, QaSeverity, TimeCode, TimelineRevision, WorkingProof,
    WorkingProofMetadata, WorkingSpace, delivery_color_for_depth, matte_coverage_statistics,
    measure_color_qc,
};

use crate::{
    app::KinewrightApp,
    color_scopes_ui::ScopeRoi,
    error_ui::{WorkerError, worker_error_observation},
    matte_overlay_ui::{AnalysisMatteProofSource, MatteProofSource, MatteTarget},
    theme::{self, color, type_size},
};

/// The standing banner. CC6 §8: every QC surface says what it does not do, in
/// the same voice `color_scopes_ui` and `media_workflow` already use.
pub(crate) const COLOR_QC_BANNER: &str =
    "Measuring never changes the project document, the grade, or the exported file.";

/// The per-node toggle's label. The cost is in the label, not in a tooltip:
/// CC6 §3.7 renders one baseline plus up to sixteen removals.
pub(crate) const PER_NODE_TOGGLE_LABEL: &str = "Per node (renders up to 17 full-resolution frames)";

/// The pre-export tag note (CC6 §3.6).
///
/// One `\`-continued literal rather than an indented multi-line string: egui
/// does not collapse whitespace, so an embedded run of spaces is drawn as a
/// gap in the middle of a sentence.
pub(crate) const PRE_EXPORT_TAG_NOTE: &str = "Nothing has been exported yet, so observed is the same materialised value as expected: this \
     check answers whether these tags would be accepted at this depth. A written file is compared \
     against its probe after an export.";

/// The editor context one full-resolution working proof describes.
///
/// The proof is a function of the project, its revision, and the frame, and of
/// nothing else a QC surface chooses: an ROI, a matte scope, and a delivery
/// lane are all measured *from* it rather than rendered into it. That is
/// exactly why one render can feed both the Colour QC window and the viewer's
/// clipping mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkingProofKey {
    pub(crate) session_id: u64,
    pub(crate) revision: u64,
    pub(crate) frame: TimeCode,
}

/// The one working proof the Colour QC window and the QC clipping mask share.
///
/// CC6 §8.1 and §8.2 measure the same `working_linear_post_composite` raster at
/// the same frame, and each worker owns its own `FrameRenderer` and decoder.
/// Without this, turning the mask on and pressing Measure stood two
/// full-resolution renderers side by side for one identical raster.
///
/// The render happens **under the lock**, deliberately: releasing it around the
/// render would let two workers miss the same key and start two renderers,
/// which is the thing this type exists to prevent. Whoever waits is a
/// background worker — never the UI thread — and it wakes with the proof it
/// would otherwise have spent a render producing. There is exactly one lock
/// site per worker and no nesting, so the two cannot deadlock each other.
///
/// One entry: a proof is a whole full-resolution `f32` raster, and the only
/// frame two surfaces ever want at once is the one under the playhead.
#[derive(Default)]
pub(crate) struct WorkingProofCache {
    entry: Mutex<Option<CachedProof>>,
}

struct CachedProof {
    key: WorkingProofKey,
    binding: Option<hdr::Source>,
    read: SharedProof,
}

#[derive(Clone)]
pub(crate) struct SharedProof {
    proof: Arc<WorkingProof>,
    domains: Option<Arc<[NodeDomainReport]>>,
    inputs: Option<Arc<InputTransformEvidence>>,
}

impl SharedProof {
    fn sdr((proof, inputs): (WorkingProof, Option<InputTransformEvidence>)) -> Self {
        Self {
            proof: Arc::new(proof),
            domains: None,
            inputs: inputs.map(Into::into),
        }
    }

    fn hdr((proof, domains): (WorkingProof, Option<Vec<NodeDomainReport>>)) -> Self {
        Self {
            proof: Arc::new(proof),
            domains: domains.map(Into::into),
            inputs: None,
        }
    }
}

impl std::fmt::Debug for WorkingProofCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("WorkingProofCache").finish()
    }
}

impl WorkingProofCache {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn cached_proof(&self) -> Option<Arc<WorkingProof>> {
        self.entry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|entry| Arc::clone(&entry.read.proof))
    }
    /// The proof for `key`, rendered by `source` only if nobody has one.
    ///
    /// # Errors
    ///
    /// Returns the source's own error when the render fails. A failure is
    /// not cached: the next caller asks again.
    pub(crate) fn proof(
        &self,
        source: &dyn ColorQcSource,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<Arc<WorkingProof>, MediaError> {
        self.measurement(source, document, key)
            .map(|read| read.proof)
    }

    fn measurement(
        &self,
        source: &dyn ColorQcSource,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<SharedProof, MediaError> {
        let binding = source.checked_binding()?;
        let read = self.read_with(key, binding, move || source.read_proof(document, key))?;
        source.checked_binding()?;
        Ok(read)
    }

    /// Drop the stored proof when it no longer describes the editor context.
    ///
    /// A full-resolution scene-linear raster is the largest thing either QC
    /// surface touches, so it is kept only for the frame under the playhead
    /// rather than until something else happens to want a different one.
    ///
    /// Called from the frame loop, so it **never waits**: a locked cache means
    /// a worker is rendering into it at this instant, and whatever it stores
    /// is tested against the live context on the next frame anyway. Blocking
    /// here would stall the UI thread for a whole render.
    pub(crate) fn retain_context(&self, live: WorkingProofKey) {
        let mut entry = match self.entry.try_lock() {
            Ok(entry) => entry,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if entry.as_ref().is_some_and(|stored| stored.key != live) {
            *entry = None;
        }
    }

    /// The proof for `key`, rendered by `render` only if nobody has one.
    #[cfg(test)]
    fn proof_with(
        &self,
        key: WorkingProofKey,
        binding: Option<&hdr::Source>,
        render: impl FnOnce() -> Result<WorkingProof, MediaError>,
    ) -> Result<Arc<WorkingProof>, MediaError> {
        self.read_with(key, binding, || {
            render().map(|proof| SharedProof::sdr((proof, None)))
        })
        .map(|read| read.proof)
    }

    fn read_with(
        &self,
        key: WorkingProofKey,
        binding: Option<&hdr::Source>,
        render: impl FnOnce() -> Result<SharedProof, MediaError>,
    ) -> Result<SharedProof, MediaError> {
        let mut entry = self.entry.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stored) = entry.as_ref()
            && stored.key == key
            && stored.binding.as_ref() == binding
        {
            return Ok(stored.read.clone());
        }
        let read = render()?;
        *entry = Some(CachedProof {
            key,
            binding: binding.cloned(),
            read: read.clone(),
        });
        Ok(read)
    }
}

/// The blocking work one colour QC measurement performs.
///
/// Naming it as a trait keeps the panel testable without an `Analysis`
/// backend, exactly as CC5's `MatteProofSource` does for the matte view: a
/// test can supply a source that blocks on command, counts the renders that
/// actually started, and records every call it was asked for.
pub(crate) trait ColorQcSource: Send + Sync + 'static {
    fn checked_binding(&self) -> Result<Option<&ProofSource>, MediaError> {
        Ok(None)
    }

    /// Render the full-resolution scene-linear working proof (CC6 §2.2).
    ///
    /// This **renders**; it never consults [`WorkingProofCache`]. Sharing is
    /// the cache's job and the cache calls this method under its own lock, so
    /// a source that reached back into it would deadlock.
    fn working_proof(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<WorkingProof, MediaError>;

    fn read_proof(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<SharedProof, MediaError> {
        self.working_proof(document, key)
            .map(|proof| SharedProof::sdr((proof, None)))
    }

    /// The report, its per-node attribution, and the provenance of the render
    /// they were both measured on (CC6 §3.7).
    ///
    /// One call rather than two, because the baseline render is shared:
    /// measuring the report separately and then asking for the attribution
    /// rendered this frame twice — eighteen full-resolution renders for
    /// sixteen candidates. The returned metadata therefore describes the very
    /// render the report was measured on, never a second opinion.
    fn measure_with_nodes(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
        request: &ColorQcRequest,
    ) -> Result<(ColorQcReport, WorkingProofMetadata), MediaError>;
}

/// The production source: the live analysis backend.
pub(crate) struct AnalysisColorQcSource {
    binding: ProofSource,
    analysis: Arc<dyn Analysis>,
    cache: Arc<WorkingProofCache>,
}

impl AnalysisColorQcSource {
    pub(crate) fn for_session(
        session: &crate::project::ProjectSession,
        cache: Arc<WorkingProofCache>,
    ) -> Self {
        Self {
            binding: ProofSource::for_session(session),
            analysis: session.analysis(),
            cache,
        }
    }
}

impl ColorQcSource for AnalysisColorQcSource {
    fn checked_binding(&self) -> Result<Option<&ProofSource>, MediaError> {
        self.binding.check(self.analysis.as_ref())?;
        Ok(Some(&self.binding))
    }

    fn working_proof(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<WorkingProof, MediaError> {
        self.analysis
            .working_proof_for_document(document, key.frame)
    }

    fn read_proof(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
    ) -> Result<SharedProof, MediaError> {
        if document.color_context.management.working_reference.space
            == kinewright_core::WorkingSpace::Hdr2020
        {
            self.analysis
                .working_proof_with_domains_for_document(document, key.frame)
                .map(SharedProof::hdr)
        } else {
            self.analysis
                .working_proof_with_inputs_for_document(document, key.frame)
                .map(SharedProof::sdr)
        }
    }

    fn measure_with_nodes(
        &self,
        document: Arc<Document>,
        key: WorkingProofKey,
        request: &ColorQcRequest,
    ) -> Result<(ColorQcReport, WorkingProofMetadata), MediaError> {
        let analysis = BaselineProofAnalysis {
            binding: self.checked_binding()?.cloned(),
            inner: Arc::clone(&self.analysis),
            cache: Arc::clone(&self.cache),
            document: Arc::clone(&document),
            key,
            baseline: Mutex::new(None),
        };
        let report = kinewright_core::nodes::measure_color_qc_with_nodes(
            &analysis, &document, key.frame, request,
        )?;
        self.checked_binding()?;
        let metadata = analysis
            .baseline_metadata()
            .ok_or_else(missing_baseline_refusal)?;
        Ok((report, metadata))
    }
}

/// d18: the per-node pass finished without rendering a baseline — the
/// measurement's required input does not exist. The nearest typed neighbor
/// is the missing-proof refusal, with the original sentence surviving
/// verbatim in `observed`, so the approximation costs nothing on the card
/// and gains a typed code, a policy row, and an allowlisted session.
///
/// Defensive: `BaselineProofAnalysis` records provenance on every
/// successful proof, so a successful pass always has one — but the arm
/// must refuse *something* typed, and this is the honest something.
fn missing_baseline_refusal() -> MediaError {
    MediaError::ColorQc(kinewright_core::ColorQcError::ProxyProofRefused {
        observed: "the per-node pass finished without rendering a baseline working proof"
            .to_owned(),
        allowed: "a rendered baseline working proof",
    })
}

/// An [`Analysis`] that shares the **baseline** working proof with the rest of
/// the app and remembers the provenance of the one it served.
///
/// CC6 §3.7 renders one baseline plus up to sixteen scratch removals through
/// this backend. Only the baseline describes the project as it stands, so only
/// the baseline may be served from — or stored into — the shared cache. The
/// test is `Arc::ptr_eq` against the document this proxy was built for, which
/// cannot produce a false positive: `measure_node_contributions` allocates a
/// fresh `Arc` for every removal. A false negative would cost one render and
/// nothing else.
///
/// Every other method forwards, unexamined and unchanged.
struct BaselineProofAnalysis {
    binding: Option<ProofSource>,
    inner: Arc<dyn Analysis>,
    cache: Arc<WorkingProofCache>,
    document: Arc<Document>,
    key: WorkingProofKey,
    baseline: Mutex<Option<WorkingProofMetadata>>,
}

impl BaselineProofAnalysis {
    /// The provenance of the baseline proof, or `None` if none was rendered.
    fn baseline_metadata(&self) -> Option<WorkingProofMetadata> {
        self.baseline
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Analysis for BaselineProofAnalysis {
    fn working_proof_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
    ) -> Result<WorkingProof, MediaError> {
        if at == self.key.frame && Arc::ptr_eq(&document, &self.document) {
            return self
                .working_proof_with_inputs_for_document(document, at)
                .map(|(proof, _)| proof);
        }
        self.inner.working_proof_for_document(document, at)
    }

    fn working_proof_with_inputs_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
    ) -> Result<(WorkingProof, Option<InputTransformEvidence>), MediaError> {
        if at != self.key.frame || !Arc::ptr_eq(&document, &self.document) {
            return self
                .inner
                .working_proof_with_inputs_for_document(document, at);
        }
        let shared = self.cache.read_with(self.key, self.binding.as_ref(), || {
            self.inner
                .working_proof_with_inputs_for_document(document, at)
                .map(SharedProof::sdr)
        })?;
        let mut baseline = self.baseline.lock().unwrap_or_else(PoisonError::into_inner);
        *baseline = Some(shared.proof.metadata.clone());
        Ok(((*shared.proof).clone(), shared.inputs.as_deref().cloned()))
    }

    fn probe(&self, path: &std::path::Path) -> Result<kinewright_core::MediaAsset, MediaError> {
        self.inner.probe(path)
    }

    fn probe_observed(
        &self,
        path: &std::path::Path,
        observer: &dyn kinewright_core::ProbeObserver,
    ) -> Result<kinewright_core::MediaAsset, MediaError> {
        self.inner.probe_observed(path, observer)
    }

    fn media_availability(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> kinewright_core::MediaAvailabilityStatus {
        self.inner.media_availability(asset)
    }

    fn thumbnail_at(
        &self,
        at: TimeCode,
        max_width: u32,
    ) -> Result<kinewright_core::RgbaImage, MediaError> {
        self.inner.thumbnail_at(at, max_width)
    }

    fn thumbnail_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
        max_width: u32,
    ) -> Result<kinewright_core::RgbaImage, MediaError> {
        self.inner.thumbnail_for_document(document, at, max_width)
    }

    fn monitor_proof_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
    ) -> Result<kinewright_core::MonitorProof, MediaError> {
        self.inner.monitor_proof_for_document(document, at)
    }

    fn matte_proof_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<kinewright_core::MatteProof, MediaError> {
        self.inner
            .matte_proof_for_document(document, at, clip, effect)
    }

    fn verify_delivery_output(
        &self,
        document: Arc<Document>,
        path: &std::path::Path,
        settings: &kinewright_core::ExportSettings,
        request: kinewright_core::DeliveryVerificationRequest,
    ) -> Result<kinewright_core::DeliveryVerification, MediaError> {
        self.inner
            .verify_delivery_output(document, path, settings, request)
    }

    fn request_transcription(&self, asset: kinewright_core::MediaAsset) {
        self.inner.request_transcription(asset);
    }

    fn request_transcription_with_language(
        &self,
        asset: kinewright_core::MediaAsset,
        language: Option<&str>,
    ) {
        self.inner
            .request_transcription_with_language(asset, language);
    }

    fn transcript_status(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> kinewright_core::TranscriptStatus {
        self.inner.transcript_status(asset)
    }

    fn timeline_transcript(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
    ) -> Result<Vec<kinewright_core::TimelineTranscriptWord>, MediaError> {
        self.inner.timeline_transcript(document, range)
    }

    fn request_silence_detection(&self, asset: kinewright_core::MediaAsset) {
        self.inner.request_silence_detection(asset);
    }

    fn silence_status(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> kinewright_core::SilenceStatus {
        self.inner.silence_status(asset)
    }

    fn timeline_silences(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
        minimum_source_frames: TimeCode,
    ) -> Result<Vec<kinewright_core::TimelineSilenceSpan>, MediaError> {
        self.inner
            .timeline_silences(document, range, minimum_source_frames)
    }

    fn request_scene_detection(&self, asset: kinewright_core::MediaAsset) {
        self.inner.request_scene_detection(asset);
    }

    fn scene_status(&self, asset: &kinewright_core::MediaAsset) -> kinewright_core::SceneStatus {
        self.inner.scene_status(asset)
    }

    fn timeline_scene_changes(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
        minimum_confidence_basis_points: u16,
    ) -> Result<Vec<kinewright_core::TimelineSceneChange>, MediaError> {
        self.inner
            .timeline_scene_changes(document, range, minimum_confidence_basis_points)
    }

    fn asset_loudness(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> Result<kinewright_core::AudioLoudness, MediaError> {
        self.inner.asset_loudness(asset)
    }

    fn timeline_loudness(
        &self,
        document: &Document,
    ) -> Result<kinewright_core::AudioLoudness, MediaError> {
        self.inner.timeline_loudness(document)
    }

    /// AU1 §6.1: measurement forwards like every other read-only method; this
    /// proxy only shares the colour working proof.
    fn mix_levels(
        &self,
        document: &Document,
        request: &kinewright_core::MixLevelRequest,
    ) -> Result<kinewright_core::MixLevelReport, MediaError> {
        self.inner.mix_levels(document, request)
    }

    /// AU2 §5.9: the spectrum measurement forwards exactly as `mix_levels`
    /// does. Without this arm the proxy would answer `NotImplemented` while
    /// the engine behind it can measure, which is the one way this wrapper can
    /// change an answer rather than only sharing a working proof.
    fn mix_spectrum(
        &self,
        document: &Document,
        request: &kinewright_core::MixSpectrumRequest,
    ) -> Result<kinewright_core::MixSpectrumReport, MediaError> {
        self.inner.mix_spectrum(document, request)
    }

    /// AU3 §4.3: the audio QC measurement forwards exactly as `mix_spectrum`
    /// does. Without this arm the proxy would answer `NotImplemented` while
    /// the engine behind it can measure, which is the one way this wrapper can
    /// change an answer rather than only sharing a working proof.
    fn audio_qc(
        &self,
        document: &Document,
        request: &kinewright_core::AudioQcRequest,
    ) -> Result<kinewright_core::AudioQcReport, MediaError> {
        self.inner.audio_qc(document, request)
    }

    /// AU5 §4.5 rule 86: the learned noise profile forwards exactly as
    /// `audio_qc` does. Without this arm the proxy would answer
    /// `NotImplemented` while the engine behind it can measure, which is the
    /// one way this wrapper can change an answer rather than only sharing a
    /// working proof.
    fn mix_noise_profile(
        &self,
        document: &Document,
        request: &kinewright_core::MixNoiseProfileRequest,
    ) -> Result<kinewright_core::NoiseProfileReport, MediaError> {
        self.inner.mix_noise_profile(document, request)
    }

    /// AU5 §4.5 rule 86: the short-window RMS levels forward exactly as
    /// `audio_qc` does. Without this arm the proxy would answer
    /// `NotImplemented` while the engine behind it can measure, which is the
    /// one way this wrapper can change an answer rather than only sharing a
    /// working proof.
    fn mix_window_levels(
        &self,
        document: &Document,
        request: &kinewright_core::MixWindowRequest,
    ) -> Result<kinewright_core::MixWindowLevelReport, MediaError> {
        self.inner.mix_window_levels(document, request)
    }

    /// AU5 §4.5 rule 86: the repair measurement forwards exactly as
    /// `audio_qc` does. Without this arm the proxy would answer
    /// `NotImplemented` while the engine behind it can measure, which is the
    /// one way this wrapper can change an answer rather than only sharing a
    /// working proof.
    fn audio_repair(
        &self,
        document: &Document,
        request: &kinewright_core::AudioRepairRequest,
    ) -> Result<kinewright_core::AudioRepairReport, MediaError> {
        self.inner.audio_repair(document, request)
    }

    /// AU3 §4.3: the delivery audio verification forwards for the same reason
    /// `audio_qc` does. The export worker measures the written file through
    /// whatever `Analysis` the app holds, and that is this proxy whenever a
    /// working proof is being shared.
    fn verify_delivery_audio(
        &self,
        path: &std::path::Path,
        target: Option<kinewright_core::LoudnessTarget>,
    ) -> Result<kinewright_core::DeliveryAudioVerification, MediaError> {
        self.inner.verify_delivery_audio(path, target)
    }

    fn request_beat_detection(&self, asset: kinewright_core::MediaAsset) {
        self.inner.request_beat_detection(asset);
    }

    fn beat_status(&self, asset: &kinewright_core::MediaAsset) -> kinewright_core::BeatStatus {
        self.inner.beat_status(asset)
    }

    fn timeline_beats(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
        minimum_strength_basis_points: u16,
    ) -> Result<Vec<kinewright_core::TimelineBeat>, MediaError> {
        self.inner
            .timeline_beats(document, range, minimum_strength_basis_points)
    }

    fn cancel_analysis(
        &self,
        asset: &kinewright_core::MediaAsset,
        kind: kinewright_core::AnalysisKind,
    ) -> bool {
        self.inner.cancel_analysis(asset, kind)
    }

    fn request_waveform(
        &self,
        asset: kinewright_core::MediaAsset,
        request_generation: u64,
    ) -> bool {
        self.inner.request_waveform(asset, request_generation)
    }

    fn request_thumbnail(
        &self,
        asset: kinewright_core::MediaAsset,
        source_at: TimeCode,
        max_width: u32,
        request_generation: u64,
    ) -> bool {
        self.inner
            .request_thumbnail(asset, source_at, max_width, request_generation)
    }

    fn visual_asset_results(
        &self,
    ) -> crossbeam_channel::Receiver<kinewright_core::VisualAssetResult> {
        self.inner.visual_asset_results()
    }

    fn cache_inventory(&self) -> kinewright_core::MediaCacheInventory {
        self.inner.cache_inventory()
    }

    fn clear_cache(
        &self,
        family: kinewright_core::MediaCacheFamily,
    ) -> Result<kinewright_core::MediaCacheClearResult, MediaError> {
        self.inner.clear_cache(family)
    }
}

/// The editor context one measurement describes.
///
/// Independent of the `Document` pointer so a stale response can be rejected
/// without holding the snapshot it was measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColorQcKey {
    pub(crate) session_id: u64,
    pub(crate) revision: u64,
    pub(crate) frame: TimeCode,
    /// `None` measures the whole raster. A region is something the user
    /// named; the absence of one is a fact the report has to keep.
    pub(crate) roi: Option<ScopeRoi>,
    pub(crate) matte: Option<MatteTarget>,
    pub(crate) per_node: bool,
    pub(crate) depth: DeliveryEncodeDepth,
    lane: Option<DeliveryLane>,
}

impl ColorQcKey {
    /// The render this measurement needs, shorn of everything measured *from*
    /// that render rather than into it.
    pub(crate) const fn proof_key(self) -> WorkingProofKey {
        WorkingProofKey {
            session_id: self.session_id,
            revision: self.revision,
            frame: self.frame,
        }
    }
}

/// One accepted measurement and the provenance of the proof it was taken on.
#[derive(Debug, Clone)]
pub(crate) struct ColorQcMeasurement {
    pub(crate) key: ColorQcKey,
    pub(crate) report: ColorQcReport,
    pub(crate) metadata: WorkingProofMetadata,
}

enum Measurement {
    Sdr(Box<ColorQcMeasurement>),
    Hdr(Box<hdr::Measurement>),
}

type MeasurementResult = Result<Measurement, WorkerError>;

struct ColorQcResponse {
    generation: u64,
    key: ColorQcKey,
    result: MeasurementResult,
}

/// Site 2's note (`IN2B` §7 rule 1): the QC drain's `WorkerError` over
/// the document-wide subject. Pure: the drain calls it once per
/// delivered `Err`, never for `Ok`, never from a render body.
pub(crate) fn qc_panel_observation(
    error: &WorkerError,
    revision: TimelineRevision,
) -> Option<IncidentObservation> {
    worker_error_observation(error, IncidentSubject::Project, "QC: ", revision)
}

/// A request the window accepted while a worker was still rendering.
struct QueuedMeasurement {
    generation: u64,
    key: ColorQcKey,
    run: Box<dyn FnOnce(&ExportCancellation) -> MeasurementResult + Send>,
}

struct ActiveWorker {
    cancelled: ExportCancellation,
    handle: crate::joined_thread::JoinedThread<()>,
}

impl ActiveWorker {
    fn retire(&self) {
        self.cancelled.cancel();
    }

    fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }
}

/// Resolves every live worker exactly once: with its report, or with an error
/// if the thread unwinds before it delivers one.
struct WorkerCompletion {
    generation: u64,
    key: ColorQcKey,
    response_tx: mpsc::Sender<ColorQcResponse>,
    cancelled: ExportCancellation,
    delivered: bool,
}

impl WorkerCompletion {
    fn is_retired(&self) -> bool {
        self.cancelled.is_cancelled()
    }

    fn deliver(&mut self, result: MeasurementResult) {
        if self.delivered {
            return;
        }
        self.delivered = true;
        if self.is_retired() {
            return;
        }
        let _ = self.response_tx.send(ColorQcResponse {
            generation: self.generation,
            key: self.key,
            result,
        });
    }
}

impl Drop for WorkerCompletion {
    fn drop(&mut self) {
        self.deliver(Err(WorkerError::Untyped(
            "the colour QC worker stopped before it delivered a measurement".to_owned(),
        )));
    }
}

/// Every piece of ephemeral Colour QC state.
///
/// Nothing here is part of the project document, and no method on this type
/// emits a Core operation — the type has no way to reach one.
pub(crate) struct ColorQcState {
    pub(crate) open: bool,
    /// CC6 §3.7 is off by default: it is the only part of the window that
    /// costs seventeen full-resolution renders.
    per_node: bool,
    /// The delivery lane the tag check and the `Y'CbCr` reference use.
    depth: DeliveryEncodeDepth,
    /// The editor context the live measurement must describe: project,
    /// revision, playhead. Deliberately *not* the whole request key — the ROI
    /// and the lane are choices the next measurement makes, not facts about
    /// the editor that can go stale underneath one.
    current_context: Option<(u64, u64, TimeCode)>,
    current: Option<Measurement>,
    hdr_delivery: Option<hdr::Delivery>,
    proof_request: Option<(hdr::Source, ColorQcKey)>,
    pending: Option<(u64, ColorQcKey)>,
    active: Option<ActiveWorker>,
    queued: Option<QueuedMeasurement>,
    generation: u64,
    response_tx: mpsc::Sender<ColorQcResponse>,
    response_rx: mpsc::Receiver<ColorQcResponse>,
    error: Option<WorkerError>,
    #[cfg(test)]
    spawned_workers: u64,
}

impl std::fmt::Debug for ColorQcState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ColorQcState")
            .field("open", &self.open)
            .field("per_node", &self.per_node)
            .field("depth", &self.depth)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Default for ColorQcState {
    fn default() -> Self {
        let (response_tx, response_rx) = mpsc::channel();
        Self {
            open: false,
            per_node: false,
            depth: DeliveryEncodeDepth::Eight,
            current_context: None,
            current: None,
            hdr_delivery: None,
            proof_request: None,
            pending: None,
            active: None,
            queued: None,
            generation: 0,
            response_tx,
            response_rx,
            error: None,
            #[cfg(test)]
            spawned_workers: 0,
        }
    }
}

impl ColorQcState {
    #[must_use]
    pub(crate) const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[must_use]
    pub(crate) const fn per_node(&self) -> bool {
        self.per_node
    }

    /// Turning the toggle on or off changes what a measurement means, so the
    /// current one is retired rather than relabelled.
    pub(crate) fn set_per_node(&mut self, enabled: bool) {
        if self.per_node == enabled {
            return;
        }
        self.per_node = enabled;
        self.invalidate();
    }

    #[must_use]
    pub(crate) const fn depth(&self) -> DeliveryEncodeDepth {
        self.depth
    }

    /// The delivery lane the pre-export tag check materialises against.
    pub(crate) fn set_depth(&mut self, depth: DeliveryEncodeDepth) {
        if self.depth == depth {
            return;
        }
        self.depth = depth;
        self.invalidate();
    }

    #[must_use]
    pub(crate) const fn current(&self) -> Option<&ColorQcMeasurement> {
        match &self.current {
            Some(Measurement::Sdr(measurement)) => Some(measurement),
            _ => None,
        }
    }

    fn current_hdr(&self) -> Option<&hdr::Measurement> {
        match &self.current {
            Some(Measurement::Hdr(measurement)) => Some(measurement),
            _ => None,
        }
    }

    pub(crate) fn hdr_settings(&self) -> (DeliveryLane, DeliveryEncodeDepth) {
        self.hdr_choice().settings()
    }

    fn hdr_choice(&self) -> hdr::Delivery {
        self.hdr_delivery.unwrap_or(hdr::Delivery::Sdr(self.depth))
    }

    fn select_hdr(&mut self, choice: hdr::Delivery) {
        if self.hdr_choice() != choice {
            self.hdr_delivery = Some(choice);
            self.invalidate();
        }
    }

    #[must_use]
    pub(crate) fn error(&self) -> Option<&WorkerError> {
        self.error.as_ref()
    }

    /// The last report's per-node contributions, for the inspector's node
    /// header line (CC6 §8.3).
    #[must_use]
    pub(crate) fn node_clipping(&self) -> ColorQcNodeClipping {
        ColorQcNodeClipping::from_measurement(self.current())
    }

    /// Observe the editor context every frame, exactly as the scopes panel
    /// does: a project switch, a revision change, or a playhead move retires
    /// the current measurement rather than letting it describe a frame nobody
    /// is looking at.
    pub(crate) fn observe_context(&mut self, session_id: u64, revision: u64, frame: TimeCode) {
        let context = (session_id, revision, frame);
        if self
            .current_context
            .is_some_and(|prior| prior.0 != session_id)
        {
            self.hdr_delivery = None;
        }
        if self
            .current_context
            .is_some_and(|previous| previous != context)
        {
            self.invalidate();
        }
        self.current_context = Some(context);
    }

    /// The editor context a response has to still describe to be accepted.
    const fn context_of(key: ColorQcKey) -> (u64, u64, TimeCode) {
        (key.session_id, key.revision, key.frame)
    }

    /// Accept one bounded measurement request from the live backend.
    fn request_measurement(
        &mut self,
        source: AnalysisColorQcSource,
        document: Arc<Document>,
        key: ColorQcKey,
        request: ColorQcRequest,
    ) {
        let cache = Arc::clone(&source.cache);
        let binding = source.binding.clone();
        let matte_source: Option<Arc<dyn MatteProofSource>> = key
            .matte
            .map(|_| Arc::new(AnalysisMatteProofSource(Arc::clone(&source.analysis))) as Arc<_>);
        self.request_measurement_from(
            Arc::new(source),
            cache,
            matte_source,
            document,
            key,
            request,
        );
        self.proof_request = Some((binding, key));
    }

    /// Latest-request-wins single flight.
    ///
    /// A request that arrives while a worker is still rendering does **not**
    /// start a second one: the cancel flag cannot interrupt a render already
    /// in progress, so spawning per request would stack concurrent
    /// `FrameRenderer`s, each holding its own cache budget. The newest request
    /// parks in `queued` and starts once the running worker finishes.
    pub(crate) fn request_measurement_from(
        &mut self,
        source: Arc<dyn ColorQcSource>,
        cache: Arc<WorkingProofCache>,
        matte_source: Option<Arc<dyn MatteProofSource>>,
        document: Arc<Document>,
        key: ColorQcKey,
        request: ColorQcRequest,
    ) {
        self.proof_request = None;
        self.enqueue(key, move |_| {
            measure_on_worker(
                source.as_ref(),
                cache.as_ref(),
                matte_source.as_deref(),
                document,
                key,
                request,
            )
            .map(Measurement::Sdr)
        });
    }

    fn enqueue(
        &mut self,
        key: ColorQcKey,
        run: impl FnOnce(&ExportCancellation) -> MeasurementResult + Send + 'static,
    ) {
        self.current_context = Some(Self::context_of(key));
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.pending = Some((generation, key));
        self.current = None;
        self.error = None;
        let measurement = QueuedMeasurement {
            generation,
            key,
            run: Box::new(run),
        };
        if self
            .active
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            if let Some(worker) = self.active.as_ref() {
                worker.retire();
            }
            self.queued = Some(measurement);
            return;
        }
        self.queued = None;
        self.reap_finished_worker();
        self.spawn(measurement);
    }

    fn spawn(&mut self, measurement: QueuedMeasurement) {
        let QueuedMeasurement {
            generation,
            key,
            run,
        } = measurement;
        let cancelled = ExportCancellation::default();
        let worker_cancelled = cancelled.clone();
        let response_tx = self.response_tx.clone();
        let spawn_result = thread::Builder::new()
            .name("kinewright-color-qc".to_owned())
            .spawn(move || {
                let mut completion = WorkerCompletion {
                    generation,
                    key,
                    response_tx,
                    cancelled: worker_cancelled,
                    delivered: false,
                };
                if completion.is_retired() {
                    completion.delivered = true;
                    return;
                }
                completion.deliver(run(&completion.cancelled));
            });
        let Ok(handle) = spawn_result else {
            self.pending = None;
            self.active = None;
            self.error = Some(WorkerError::Untyped(
                "Could not start the colour QC worker".to_owned(),
            ));
            return;
        };
        #[cfg(test)]
        {
            self.spawned_workers += 1;
        }
        self.active = Some(ActiveWorker {
            cancelled,
            handle: crate::joined_thread::JoinedThread::new(handle),
        });
    }

    fn reap_finished_worker(&mut self) {
        if self.active.as_ref().is_some_and(ActiveWorker::is_finished)
            && let Some(worker) = self.active.take()
        {
            let _ = worker.handle.join();
        }
    }

    /// Drain worker responses, accepting only the live generation and key.
    /// This is also where a parked request starts.
    /// Drain all worker responses, accepting only the still-live
    /// generation. Returns the site-2 note for a delivered `Err` (`IN2B`
    /// §7 rule 3): one delivery is one note, idle polls return `None`,
    /// and the caller queues. Single-flight, so at most one delivery
    /// lands per call.
    pub(crate) fn poll(&mut self, revision: TimelineRevision) -> Option<IncidentObservation> {
        // Revocation also applies to queued results and the Inspector's node
        // indicators while the QC window is closed. No owner call on paint.
        if self
            .proof_request
            .as_ref()
            .is_some_and(|(binding, _)| !binding.available())
        {
            self.invalidate();
        }
        let mut noted = None;
        while let Ok(response) = self.response_rx.try_recv() {
            if self.pending != Some((response.generation, response.key))
                || self.current_context != Some(Self::context_of(response.key))
            {
                continue;
            }
            self.pending = None;
            match response.result {
                Ok(measurement) => {
                    self.current = Some(measurement);
                    self.error = None;
                }
                Err(error) => {
                    self.current = None;
                    noted = qc_panel_observation(&error, revision);
                    self.error = Some(error);
                }
            }
        }
        self.reap_finished_worker();
        if self.active.is_none()
            && let Some(measurement) = self.queued.take()
        {
            self.spawn(measurement);
        }
        noted
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(worker) = self.active.as_ref() {
            worker.retire();
        }
        self.queued = None;
        self.pending = None;
        self.current = None;
        self.proof_request = None;
        self.error = None;
    }

    #[cfg(test)]
    const fn spawned_workers(&self) -> u64 {
        self.spawned_workers
    }
}

/// The whole worker body: one working proof, one pure measurement, and — only
/// when the toggle asked for it — the per-node attribution.
///
/// **One render feeds one report.** With the per-node toggle on, the whole
/// measurement is [`ColorQcSource::measure_with_nodes`]: the report, its
/// attribution, and the provenance line all come from the baseline render CC6
/// §3.7 performs, so sixteen candidates cost seventeen renders and not
/// eighteen. With it off, the proof comes from the shared
/// [`WorkingProofCache`], so the viewer's clipping mask and this window share
/// one render of the same frame.
///
/// Pure with respect to the document: [`measure_color_qc`] performs no I/O and
/// constructs no `Operation`, and the per-node pass mutates a clone inside
/// core (CC6 §3.7). Nothing here can reach the live document.
fn measure_on_worker(
    source: &dyn ColorQcSource,
    cache: &WorkingProofCache,
    matte_source: Option<&dyn MatteProofSource>,
    document: Arc<Document>,
    key: ColorQcKey,
    mut request: ColorQcRequest,
) -> Result<Box<ColorQcMeasurement>, WorkerError> {
    if let (Some(target), Some(matte_source)) = (key.matte, matte_source) {
        let coverage = matte_source
            .matte_proof(Arc::clone(&document), key.frame, target.clip, target.effect)
            .map_err(WorkerError::from)?;
        let statistics = matte_coverage_statistics(&coverage)
            .map_err(|error| WorkerError::Media(error.into()))?;
        request.matte_region = Some(MatteRegionScope {
            description: MatteRegionDescription::new(
                target.clip,
                target.effect,
                statistics.covered_pixel_count,
            ),
            coverage,
        });
    }
    let proof_key = key.proof_key();
    let (report, metadata) = if key.per_node {
        source
            .measure_with_nodes(document, proof_key, &request)
            .map_err(WorkerError::from)?
    } else {
        let SharedProof { proof, inputs, .. } = cache
            .measurement(source, document, proof_key)
            .map_err(WorkerError::from)?;
        let mut report =
            measure_color_qc(&proof, &request).map_err(|error| WorkerError::Media(error.into()))?;
        (report.input_transforms, report.input_transforms_truncated) =
            inputs.as_deref().cloned().unwrap_or_default().into_parts();
        (report, proof.metadata.clone())
    };
    Ok(Box::new(ColorQcMeasurement {
        key,
        report,
        metadata,
    }))
}

/// The last report's per-node clipping, keyed by `(ClipId, EffectId)`.
///
/// Cloned out of the report rather than borrowed, so the inspector can render
/// it without holding a borrow of the app across a frame that also submits
/// edits. Empty when there is no report or the report carries no attribution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ColorQcNodeClipping {
    frame: i64,
    entries: Vec<(ClipId, EffectId, i32, i32)>,
}

impl ColorQcNodeClipping {
    /// A snapshot with the entries a test needs.
    ///
    /// Test support: production builds this from a `ColorQcReport`, which the
    /// inspector has no way — and no reason — to construct.
    #[cfg(test)]
    pub(crate) fn from_entries(frame: i64, entries: Vec<(ClipId, EffectId, i32, i32)>) -> Self {
        Self { frame, entries }
    }

    fn from_measurement(measurement: Option<&ColorQcMeasurement>) -> Self {
        let Some(measurement) = measurement else {
            return Self::default();
        };
        let Some(nodes) = measurement.report.nodes.as_ref() else {
            return Self::default();
        };
        Self {
            frame: measurement.report.project_frame,
            entries: nodes
                .nodes
                .iter()
                .map(|node| {
                    (
                        node.clip,
                        node.effect,
                        node.range_basis_points_delta,
                        node.gamut_basis_points_delta,
                    )
                })
                .collect(),
        }
    }

    /// The muted line one colour node's header shows, or `None`.
    ///
    /// Absent when there is no report, when the node is not in it, or when
    /// both deltas are `<= 0` (CC6 §8.3): a node that removed no clipping has
    /// nothing to report, and a negative delta means removing it made things
    /// worse, which is not a contribution.
    ///
    /// The frame is printed so a stale reading is visible rather than
    /// misleading: this is a report of the last measurement, never a live
    /// computation.
    #[must_use]
    pub(crate) fn line_for(&self, clip: ClipId, effect: EffectId) -> Option<String> {
        let (_, _, range, gamut) = self
            .entries
            .iter()
            .find(|(node_clip, node_effect, _, _)| *node_clip == clip && *node_effect == effect)?;
        if *range <= 0 && *gamut <= 0 {
            return None;
        }
        Some(format!(
            "Clipping contribution: {range:+} bp range · {gamut:+} bp gamut (frame {})",
            self.frame
        ))
    }
}

/// The `QaSeverity` colours the branch QA card already uses (`chat_ui.rs`).
#[must_use]
pub(crate) const fn severity_color(severity: QaSeverity) -> egui::Color32 {
    match severity {
        QaSeverity::Error => color::STATUS_DANGER,
        QaSeverity::Warning => color::STATUS_WARNING,
        QaSeverity::Info => color::TEXT_MUTED,
    }
}

/// Render a millionths integer as a signed decimal, without inventing a float.
#[must_use]
fn millionths(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    format!(
        "{sign}{}.{:06}",
        magnitude / 1_000_000,
        magnitude % 1_000_000
    )
}

/// Render a centidegree integer as degrees.
#[must_use]
fn centidegrees(value: i32) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    format!("{sign}{}.{:02}°", magnitude / 100, magnitude % 100)
}

impl KinewrightApp {
    /// The region a skin measurement would be scoped to, if any (CC6 §3.5).
    ///
    /// Skin is a diagnostic of a region the user named. The scopes panel's ROI
    /// and the inspector's expanded matte section are the two regions the app
    /// already has; with neither, the section says so instead of measuring the
    /// whole frame and calling the answer "skin".
    fn color_qc_region(&self) -> (Option<ScopeRoi>, Option<MatteTarget>) {
        let roi = self.color_scopes.roi;
        let roi = (roi != ScopeRoi::full_frame()).then_some(roi);
        (roi, self.matte_overlay.colour_target())
    }

    /// CC6 §8.1: the read-only Colour QC window.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn show_color_qc_window(&mut self, ctx: &egui::Context) {
        // Studio can replace the whole viewer without changing the manual frame key.
        let frozen = self.focused().studio.selection.is_some();
        if frozen {
            self.color_qc.invalidate();
            self.qc_mask.invalidate();
        }
        let source = ProofSource::for_session(self.focused());
        if self
            .color_qc
            .proof_request
            .as_ref()
            .is_some_and(|(bound, _)| *bound != source || !source.available())
        {
            self.color_qc.invalidate();
        }
        if !self.color_qc.open {
            return;
        }
        let session_id = self.focused().screen_id();
        let revision = self.focused().revision.0;
        let frame = self.focused().position;
        self.color_qc.observe_context(session_id, revision, frame);
        if self
            .focused()
            .view()
            .color_context
            .management
            .working_reference
            .space
            == WorkingSpace::Hdr2020
        {
            self.show_hdr_qc(ctx);
            return;
        }
        self.color_qc.hdr_delivery = None;
        let (roi, matte) = self.color_qc_region();
        if self
            .color_qc
            .proof_request
            .as_ref()
            .is_some_and(|(_, key)| key.lane.is_some() || (key.roi, key.matte) != (roi, matte))
        {
            self.color_qc.invalidate();
        }
        let mut open = self.color_qc.open;
        let mut measure = false;
        let mut per_node = self.color_qc.per_node();
        let mut depth = self.color_qc.depth();
        let measurement = self.color_qc.current().cloned();
        let pending = self.color_qc.is_pending();
        let error = self.color_qc.error().map(ToString::to_string);
        egui::Window::new("Colour QC")
            .open(&mut open)
            .default_width(560.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.label(theme::caps_label("COLOUR QC", color::TEXT_MUTED));
                ui.colored_label(color::TEXT_MUTED, COLOR_QC_BANNER);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color::TEXT_MUTED, "Stage:");
                    ui.monospace(kinewright_core::WORKING_PROOF_STAGE);
                    ui.colored_label(color::TEXT_MUTED, format!("· frame {frame}"));
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !frozen && !pending && source.available(),
                            egui::Button::new("Measure current frame"),
                        )
                        .clicked()
                    {
                        measure = true;
                    }
                    if pending {
                        ui.colored_label(
                            color::STATUS_WARNING,
                            "Rendering full-resolution working proof…",
                        );
                    } else if let Some(error) = &error {
                        ui.colored_label(
                            color::STATUS_DANGER,
                            format!("Colour QC unavailable: {error}"),
                        );
                    } else if measurement.is_none() {
                        ui.colored_label(color::TEXT_MUTED, "No frame measured");
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color::TEXT_MUTED, "Delivery lane");
                    for lane in DeliveryEncodeDepth::ALL {
                        ui.radio_value(&mut depth, lane, delivery_depth_label(lane));
                    }
                });
                ui.checkbox(&mut per_node, PER_NODE_TOGGLE_LABEL)
                    .on_hover_text(
                        "CC6 §3.7 attributes clipping by removing each colour node from a \
                         scratch clone and re-measuring. The live document is never touched.",
                    );
                egui::ScrollArea::vertical()
                    .max_height(480.0)
                    .show(ui, |ui| {
                        let Some(measurement) = measurement.as_ref() else {
                            ui.colored_label(
                                color::TEXT_MUTED,
                                "Measure a frame to count the pixels the delivery clamp would eat.",
                            );
                            return;
                        };
                        color_qc_sections(ui, measurement);
                    });
            });
        self.color_qc.open = open;
        self.color_qc.set_per_node(per_node);
        self.color_qc.set_depth(depth);
        if measure {
            self.request_color_qc_measurement(session_id, revision, frame, roi, matte);
        }
    }

    pub(crate) fn request_color_qc_measurement(
        &mut self,
        session_id: u64,
        revision: u64,
        frame: TimeCode,
        roi: Option<ScopeRoi>,
        matte: Option<MatteTarget>,
    ) {
        if self.focused().studio.selection.is_some() {
            self.color_qc.invalidate();
            return;
        }
        if self
            .focused()
            .view()
            .color_context
            .management
            .working_reference
            .space
            == WorkingSpace::Hdr2020
        {
            self.request_hdr_qc(session_id, revision, frame, roi, matte);
            return;
        }
        let key = ColorQcKey {
            lane: None,
            session_id,
            revision,
            frame,
            roi,
            matte,
            per_node: self.color_qc.per_node(),
            depth: self.color_qc.depth(),
        };
        let document = Arc::clone(self.focused().view());
        let mut checks = vec![ColorQcCheck::Range, ColorQcCheck::Gamut, ColorQcCheck::Tags];
        if roi.is_some() || matte.is_some() {
            checks.push(ColorQcCheck::Skin);
        }
        if key.per_node {
            checks.push(ColorQcCheck::PerNode);
        }
        let request = ColorQcRequest {
            roi: roi.map(ScopeRoi::to_core),
            matte_region: None,
            checks,
            delivery_bit_depth: key.depth,
            expected_delivery: Some(delivery_color_for_depth(&document, key.depth)),
            observed_delivery: None,
            max_nodes: u8::try_from(kinewright_core::MAX_QC_NODE_CONTRIBUTIONS).unwrap_or(16),
            project_frame: frame.0,
        };
        let source = AnalysisColorQcSource::for_session(
            self.focused(),
            Arc::clone(&self.working_proof_cache),
        );
        self.color_qc
            .request_measurement(source, document, key, request);
    }
}

/// The delivery lane radio's label.
const fn delivery_depth_label(depth: DeliveryEncodeDepth) -> &'static str {
    match depth {
        DeliveryEncodeDepth::Eight => "8-bit H.264",
        DeliveryEncodeDepth::Ten => "10-bit H.264",
    }
}

/// Every section of the window body, over a cloned measurement.
///
/// A free function taking a snapshot rather than a method on the app: it
/// cannot reach the live document, cannot construct an `Operation`, and can
/// therefore be rendered in a headless test without a window.
pub(crate) fn color_qc_sections(ui: &mut egui::Ui, measurement: &ColorQcMeasurement) {
    let report = &measurement.report;
    region_line(ui, report);
    input_section(
        ui,
        &report.input_transforms,
        report.input_transforms_truncated,
    );
    range_section(ui, report);
    gamut_section(ui, report);
    skin_section(
        ui,
        report,
        measurement.key.roi.is_some() || measurement.key.matte.is_some(),
    );
    tags_section(ui, report);
    nodes_section(ui, report);
    exceptions_section(ui, report);
    provenance_footer(ui, measurement);
}

fn input_section(ui: &mut egui::Ui, inputs: &[InputTransformReport], truncated: bool) {
    if inputs.is_empty() {
        return;
    }
    section_heading(ui, "HDR INPUTS");
    if truncated {
        ui.colored_label(
            color::STATUS_WARNING,
            format!("Partial list · {} source frames", inputs.len()),
        );
    }
    for row in inputs {
        ui.label(format!(
            "Asset {} · frame {} · {} source pixels",
            row.asset.0, row.source_frame.0, row.decoded_pixels
        ));
        ui.monospace(format!(
            "Clipped channels {} / {}",
            row.clipped_channels,
            row.decoded_pixels.saturating_mul(3)
        ));
        if row.below_black_channels > 0 {
            ui.monospace(format!("Channels below black {}", row.below_black_channels));
        }
        if row.compressed_pixels > 0 || row.clamped_luma_pixels > 0 {
            ui.monospace(format!(
                "Gamut compressed {} · Luma clamped {}",
                row.compressed_pixels, row.clamped_luma_pixels
            ));
        }
    }
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(egui::RichText::new(title).font(theme::semibold(type_size::CAPTION)));
}

fn region_line(ui: &mut egui::Ui, report: &ColorQcReport) {
    let pixels = &report.region.pixel_roi;
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, "Region measured:");
        ui.monospace(format!(
            "{}×{} at ({}, {})",
            pixels.width, pixels.height, pixels.x, pixels.y
        ));
        match &report.region.matte_region {
            Some(matte) => ui.colored_label(
                color::TEXT_MUTED,
                format!(
                    "· matte clip {} effect {} · {} px covered",
                    matte.clip.0, matte.effect.0, matte.covered_pixel_count
                ),
            ),
            None => ui.colored_label(color::TEXT_MUTED, "· no matte scope"),
        };
    });
}

fn range_section(ui: &mut egui::Ui, report: &ColorQcReport) {
    section_heading(ui, "RANGE");
    egui::Grid::new("color-qc-range")
        .num_columns(5)
        .striped(true)
        .show(ui, |ui| {
            ui.colored_label(color::TEXT_MUTED, "channel");
            ui.colored_label(color::TEXT_MUTED, "over bp");
            ui.colored_label(color::TEXT_MUTED, "under bp");
            ui.colored_label(color::TEXT_MUTED, "max over");
            ui.colored_label(color::TEXT_MUTED, "min under");
            ui.end_row();
            for (label, channel) in [
                ("R", &report.range.red),
                ("G", &report.range.green),
                ("B", &report.range.blue),
            ] {
                ui.monospace(label);
                ui.monospace(channel.over_basis_points.to_string());
                ui.monospace(channel.under_basis_points.to_string());
                ui.monospace(millionths(channel.maximum_over_excursion_millionths));
                ui.monospace(millionths(channel.minimum_under_excursion_millionths));
                ui.end_row();
            }
        });
    ui.colored_label(
        color::TEXT_MUTED,
        format!(
            "clamped {} px · {} bp of {} visible px",
            report.range.clamped_pixel_count,
            report.range.clamped_basis_points,
            report.visible_pixel_count
        ),
    );
}

fn gamut_section(ui: &mut egui::Ui, report: &ColorQcReport) {
    section_heading(ui, "GAMUT");
    ui.horizontal_wrapped(|ui| {
        ui.monospace(format!("{} bp", report.gamut.out_of_gamut_basis_points));
        ui.colored_label(
            color::TEXT_MUTED,
            format!("{} px out of gamut", report.gamut.out_of_gamut_pixel_count),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, "min linear");
        ui.monospace(millionths(report.gamut.minimum_linear_millionths));
        ui.colored_label(color::TEXT_MUTED, "· max desaturation");
        ui.monospace(millionths(report.gamut.maximum_desaturation_millionths));
        ui.colored_label(
            color::TEXT_MUTED,
            format!("· below black {} px", report.gamut.below_black_pixel_count),
        );
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(report.gamut.definition.as_str()).color(color::TEXT_MUTED),
        )
        .wrap(),
    );
}

fn skin_section(ui: &mut egui::Ui, report: &ColorQcReport, region_available: bool) {
    section_heading(ui, "SKIN");
    let Some(skin) = report.skin.as_ref() else {
        ui.colored_label(
            color::TEXT_MUTED,
            if region_available {
                "No skin diagnostic in this measurement."
            } else {
                "Set a scopes ROI or expand a matte section, then measure: skin is a diagnostic \
                 of a region you name, never of the whole frame."
            },
        );
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, "mean hue");
        ui.monospace(
            skin.mean_hue_centidegrees
                .map_or_else(|| "—".to_owned(), centidegrees),
        );
        ui.colored_label(color::TEXT_MUTED, "· spread");
        ui.monospace(centidegrees(skin.circular_spread_centidegrees));
        ui.colored_label(color::TEXT_MUTED, "· median chroma");
        ui.monospace(millionths(skin.median_chroma_millionths));
    });
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, "in band");
        ui.monospace(format!("{} bp", skin.in_band_basis_points));
        ui.colored_label(
            color::TEXT_MUTED,
            format!(
                "· band {}±{} · considered {} px · excluded achromatic {} px",
                centidegrees(skin.band_center_centidegrees),
                centidegrees(skin.band_half_width_centidegrees),
                skin.considered_pixel_count,
                skin.excluded_achromatic_pixel_count
            ),
        );
    });
    ui.add(
        egui::Label::new(egui::RichText::new(skin.boundary.as_str()).color(color::TEXT_MUTED))
            .wrap(),
    );
}

fn tags_section(ui: &mut egui::Ui, report: &ColorQcReport) {
    section_heading(ui, "TAGS");
    let Some(tags) = report.tags.as_ref() else {
        ui.colored_label(
            color::TEXT_MUTED,
            "No delivery tag check in this measurement.",
        );
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, "tag_source");
        ui.monospace(tags.tag_source.as_str());
        ui.colored_label(
            color::TEXT_MUTED,
            format!("· delivery depth {} bit", report.delivery_bit_depth),
        );
    });
    if tags.tag_source == kinewright_core::DeliveryTagSource::MaterialisedExportSettings.as_str() {
        ui.add(
            egui::Label::new(egui::RichText::new(PRE_EXPORT_TAG_NOTE).color(color::TEXT_MUTED))
                .wrap(),
        );
    }
    egui::Grid::new("color-qc-tags")
        .num_columns(3)
        .striped(true)
        .show(ui, |ui| {
            ui.colored_label(color::TEXT_MUTED, "field");
            ui.colored_label(color::TEXT_MUTED, "expected");
            ui.colored_label(color::TEXT_MUTED, "observed");
            ui.end_row();
            for (field, expected, observed) in tag_field_rows(tags) {
                let tone = tag_field_color(tags, field);
                ui.colored_label(tone, field);
                ui.colored_label(tone, expected);
                ui.colored_label(tone, observed);
                ui.end_row();
            }
        });
    for line in tag_lines(tags) {
        ui.add(egui::Label::new(egui::RichText::new(line.text).color(line.color)).wrap());
    }
}

/// One rendered tag row.
pub(crate) struct TagLine {
    pub(crate) text: String,
    pub(crate) color: egui::Color32,
}

/// The eight delivery fields, in the fixed check order CC6 §3.6 pins.
///
/// Rendered whether or not they disagree: "expected vs observed per field" is
/// what the section is for, and a field that is right is evidence too.
#[must_use]
pub(crate) fn tag_field_rows(
    tags: &kinewright_core::DeliveryTagCheck,
) -> [(&'static str, String, String); 8] {
    let expected = &tags.expected;
    let observed = &tags.observed;
    [
        (
            "primaries",
            format!("{:?}", expected.primaries),
            format!("{:?}", observed.primaries),
        ),
        (
            "transfer",
            format!("{:?}", expected.transfer),
            format!("{:?}", observed.transfer),
        ),
        (
            "matrix",
            format!("{:?}", expected.matrix),
            format!("{:?}", observed.matrix),
        ),
        (
            "range",
            format!("{:?}", expected.range),
            format!("{:?}", observed.range),
        ),
        (
            "white_point",
            format!("{:?}", expected.white_point),
            format!("{:?}", observed.white_point),
        ),
        (
            "bit_depth",
            format!("{:?}", expected.bit_depth),
            format!("{:?}", observed.bit_depth),
        ),
        (
            "provenance",
            format!("{:?}", expected.provenance),
            format!("{:?}", observed.provenance),
        ),
        (
            // The wire name `delivery_color_mismatches` emits, not a prettier one
            "confidence_basis_points",
            expected.confidence_basis_points.to_string(),
            observed.confidence_basis_points.to_string(),
        ),
    ]
}

/// The tone one field row is drawn in.
///
/// Three states, deliberately distinguishable: a mismatch is a wrong tag, a
/// not-representable field is one the container has no syntax for and is
/// **not** evidence of a wrong tag, and everything else is agreement.
#[must_use]
pub(crate) fn tag_field_color(
    tags: &kinewright_core::DeliveryTagCheck,
    field: &str,
) -> egui::Color32 {
    if tags
        .mismatches
        .iter()
        .any(|mismatch| mismatch.field == field)
    {
        return color::STATUS_DANGER;
    }
    if tags
        .not_representable
        .iter()
        .any(|entry| entry.field == field)
    {
        return color::TEXT_MUTED;
    }
    color::TEXT_SECONDARY
}

/// Every line the Tags section renders, in order.
///
/// A field the container has no syntax for is **not** a wrong tag, so a
/// not-representable row is drawn muted and labelled, visually distinct from a
/// mismatch (CC6 §3.6).
#[must_use]
pub(crate) fn tag_lines(tags: &kinewright_core::DeliveryTagCheck) -> Vec<TagLine> {
    let mut lines = Vec::new();
    if tags.conforming {
        lines.push(TagLine {
            text: "CONFORMING · every checked delivery tag matches".to_owned(),
            color: color::STATUS_SUCCESS,
        });
    }
    for mismatch in &tags.mismatches {
        lines.push(TagLine {
            text: format!(
                "MISMATCH · {} · observed {} · expected {}",
                mismatch.field, mismatch.observed, mismatch.allowed
            ),
            color: color::STATUS_DANGER,
        });
    }
    for entry in &tags.not_representable {
        lines.push(TagLine {
            text: format!(
                "NOT REPRESENTABLE · {} · expected {} · {}",
                entry.field, entry.expected, entry.reason
            ),
            color: color::TEXT_MUTED,
        });
    }
    lines
}

fn nodes_section(ui: &mut egui::Ui, report: &ColorQcReport) {
    section_heading(ui, "PER NODE");
    let Some(nodes) = report.nodes.as_ref() else {
        ui.colored_label(
            color::TEXT_MUTED,
            "Off. Turn on the per-node toggle above and measure again.",
        );
        return;
    };
    ui.colored_label(
        color::TEXT_MUTED,
        format!(
            "attribution {} · baseline {} bp range · {} bp gamut · {} candidate node(s){}",
            nodes.attribution,
            nodes.baseline_range_basis_points,
            nodes.baseline_gamut_basis_points,
            nodes.considered_node_count,
            if nodes.truncated { " · truncated" } else { "" }
        ),
    );
    egui::Grid::new("color-qc-nodes")
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            ui.colored_label(color::TEXT_MUTED, "node");
            ui.colored_label(color::TEXT_MUTED, "range Δbp");
            ui.colored_label(color::TEXT_MUTED, "gamut Δbp");
            ui.colored_label(color::TEXT_MUTED, "state");
            ui.end_row();
            for node in &nodes.nodes {
                ui.monospace(format!(
                    "{} · clip {} effect {}",
                    node.node_kind, node.clip.0, node.effect.0
                ));
                ui.monospace(format!("{:+}", node.range_basis_points_delta));
                ui.monospace(format!("{:+}", node.gamut_basis_points_delta));
                if node.active {
                    ui.colored_label(color::TEXT_MUTED, "active");
                } else {
                    ui.colored_label(
                        color::TEXT_MUTED,
                        node.inactive_reason
                            .as_deref()
                            .unwrap_or("inactive for this frame"),
                    );
                }
                ui.end_row();
            }
        });
}

fn exceptions_section(ui: &mut egui::Ui, report: &ColorQcReport) {
    section_heading(ui, "EXCEPTIONS");
    ui.colored_label(
        if report.technical_pass {
            color::STATUS_SUCCESS
        } else {
            color::STATUS_DANGER
        },
        if report.technical_pass {
            "technical_pass · no error-severity finding"
        } else {
            "technical_pass = false · an error-severity finding is present"
        },
    );
    if report.exceptions.is_empty() {
        ui.colored_label(color::TEXT_MUTED, "No exceptions.");
        return;
    }
    for exception in &report.exceptions {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "{:?} · {} · {}",
                    exception.severity, exception.code, exception.message
                ))
                .color(severity_color(exception.severity)),
            )
            .wrap(),
        );
    }
}

fn provenance_footer(ui: &mut egui::Ui, measurement: &ColorQcMeasurement) {
    ui.separator();
    let render = &measurement.metadata.render;
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            if measurement.report.full_resolution {
                color::STATUS_SUCCESS
            } else {
                color::STATUS_DANGER
            },
            if measurement.report.full_resolution {
                "FULL RESOLUTION"
            } else {
                "NOT FULL RESOLUTION"
            },
        );
        ui.colored_label(
            color::TEXT_MUTED,
            format!(
                "{}×{}",
                measurement.report.raster.0, measurement.report.raster.1
            ),
        );
        ui.colored_label(color::TEXT_MUTED, measurement.report.stage.as_str());
        ui.colored_label(
            color::TEXT_MUTED,
            format!("{} · {}", render.backend, render.adapter),
        );
        ui.colored_label(
            color::TEXT_MUTED,
            if render.gpu_claim && !render.software_fallback {
                "GPU compositor"
            } else {
                "software fallback"
            },
        );
    });
    ui.colored_label(
        color::TEXT_MUTED,
        format!(
            "{} · {} · {} · lane {} · frame {}",
            measurement.metadata.encoding,
            measurement.report.provenance.engine,
            measurement.report.provenance.accumulator_precision,
            delivery_depth_label(measurement.key.depth),
            measurement.key.frame
        ),
    );
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, atomic::AtomicU64, mpsc};

    use kinewright_core::{
        ColorContext, ColorQcNodeContributions, Document, LinearRgbaImage, MonitorProofMetadata,
        Rational, TimeCode, WORKING_PROOF_ENCODING, WORKING_PROOF_STAGE,
    };

    use super::*;

    fn document() -> Arc<Document> {
        Arc::new(Document {
            resolution: (2, 1),
            fps: Rational::new(25, 1).unwrap(),
            color_context: ColorContext::sdr_rec709(),
            ..Document::default()
        })
    }

    /// A two-pixel linear proof: one in range, one over range.
    fn proof() -> WorkingProof {
        WorkingProof {
            image: LinearRgbaImage {
                width: 2,
                height: 1,
                pixels: vec![0.5, 0.5, 0.5, 1.0, 2.0, 0.5, 0.5, 1.0],
            },
            metadata: WorkingProofMetadata {
                render: MonitorProofMetadata::test_double(),
                stage: WORKING_PROOF_STAGE.to_owned(),
                encoding: WORKING_PROOF_ENCODING.to_owned(),
                raster_aspect_millionths: 2_000_000,
            },
        }
    }

    fn key() -> ColorQcKey {
        ColorQcKey {
            lane: None,
            session_id: 1,
            revision: 7,
            frame: TimeCode(3),
            roi: None,
            matte: None,
            per_node: false,
            depth: DeliveryEncodeDepth::Eight,
        }
    }

    /// A source that records every call it was asked for, **counts every
    /// full-resolution render it performed**, and can be held open until the
    /// test releases it.
    ///
    /// The render count is the point: CC6 §3.7's cost is renders, and the only
    /// way to prove the window does not pay for the same frame twice is to
    /// count them. Each render stamps its ordinal into the proof's metadata,
    /// so a report can be traced to the exact render it was measured on.
    struct RecordingSource {
        calls: Arc<Mutex<Vec<&'static str>>>,
        renders: Arc<AtomicU64>,
        /// How many colour nodes the per-node pass finds. It renders one
        /// baseline plus one removal per candidate, exactly as core does.
        candidates: usize,
        gate: Option<Mutex<mpsc::Receiver<()>>>,
    }

    impl RecordingSource {
        fn new(calls: &Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                calls: Arc::clone(calls),
                renders: Arc::new(AtomicU64::new(0)),
                candidates: 0,
                gate: None,
            }
        }

        /// One full-resolution render, stamped with its own ordinal.
        fn render(&self) -> WorkingProof {
            let ordinal = self.renders.fetch_add(1, Ordering::AcqRel) + 1;
            let mut proof = proof();
            proof.metadata.raster_aspect_millionths = i64::try_from(ordinal).unwrap_or(i64::MAX);
            proof
        }

        fn render_count(&self) -> u64 {
            self.renders.load(Ordering::Acquire)
        }
    }

    impl ColorQcSource for RecordingSource {
        fn working_proof(
            &self,
            _document: Arc<Document>,
            _key: WorkingProofKey,
        ) -> Result<WorkingProof, MediaError> {
            if let Some(gate) = &self.gate {
                let _ = gate.lock().unwrap().recv();
            }
            self.calls.lock().unwrap().push("working_proof");
            Ok(self.render())
        }

        fn measure_with_nodes(
            &self,
            _document: Arc<Document>,
            _key: WorkingProofKey,
            request: &ColorQcRequest,
        ) -> Result<(ColorQcReport, WorkingProofMetadata), MediaError> {
            self.calls.lock().unwrap().push("measure_with_nodes");
            let baseline = self.render();
            let mut report = measure_color_qc(&baseline, request)?;
            let baseline_range = report.range.clamped_basis_points;
            let baseline_gamut = report.gamut.out_of_gamut_basis_points;
            let nodes = (0..self.candidates)
                .map(|index| kinewright_core::ColorNodeQcContribution {
                    clip: ClipId(1),
                    effect: EffectId(u64::try_from(index).unwrap_or(u64::MAX) + 1),
                    node_kind: "primary_correction".to_owned(),
                    active: true,
                    inactive_reason: None,
                    range_basis_points_delta: 0,
                    gamut_basis_points_delta: 0,
                })
                .inspect(|_| {
                    let _ = self.render();
                })
                .collect::<Vec<_>>();
            kinewright_core::attach_node_contributions(
                &mut report,
                ColorQcNodeContributions {
                    baseline_range_basis_points: baseline_range,
                    baseline_gamut_basis_points: baseline_gamut,
                    considered_node_count: u32::try_from(self.candidates).unwrap_or(u32::MAX),
                    truncated: false,
                    attribution: kinewright_core::NODE_ATTRIBUTION_REMOVED.to_owned(),
                    nodes,
                },
            );
            Ok((report, baseline.metadata))
        }
    }

    /// A source whose render panics, to prove a worker that unwinds still
    /// resolves the window.
    struct PanickingSource;

    impl ColorQcSource for PanickingSource {
        fn working_proof(
            &self,
            _document: Arc<Document>,
            _key: WorkingProofKey,
        ) -> Result<WorkingProof, MediaError> {
            panic!("the renderer fell over");
        }

        fn measure_with_nodes(
            &self,
            _document: Arc<Document>,
            _key: WorkingProofKey,
            _request: &ColorQcRequest,
        ) -> Result<(ColorQcReport, WorkingProofMetadata), MediaError> {
            panic!("the renderer fell over");
        }
    }

    fn request() -> ColorQcRequest {
        ColorQcRequest {
            project_frame: 3,
            ..ColorQcRequest::default()
        }
    }

    fn poll_until(state: &mut ColorQcState, mut done: impl FnMut(&ColorQcState) -> bool) {
        for _ in 0..2_000 {
            state.poll(TimelineRevision::default());
            if done(state) {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("the colour QC worker never settled");
    }

    /// CC6 §8.1: the window measures and reports. It has no edit path, and the
    /// only thing it ever asks the backend for is a proof.
    #[test]
    fn measurement_has_no_operation_side_effect() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource::new(&calls));
        let document = document();
        let before = (*document).clone();
        let mut state = ColorQcState::default();
        state.observe_context(1, 7, TimeCode(3));
        state.request_measurement_from(
            source,
            Arc::default(),
            None,
            Arc::clone(&document),
            key(),
            request(),
        );
        poll_until(&mut state, |state| state.current().is_some());

        let measurement = state.current().expect("a measurement landed");
        assert!(
            measurement.report.evidence_only,
            "a colour QC report is evidence only"
        );
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["working_proof"],
            "measuring asks for a proof and nothing else: no render, no apply, no operation"
        );
        assert_eq!(
            *document, before,
            "the snapshot the worker measured is unchanged afterwards"
        );
    }

    /// CC6 §8.1: single flight. A request during a render waits for the
    /// running worker rather than standing a second `FrameRenderer` beside it.
    #[test]
    fn a_request_during_a_render_waits_for_the_running_worker() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (release, gate) = mpsc::channel();
        let blocking = Arc::new(RecordingSource {
            gate: Some(Mutex::new(gate)),
            ..RecordingSource::new(&calls)
        });
        let free = Arc::new(RecordingSource::new(&calls));
        let document = document();
        let mut state = ColorQcState::default();
        state.observe_context(1, 7, TimeCode(3));
        state.request_measurement_from(
            blocking,
            Arc::default(),
            None,
            Arc::clone(&document),
            key(),
            request(),
        );
        let second = ColorQcKey {
            frame: TimeCode(4),
            ..key()
        };
        state.observe_context(1, 7, TimeCode(4));
        state.request_measurement_from(free, Arc::default(), None, document, second, request());
        assert_eq!(
            state.spawned_workers(),
            1,
            "the second request parks instead of starting a second renderer"
        );
        // Let the first worker finish; only then may the parked one start.
        let _ = release.send(());
        poll_until(&mut state, |state| state.current().is_some());
        assert_eq!(
            state.spawned_workers(),
            2,
            "the parked request starts once the running worker has finished"
        );
        assert_eq!(
            state.current().expect("a measurement landed").key.frame,
            TimeCode(4),
            "the newest request is the one that answers"
        );
    }

    /// CC6 §3.7 and §11.2.21: the per-node measurement is **one** pass.
    ///
    /// Sixteen candidates cost one baseline render plus sixteen removals —
    /// seventeen. Measuring the report separately and then asking for the
    /// attribution rendered the same baseline twice, so the toggle's own label
    /// ("up to 17 full-resolution frames") was a render short of the truth.
    #[test]
    fn the_per_node_measurement_renders_one_baseline_and_one_frame_per_candidate() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource {
            candidates: kinewright_core::MAX_QC_NODE_CONTRIBUTIONS,
            ..RecordingSource::new(&calls)
        });
        let per_node = ColorQcKey {
            per_node: true,
            ..key()
        };
        let mut state = ColorQcState::default();
        state.observe_context(1, 7, TimeCode(3));
        state.request_measurement_from(
            Arc::clone(&source) as Arc<dyn ColorQcSource>,
            Arc::default(),
            None,
            document(),
            per_node,
            request(),
        );
        poll_until(&mut state, |state| state.current().is_some());

        assert_eq!(
            *calls.lock().unwrap(),
            vec!["measure_with_nodes"],
            "the window asks once: a second `working_proof` here is a wasted \
             full-resolution render of a frame it is already rendering"
        );
        assert_eq!(
            source.render_count(),
            1 + kinewright_core::MAX_QC_NODE_CONTRIBUTIONS as u64,
            "seventeen renders for sixteen candidates, not eighteen"
        );
        let measurement = state.current().expect("a measurement landed");
        assert!(
            measurement.report.nodes.is_some(),
            "the attribution is attached to the report it belongs to"
        );
        assert_eq!(
            measurement.metadata.raster_aspect_millionths, 1,
            "the report and the provenance line describe the first render — the \
             baseline the attribution was measured against"
        );

        // And with the toggle off, exactly one render answers the whole window.
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource::new(&calls));
        let mut state = ColorQcState::default();
        state.observe_context(1, 7, TimeCode(3));
        state.request_measurement_from(
            Arc::clone(&source) as Arc<dyn ColorQcSource>,
            Arc::default(),
            None,
            document(),
            key(),
            request(),
        );
        poll_until(&mut state, |state| state.current().is_some());
        assert_eq!(*calls.lock().unwrap(), vec!["working_proof"]);
        assert_eq!(source.render_count(), 1);
        assert!(
            state
                .current()
                .expect("a measurement landed")
                .report
                .nodes
                .is_none(),
            "and it carries no attribution nobody asked for"
        );
    }

    /// CC6 §8.1/§8.2: the window and the viewer's clipping mask measure the
    /// same raster at the same frame. One render answers both.
    ///
    /// Each surface owns its own worker, and each worker owns its own
    /// `FrameRenderer`: without the shared cache, having the mask on and
    /// pressing Measure stood two full-resolution renderers side by side for
    /// one identical frame.
    #[test]
    fn one_render_feeds_both_the_qc_window_and_the_clipping_mask() {
        use crate::preview_ui::{
            QcMaskConditions, QcMaskKey, QcMaskState, QcMaskStatus, QcMaskView,
        };

        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource::new(&calls));
        let cache = Arc::new(WorkingProofCache::default());
        let document = document();

        let mut window = ColorQcState::default();
        window.observe_context(1, 7, TimeCode(3));
        window.request_measurement_from(
            Arc::clone(&source) as Arc<dyn ColorQcSource>,
            Arc::clone(&cache),
            None,
            Arc::clone(&document),
            key(),
            request(),
        );
        poll_until(&mut window, |window| window.current().is_some());
        assert_eq!(source.render_count(), 1, "the window rendered the frame");

        let mask_key = QcMaskKey {
            session_id: key().session_id,
            revision: key().revision,
            frame: key().frame,
        };
        let conditions = QcMaskConditions::default();
        let mut mask = QcMaskState::default();
        mask.set_view(QcMaskView::Clipping);
        assert!(
            mask.request_view_if_needed(
                conditions,
                Arc::clone(&source) as Arc<dyn ColorQcSource>,
                Arc::clone(&cache),
                document,
                mask_key,
            ),
            "the mask has no picture yet, so it asks for one"
        );
        for _ in 0..2_000 {
            mask.poll(TimelineRevision::default());
            if matches!(mask.status(mask_key, conditions), QcMaskStatus::Ready) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            mask.status(mask_key, conditions),
            QcMaskStatus::Ready,
            "the mask is drawn from the proof the window already rendered"
        );
        assert_eq!(
            source.render_count(),
            1,
            "and it cost no second full-resolution render"
        );

        // A different frame is a different proof, and is rendered.
        let moved = QcMaskKey {
            frame: TimeCode(4),
            ..mask_key
        };
        mask.request_view(
            Arc::clone(&source) as Arc<dyn ColorQcSource>,
            cache,
            Arc::new(Document::default()),
            moved,
        );
        for _ in 0..2_000 {
            mask.poll(TimelineRevision::default());
            if matches!(mask.status(moved, conditions), QcMaskStatus::Ready) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            source.render_count(),
            2,
            "the cache shares one frame, it does not answer for another"
        );
    }

    /// The shared proof lives for the frame under the playhead and no longer.
    ///
    /// A full-resolution scene-linear raster is far too large to keep for a
    /// frame nobody is looking at, and the frame loop is the only thing that
    /// knows the editor has moved on.
    #[test]
    fn the_shared_proof_is_dropped_once_the_editor_moves_on() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource::new(&calls));
        let cache = WorkingProofCache::default();
        let live = key().proof_key();

        let first = cache
            .proof(source.as_ref(), document(), live)
            .expect("the first call renders");
        assert_eq!(source.render_count(), 1);
        let again = cache
            .proof(source.as_ref(), document(), live)
            .expect("the second is served");
        assert_eq!(
            source.render_count(),
            1,
            "the same frame is not re-rendered"
        );
        assert!(Arc::ptr_eq(&first, &again), "and it is the same proof");

        cache.retain_context(live);
        let _ = cache
            .proof(source.as_ref(), document(), live)
            .expect("still the live frame");
        assert_eq!(
            source.render_count(),
            1,
            "the live frame's proof survives the frame loop"
        );

        cache.retain_context(WorkingProofKey {
            frame: TimeCode(4),
            ..live
        });
        let _ = cache
            .proof(source.as_ref(), document(), live)
            .expect("renders again");
        assert_eq!(
            source.render_count(),
            2,
            "a proof for a frame nobody is looking at is dropped, not kept"
        );
    }

    /// d18 pins the missing-baseline refusal: the `ProxyProofRefused` code,
    /// the original sentence verbatim in `observed`, and the allowed proof
    /// beside it. The arm is defensive (a successful pass always records a
    /// baseline), so the value is what is pinned, not the path.
    #[test]
    fn the_missing_baseline_refusal_carries_the_verbatim_sentence() {
        let MediaError::ColorQc(kinewright_core::ColorQcError::ProxyProofRefused {
            observed,
            allowed,
        }) = missing_baseline_refusal()
        else {
            panic!("d18 refuses as ProxyProofRefused");
        };
        assert_eq!(
            observed,
            "the per-node pass finished without rendering a baseline working proof"
        );
        assert_eq!(allowed, "a rendered baseline working proof");
        assert_eq!(
            missing_baseline_refusal().to_string(),
            "color_qc_proxy_proof_refused: working proof claims full_resolution=the per-node \
             pass finished without rendering a baseline working proof, allowed a rendered \
             baseline working proof"
        );
    }

    /// A worker that unwinds still resolves the window: with an error, with
    /// nothing pending, and with no measurement claiming to describe anything.
    ///
    /// Without `WorkerCompletion`'s `Drop`, a panicking render sent nothing at
    /// all and the window sat on "Rendering full-resolution working proof…"
    /// forever, with no request in flight and no way to retry.
    /// The shared cache is deliberately carried across both halves: a render
    /// that unwinds does so *inside* `WorkingProofCache`'s lock and poisons it,
    /// and this is a cache — the next reader must re-render through it rather
    /// than inherit the panic and wedge every QC surface in the session. With a
    /// fresh cache per case the recovery was never exercised at all.
    #[test]
    fn a_panicking_render_resolves_the_window_with_an_error() {
        let cache = Arc::new(WorkingProofCache::default());
        for per_node in [false, true] {
            let mut state = ColorQcState::default();
            state.observe_context(1, 7, TimeCode(3));
            state.request_measurement_from(
                Arc::new(PanickingSource),
                Arc::clone(&cache),
                None,
                document(),
                ColorQcKey { per_node, ..key() },
                request(),
            );
            poll_until(&mut state, |state| state.error().is_some());
            assert!(
                !state.is_pending(),
                "nothing is in flight, so nothing may claim to be pending"
            );
            assert!(
                state.current().is_none(),
                "and no measurement is shown for a render that never finished"
            );
            let error = state.error().expect("the failure is reported");
            assert!(
                matches!(error, WorkerError::Untyped(message)
                    if message.contains("stopped before it delivered")),
                "the message says what happened: {error}"
            );
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(RecordingSource::new(&calls));
        let mut state = ColorQcState::default();
        state.observe_context(1, 7, TimeCode(3));
        state.request_measurement_from(
            Arc::clone(&source) as Arc<dyn ColorQcSource>,
            Arc::clone(&cache),
            None,
            document(),
            key(),
            request(),
        );
        poll_until(&mut state, |state| {
            state.current().is_some() || state.error().is_some()
        });
        assert_eq!(
            state.error(),
            None,
            "a poisoned cache is a cache whose last writer panicked, not a broken session"
        );
        assert!(
            state.current().is_some(),
            "the next measurement lands through the same shared cache"
        );
        assert_eq!(source.render_count(), 1, "and it really did render");
    }

    /// One measurement with every optional section present.
    fn full_measurement() -> ColorQcMeasurement {
        let request = ColorQcRequest {
            checks: vec![
                ColorQcCheck::Range,
                ColorQcCheck::Gamut,
                ColorQcCheck::Tags,
                ColorQcCheck::Skin,
            ],
            delivery_bit_depth: DeliveryEncodeDepth::Eight,
            expected_delivery: Some(ColorContext::sdr_rec709().delivery),
            max_nodes: 16,
            project_frame: 3,
            ..ColorQcRequest::default()
        };
        let proof = proof();
        let mut report = measure_color_qc(&proof, &request).expect("the fixture measures");
        let baseline_range = report.range.clamped_basis_points;
        let baseline_gamut = report.gamut.out_of_gamut_basis_points;
        kinewright_core::attach_node_contributions(
            &mut report,
            ColorQcNodeContributions {
                baseline_range_basis_points: baseline_range,
                baseline_gamut_basis_points: baseline_gamut,
                considered_node_count: 1,
                truncated: false,
                attribution: kinewright_core::NODE_ATTRIBUTION_REMOVED.to_owned(),
                nodes: vec![kinewright_core::ColorNodeQcContribution {
                    clip: ClipId(1),
                    effect: EffectId(2),
                    node_kind: "primary_correction".to_owned(),
                    active: true,
                    inactive_reason: None,
                    range_basis_points_delta: 903,
                    gamut_basis_points_delta: 41,
                }],
            },
        );
        ColorQcMeasurement {
            key: ColorQcKey {
                per_node: true,
                ..key()
            },
            report,
            metadata: proof.metadata,
        }
    }

    /// CC6 §8.1: the window body draws, headless, and every section it
    /// promises is on screen with the integers it measured.
    ///
    /// Rendered rather than asserted section by section: the body is the one
    /// place all seven sections have to coexist, and a panic in a `Grid` or a
    /// missing section is invisible to a test of the values alone.
    #[test]
    fn the_colour_qc_window_body_renders_every_section() {
        let measurement = full_measurement();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            color_qc_sections(ui, &measurement);
        });
        let painted = crate::theme::painted_text(&output).join("\n");

        for heading in ["RANGE", "GAMUT", "SKIN", "TAGS", "PER NODE", "EXCEPTIONS"] {
            assert!(
                painted.contains(heading),
                "the {heading} section is missing from the window body:\n{painted}"
            );
        }
        assert!(
            painted.contains("Region measured:"),
            "the region line names what was measured:\n{painted}"
        );
        assert!(
            painted.contains(&format!(
                "clamped {} px",
                measurement.report.range.clamped_pixel_count
            )),
            "the range section prints its own integers:\n{painted}"
        );
        assert!(
            painted.contains(PRE_EXPORT_TAG_NOTE),
            "the pre-export note is one sentence, drawn whole:\n{painted}"
        );
        assert!(
            !painted.contains("value                      as"),
            "and it carries no embedded run of spaces — egui does not collapse them"
        );
        assert!(
            painted.contains("primary_correction · clip 1 effect 2"),
            "the per-node grid names each node:\n{painted}"
        );
        assert!(
            painted.contains("+903"),
            "with the deltas it measured:\n{painted}"
        );
        assert!(
            painted.contains(measurement.report.stage.as_str()),
            "and the provenance footer says which stage it measured:\n{painted}"
        );
    }

    /// CC6 §8.3: absent when both deltas are non-positive, present with the
    /// frame when either is positive.
    #[test]
    fn the_node_header_line_is_absent_when_both_deltas_are_non_positive() {
        let clipping = ColorQcNodeClipping {
            frame: 12,
            entries: vec![
                (ClipId(1), EffectId(1), 0, 0),
                (ClipId(1), EffectId(2), -4, 0),
                (ClipId(1), EffectId(3), 903, 41),
            ],
        };
        assert_eq!(
            clipping.line_for(ClipId(1), EffectId(1)),
            None,
            "a node that removed no clipping has nothing to report"
        );
        assert_eq!(
            clipping.line_for(ClipId(1), EffectId(2)),
            None,
            "a negative delta is not a contribution"
        );
        assert_eq!(
            clipping.line_for(ClipId(1), EffectId(4)),
            None,
            "a node the report does not name has no line"
        );
        assert_eq!(
            clipping.line_for(ClipId(1), EffectId(3)).as_deref(),
            Some("Clipping contribution: +903 bp range · +41 bp gamut (frame 12)"),
            "the frame is shown so a stale reading is visible"
        );
        assert_eq!(
            ColorQcNodeClipping::default().line_for(ClipId(1), EffectId(3)),
            None,
            "no report means no line"
        );

        let mixed = ColorQcNodeClipping {
            frame: 12,
            entries: vec![(ClipId(2), EffectId(1), 5, -3)],
        };
        assert_eq!(
            mixed.line_for(ClipId(2), EffectId(1)).as_deref(),
            Some("Clipping contribution: +5 bp range · -3 bp gamut (frame 12)"),
            "removing this node made the gamut worse, and the line says so"
        );
    }

    /// CC6 §3.6/§8.1: a field the container has no syntax for is not a wrong
    /// tag, and the two must not look alike.
    #[test]
    fn a_not_representable_tag_row_is_visually_distinct_from_a_mismatch() {
        let expected = kinewright_core::ColorContext::sdr_rec709().delivery;
        let observed = kinewright_core::ColorDescription {
            primaries: kinewright_core::ColorPrimaries::Bt2020,
            white_point: kinewright_core::ColorWhitePoint::Unknown,
            provenance: kinewright_core::ColorProvenance::StreamMetadata,
            ..expected.clone()
        };
        let tags = kinewright_core::delivery_tag_check(
            &expected,
            &observed,
            kinewright_core::DeliveryTagSource::ProbedOutputFile,
        );

        let rows = tag_field_rows(&tags);
        assert_eq!(
            rows.iter().map(|(field, _, _)| *field).collect::<Vec<_>>(),
            vec![
                "primaries",
                "transfer",
                "matrix",
                "range",
                "white_point",
                "bit_depth",
                "provenance",
                "confidence_basis_points",
            ],
            "every checked field is rendered, in the fixed check order"
        );

        let mismatch = tag_field_color(&tags, "primaries");
        let not_representable = tag_field_color(&tags, "white_point");
        let agreeing = tag_field_color(&tags, "transfer");
        assert_eq!(mismatch, color::STATUS_DANGER);
        assert_eq!(not_representable, color::TEXT_MUTED);
        assert_eq!(agreeing, color::TEXT_SECONDARY);
        assert_ne!(
            mismatch, not_representable,
            "a field H.264 cannot carry must not read as a wrong tag"
        );
        assert_ne!(agreeing, mismatch);
        assert_ne!(agreeing, not_representable);

        assert_eq!(
            tag_field_color(&tags, "provenance"),
            color::TEXT_SECONDARY,
            "a probed description is correct to carry StreamMetadata"
        );

        let lines = tag_lines(&tags);
        assert!(
            lines.iter().any(|line| line.text.starts_with("MISMATCH")
                && line.color == color::STATUS_DANGER)
        );
        assert!(
            lines
                .iter()
                .any(|line| line.text.starts_with("NOT REPRESENTABLE")
                    && line.color == color::TEXT_MUTED)
        );
    }

    /// The window only ever runs the **pre-export** mode, so that is the mode
    /// the grid has to be right in.
    ///
    /// Every field name `delivery_color_mismatches` can emit must appear in
    /// the grid, or `tag_field_color`'s string match silently draws a real
    /// mismatch as an agreeing row — which is exactly what a shortened
    /// `"confidence"` label did.
    #[test]
    fn every_pre_export_mismatch_field_is_coloured_in_the_grid() {
        // One description that trips every check in the fixed order.
        let broken = kinewright_core::ColorDescription {
            primaries: kinewright_core::ColorPrimaries::Bt2020,
            transfer: kinewright_core::ColorTransfer::Smpte2084,
            matrix: kinewright_core::ColorMatrix::Smpte170M,
            range: kinewright_core::ColorRange::Full,
            white_point: kinewright_core::ColorWhitePoint::Unknown,
            bit_depth: kinewright_core::ColorBitDepth::Twelve,
            provenance: kinewright_core::ColorProvenance::Unknown,
            confidence_basis_points: 0,
        };
        let mismatches = kinewright_core::delivery_color_mismatches(&broken);
        assert_eq!(
            mismatches.len(),
            8,
            "the fixture trips every check, so nothing in the grid is untested"
        );

        let tags = kinewright_core::delivery_tag_check(
            &broken,
            &broken,
            kinewright_core::DeliveryTagSource::MaterialisedExportSettings,
        );
        assert_eq!(tags.tag_source, "materialised_export_settings");
        assert!(tags.not_representable.is_empty(), "nothing was probed");

        let rows = tag_field_rows(&tags);
        let fields: Vec<&str> = rows.iter().map(|(field, _, _)| *field).collect();
        for mismatch in &mismatches {
            assert!(
                fields.contains(&mismatch.field.as_str()),
                "{} has no row in the grid, so its mismatch would be invisible there",
                mismatch.field
            );
            assert_eq!(
                tag_field_color(&tags, &mismatch.field),
                color::STATUS_DANGER,
                "{} is a mismatch and must be drawn as one",
                mismatch.field
            );
        }

        // And a conforming description colours nothing red.
        let managed = kinewright_core::ColorContext::sdr_rec709().delivery;
        let conforming = kinewright_core::delivery_tag_check(
            &managed,
            &managed,
            kinewright_core::DeliveryTagSource::MaterialisedExportSettings,
        );
        assert!(conforming.conforming);
        for (field, expected, observed) in tag_field_rows(&conforming) {
            assert_ne!(tag_field_color(&conforming, field), color::STATUS_DANGER);
            assert_eq!(
                expected, observed,
                "pre-export mode has nothing probed, so both columns carry the \
                 materialised value"
            );
        }
    }

    #[test]
    fn millionths_and_centidegrees_render_as_signed_integers() {
        assert_eq!(millionths(1_500_000), "1.500000");
        assert_eq!(millionths(-24_902), "-0.024902");
        assert_eq!(millionths(0), "0.000000");
        assert_eq!(centidegrees(12_339), "123.39°");
        assert_eq!(centidegrees(-100), "-1.00°");
    }

    /// An [`Analysis`] whose measurement methods answer the typed short-range
    /// refusals with the request echoed through the error's fields (AU3 §7
    /// A17's double, extended by AU5 §7 A17 to the three repair measurements).
    ///
    /// A typed error is what makes "forwarded" distinguishable from
    /// "defaulted": every un-overridden method on the trait answers
    /// `NotImplemented`, so only an echoed refusal proves the call reached the
    /// engine behind the proxy with its request intact.
    struct ShortRangeAnalysis;

    impl Analysis for ShortRangeAnalysis {
        fn probe(
            &self,
            _path: &std::path::Path,
        ) -> Result<kinewright_core::MediaAsset, MediaError> {
            Err(MediaError::NotImplemented)
        }
        fn thumbnail_at(
            &self,
            _at: TimeCode,
            _max_width: u32,
        ) -> Result<kinewright_core::RgbaImage, MediaError> {
            Err(MediaError::NotImplemented)
        }
        fn request_transcription(&self, _asset: kinewright_core::MediaAsset) {}
        fn transcript_status(
            &self,
            _asset: &kinewright_core::MediaAsset,
        ) -> kinewright_core::TranscriptStatus {
            kinewright_core::TranscriptStatus::NotRequested
        }
        fn timeline_transcript(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
        ) -> Result<Vec<kinewright_core::TimelineTranscriptWord>, MediaError> {
            Ok(Vec::new())
        }
        fn request_silence_detection(&self, _asset: kinewright_core::MediaAsset) {}
        fn silence_status(
            &self,
            _asset: &kinewright_core::MediaAsset,
        ) -> kinewright_core::SilenceStatus {
            kinewright_core::SilenceStatus::NotRequested
        }
        fn timeline_silences(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_source_frames: TimeCode,
        ) -> Result<Vec<kinewright_core::TimelineSilenceSpan>, MediaError> {
            Ok(Vec::new())
        }
        fn request_scene_detection(&self, _asset: kinewright_core::MediaAsset) {}
        fn scene_status(
            &self,
            _asset: &kinewright_core::MediaAsset,
        ) -> kinewright_core::SceneStatus {
            kinewright_core::SceneStatus::NotRequested
        }
        fn timeline_scene_changes(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_confidence_basis_points: u16,
        ) -> Result<Vec<kinewright_core::TimelineSceneChange>, MediaError> {
            Ok(Vec::new())
        }
        fn request_waveform(
            &self,
            _asset: kinewright_core::MediaAsset,
            _request_generation: u64,
        ) -> bool {
            false
        }
        fn request_thumbnail(
            &self,
            _asset: kinewright_core::MediaAsset,
            _source_at: TimeCode,
            _max_width: u32,
            _request_generation: u64,
        ) -> bool {
            false
        }
        fn visual_asset_results(
            &self,
        ) -> crossbeam_channel::Receiver<kinewright_core::VisualAssetResult> {
            crossbeam_channel::bounded(0).1
        }
        /// AU3 §5.3: echo the path and whether a target arrived through the
        /// error, so a forwarded call is distinguishable from the default.
        fn verify_delivery_audio(
            &self,
            path: &std::path::Path,
            target: Option<kinewright_core::LoudnessTarget>,
        ) -> Result<kinewright_core::DeliveryAudioVerification, MediaError> {
            Err(MediaError::Backend(format!(
                "{} target={}",
                path.display(),
                target.map_or(-1, |target| target.integrated_lufs_hundredths)
            )))
        }
        fn audio_qc(
            &self,
            _document: &Document,
            request: &kinewright_core::AudioQcRequest,
        ) -> Result<kinewright_core::AudioQcReport, MediaError> {
            // Echo the request through the typed error's fields.
            let sample_frames = request
                .range
                .as_ref()
                .map_or(0, |range| range.end.0.unsigned_abs());
            let required =
                u64::from(request.profile == Some(kinewright_core::DeliveryProfile::Youtube1080p));
            Err(MediaError::MixLoudnessRangeTooShort {
                sample_frames,
                required,
            })
        }
        /// AU5 §7 A17: echo the range and the point through the typed error,
        /// so a forwarded call is distinguishable from the default.
        fn mix_noise_profile(
            &self,
            _document: &Document,
            request: &kinewright_core::MixNoiseProfileRequest,
        ) -> Result<kinewright_core::NoiseProfileReport, MediaError> {
            Err(MediaError::MixLoudnessRangeTooShort {
                sample_frames: range_code(request.range.as_ref()),
                required: point_code(request.point),
            })
        }
        /// AU5 §7 A17: echo the two millisecond arguments, which is what
        /// separates this request from every other one on the trait.
        fn mix_window_levels(
            &self,
            _document: &Document,
            request: &kinewright_core::MixWindowRequest,
        ) -> Result<kinewright_core::MixWindowLevelReport, MediaError> {
            Err(MediaError::MixLoudnessRangeTooShort {
                sample_frames: u64::from(request.window_milliseconds),
                required: u64::from(request.hop_milliseconds),
            })
        }
        /// AU5 §7 A17: the **other** typed short-range variant, so a test can
        /// tell `audio_repair` from `mix_noise_profile` by the error alone.
        ///
        /// Cross-wiring the two arms does not compile *today* —
        /// `MixNoiseProfileRequest` and `AudioRepairRequest` are structurally
        /// identical but nominally distinct, as are their two reports. The
        /// split is the defence for the day somebody de-duplicates that pair
        /// into one type, which would make a forwarded-the-wrong-one proxy
        /// type-check; two different variants keep the tests falsifying it in
        /// advance.
        fn audio_repair(
            &self,
            _document: &Document,
            request: &kinewright_core::AudioRepairRequest,
        ) -> Result<kinewright_core::AudioRepairReport, MediaError> {
            Err(MediaError::MixSpectrumRangeTooShort {
                sample_frames: range_code(request.range.as_ref()),
                required: point_code(request.point),
            })
        }
    }

    /// The end of a request's range, or 0 for "the whole document".
    fn range_code(range: Option<&std::ops::Range<TimeCode>>) -> u64 {
        range.map_or(0, |range| range.end.0.unsigned_abs())
    }

    /// A mix point folded into one integer, so a typed error can carry it.
    ///
    /// Injective for ids under the 1 000 000 stride, which is every id these
    /// tests use; a track and a bus can only collide once one of them is
    /// numbered in the millions.
    fn point_code(point: kinewright_core::MixSpectrumPoint) -> u64 {
        match point {
            kinewright_core::MixSpectrumPoint::Master => 0,
            kinewright_core::MixSpectrumPoint::Track(track) => 1_000_000 + track.0,
            kinewright_core::MixSpectrumPoint::Bus(bus) => 2_000_000 + bus.0,
        }
    }

    /// A [`BaselineProofAnalysis`] over [`ShortRangeAnalysis`], built the way
    /// `au3_the_baseline_proof_analysis_forwards_the_audio_measurements`
    /// builds one.
    fn short_range_proxy(document: &Arc<Document>) -> BaselineProofAnalysis {
        BaselineProofAnalysis {
            binding: None,
            inner: Arc::new(ShortRangeAnalysis),
            cache: Arc::new(WorkingProofCache::default()),
            document: Arc::clone(document),
            key: WorkingProofKey {
                session_id: 1,
                revision: 1,
                frame: TimeCode(0),
            },
            baseline: Mutex::new(None),
        }
    }

    /// AU3 §7 A17 and B14: `BaselineProofAnalysis` forwards `audio_qc` and
    /// `verify_delivery_audio` to the engine behind it rather than answering
    /// the trait's `NotImplemented` default.
    ///
    /// The double answers with the typed short-range refusal so the assertion
    /// can tell "forwarded" from "defaulted" by the error alone; the request
    /// is echoed back through the error's fields to prove it arrived intact.
    #[test]
    fn au3_the_baseline_proof_analysis_forwards_the_audio_measurements() {
        use kinewright_core::{AudioQcRequest, DeliveryProfile};

        let document = document();
        let key = WorkingProofKey {
            session_id: 1,
            revision: 1,
            frame: TimeCode(0),
        };
        let proxy = BaselineProofAnalysis {
            binding: None,
            inner: Arc::new(ShortRangeAnalysis),
            cache: Arc::new(WorkingProofCache::default()),
            document: Arc::clone(&document),
            key,
            baseline: Mutex::new(None),
        };
        let request = AudioQcRequest {
            range: Some(TimeCode(30)..TimeCode(60)),
            profile: Some(DeliveryProfile::Youtube1080p),
        };
        let forwarded = proxy.audio_qc(&document, &request);
        assert!(
            matches!(
                forwarded,
                Err(MediaError::MixLoudnessRangeTooShort {
                    sample_frames: 60,
                    required: 1,
                })
            ),
            "the proxy forwards audio_qc with its request intact; it answered {forwarded:?}"
        );

        let forwarded = proxy.verify_delivery_audio(
            std::path::Path::new("/tmp/export.mp4"),
            Some(kinewright_core::STREAMING_PLATFORM_TARGET),
        );
        assert!(
            matches!(&forwarded, Err(MediaError::Backend(message))
                if message == "/tmp/export.mp4 target=-1400"),
            "the proxy forwards the path and the target it ran under; it answered {forwarded:?}"
        );
        let untargeted = proxy.verify_delivery_audio(std::path::Path::new("/tmp/export.mp4"), None);
        assert!(
            matches!(&untargeted, Err(MediaError::Backend(message))
                if message == "/tmp/export.mp4 target=-1"),
            "including the absence of one; it answered {untargeted:?}"
        );

        assert_eq!(
            proxy.baseline_metadata(),
            None,
            "a measurement forward renders no working proof"
        );
    }

    /// AU5 §7 A17 (§4.5 rule 86): `BaselineProofAnalysis` forwards
    /// `mix_noise_profile`.
    ///
    /// A trait method with a `NotImplemented` default compiles silently when
    /// its arm is forgotten, so the pin is a double that answers a **typed**
    /// error carrying the request back: only a forwarded call can produce it,
    /// and only an intact one can produce these fields.
    #[test]
    fn au5_the_baseline_proof_analysis_forwards_the_noise_profile() {
        use kinewright_core::{MixNoiseProfileRequest, MixSpectrumPoint};

        let document = document();
        let proxy = short_range_proxy(&document);
        let request = MixNoiseProfileRequest {
            range: Some(TimeCode(30)..TimeCode(90)),
            point: MixSpectrumPoint::Track(kinewright_core::TrackId(7)),
        };
        let forwarded = proxy.mix_noise_profile(&document, &request);
        assert!(
            matches!(
                forwarded,
                Err(MediaError::MixLoudnessRangeTooShort {
                    sample_frames: 90,
                    required: 1_000_007,
                })
            ),
            "the proxy forwards mix_noise_profile with its range and point intact; \
             it answered {forwarded:?}"
        );
        assert_eq!(
            proxy.baseline_metadata(),
            None,
            "a measurement forward renders no working proof"
        );
    }

    /// AU5 §7 A17 (§4.5 rule 86): `BaselineProofAnalysis` forwards
    /// `mix_window_levels` — the method AU4's `plan_clip_fades` now measures
    /// through, so a missing arm would answer `NotImplemented` to a planner
    /// that used to work.
    #[test]
    fn au5_the_baseline_proof_analysis_forwards_the_window_levels() {
        use kinewright_core::{MixSpectrumPoint, MixWindowRequest};

        let document = document();
        let proxy = short_range_proxy(&document);
        let request = MixWindowRequest {
            range: None,
            point: MixSpectrumPoint::Master,
            window_milliseconds: 50,
            hop_milliseconds: 25,
        };
        let forwarded = proxy.mix_window_levels(&document, &request);
        assert!(
            matches!(
                forwarded,
                Err(MediaError::MixLoudnessRangeTooShort {
                    sample_frames: 50,
                    required: 25,
                })
            ),
            "the proxy forwards mix_window_levels with both millisecond arguments intact; \
             it answered {forwarded:?}"
        );
        assert_eq!(
            proxy.baseline_metadata(),
            None,
            "a measurement forward renders no working proof"
        );
    }

    /// AU5 §7 A17 (§4.5 rule 86): `BaselineProofAnalysis` forwards
    /// `audio_repair`, the measurement behind `get_audio_repair`.
    ///
    /// The double answers the *other* typed short-range variant here. Today
    /// an arm that forwarded `mix_noise_profile` from inside `audio_repair`
    /// would not compile — the two request and report types are nominally
    /// distinct — but they are structurally identical, so the day they are
    /// de-duplicated into one type that mistake type-checks. The variant
    /// split is what keeps this test falsifying it in advance.
    #[test]
    fn au5_the_baseline_proof_analysis_forwards_the_repair_measurement() {
        use kinewright_core::{AudioRepairRequest, MixSpectrumPoint};

        let document = document();
        let proxy = short_range_proxy(&document);
        let request = AudioRepairRequest {
            range: Some(TimeCode(0)..TimeCode(120)),
            point: MixSpectrumPoint::Bus(kinewright_core::AudioBusId(4)),
        };
        let forwarded = proxy.audio_repair(&document, &request);
        assert!(
            matches!(
                forwarded,
                Err(MediaError::MixSpectrumRangeTooShort {
                    sample_frames: 120,
                    required: 2_000_004,
                })
            ),
            "the proxy forwards audio_repair with its range and point intact; \
             it answered {forwarded:?}"
        );
        assert_eq!(
            proxy.baseline_metadata(),
            None,
            "a measurement forward renders no working proof"
        );
    }
}

#[cfg(test)]
mod hdr_tests;
