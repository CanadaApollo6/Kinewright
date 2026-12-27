use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AssetId, AudioBusId, AudioQcException, AudioQcReport, AudioQcRequest, AudioRepairReport,
    AudioRepairRequest, ClipId, ColorDescription, DeliveryVerification,
    DeliveryVerificationRequest, Document, EffectId, LoudnessTarget, LutAsset, LutAssetId,
    MediaAsset, MediaSourceFingerprint, NormalizedRoi, Rational, SCOPE_BASIS_POINTS, TimeCode,
    TrackId, TrackKind, TrackMix,
};

/// Location of a failed colour transform. Kept off the hot error path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorRenderLocation {
    pub asset: Option<AssetId>,
    pub frame: Option<TimeCode>,
}

impl ColorRenderLocation {
    fn suffix(location: Option<&Self>) -> String {
        let mut text = String::new();
        if let Some(asset) = location.and_then(|l| l.asset) {
            use std::fmt::Write as _;
            let _ = write!(text, ", asset {asset}");
        }
        if let Some(frame) = location.and_then(|l| l.frame) {
            use std::fmt::Write as _;
            let _ = write!(text, ", frame {}", frame.0);
        }
        text
    }
}

/// The runtime truth about whether an imported source can currently be read.
///
/// This is deliberately not persisted in [`MediaAsset`]: availability depends
/// on the current machine and can change while a project is open. A verified
/// source has the same SHA-256 and byte length as its persisted fingerprint;
/// an unverified source is readable but belongs to a legacy asset without a
/// fingerprint. `Changed` means the path is readable but no longer matches the
/// source identity. `Unreadable` preserves the backend reason for failures that
/// are more specific than a missing path.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum MediaAvailabilityKind {
    OnlineVerified,
    OnlineUnverified,
    OfflineMissing,
    Changed,
    Unreadable,
}

/// A typed, machine-readable media availability observation.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MediaAvailabilityStatus {
    pub kind: MediaAvailabilityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub observed_fingerprint: Option<MediaSourceFingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub reason: Option<String>,
}

/// One live source-availability failure that blocks export.
///
/// This keeps the availability observation out of persisted project state:
/// source status belongs to the machine that is about to render, while the
/// imported fingerprint remains part of the project document.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportMediaPreflightIssue {
    pub asset: AssetId,
    pub asset_name: String,
    pub availability: MediaAvailabilityStatus,
}

/// Live source-identity result for the timeline-referenced portion of one
/// immutable export document.
///
/// `OnlineUnverified` deliberately blocks export. It identifies a legacy
/// source that has no persisted fingerprint, so a readable path alone cannot
/// prove it is the media that was edited. Re-import or explicitly relink the
/// source to record a verified identity before delivery. This policy applies
/// equally to video and audio assets and is intentionally stricter than
/// ordinary preview availability.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportMediaPreflightReport {
    /// Asset ids checked in deterministic media-pool order. Unused media-bin
    /// entries are intentionally absent.
    pub checked_assets: Vec<AssetId>,
    /// Every status other than `online_verified`, retained with its typed
    /// backend reason for UI and agent recovery surfaces.
    pub issues: Vec<ExportMediaPreflightIssue>,
}

impl ExportMediaPreflightReport {
    /// Return whether every timeline-referenced source was live and matched
    /// its persisted fingerprint at preflight time.
    #[must_use]
    pub const fn export_ready(&self) -> bool {
        self.issues.is_empty()
    }

    /// Produce a concise human-readable summary while preserving the full
    /// typed report for callers that need individual recovery actions.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.issues.is_empty() {
            return format!(
                "{} timeline-referenced source(s) are online and fingerprint-verified",
                self.checked_assets.len()
            );
        }
        let details = self
            .issues
            .iter()
            .map(|issue| {
                let reason = issue
                    .availability
                    .reason
                    .as_deref()
                    .unwrap_or("no backend reason was provided");
                format!(
                    "{} ({:?}): {reason}",
                    issue.asset_name, issue.availability.kind
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Export blocked: {} timeline-referenced source(s) need relink or recovery: {details}",
            self.issues.len()
        )
    }
}

/// The runtime truth about whether a project-owned LUT asset can currently be
/// read from the store (CC4 §2.3).
///
/// Availability is runtime state, never project state: it depends on the
/// current machine and is never serialized into a document. Core has no
/// filesystem or project-directory concept, so it never computes these values
/// — the media layer observes them against the derived store root and passes
/// them in.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum LutAvailabilityKind {
    /// The store file exists, is a regular file, and hashes to `sha256`.
    Verified,
    /// The store file is absent or is not a regular file.
    Missing,
    /// A file exists but its bytes hash to something else.
    Changed,
    /// The path exists but bytes or metadata cannot be read.
    Unreadable,
}

/// A typed, machine-readable LUT availability observation (CC4 §2.3).
///
/// M41's `online_unverified` has no CC4 equivalent: a LUT asset can only be
/// created with a hash, so there is no legacy unverified state.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct LutAvailabilityStatus {
    pub kind: LutAvailabilityKind,
    /// The hash actually observed, present when a file was read and hashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub observed_sha256: Option<String>,
    /// The backend reason, preserved verbatim for recovery surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub reason: Option<String>,
    /// The expected store path, so a human can be told where to look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub path: Option<PathBuf>,
}

/// One live LUT-availability failure that blocks proof and export (CC4 §2.3).
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportLutPreflightIssue {
    pub lut_asset: LutAssetId,
    pub title: String,
    /// The hash the project records, which is the identity being looked for.
    pub sha256: String,
    pub kind: LutAvailabilityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub path: Option<PathBuf>,
    /// Every node that could evaluate this asset on some frame, in document
    /// order. An asset referenced only by nodes that can never evaluate does
    /// not appear in the report at all.
    pub referenced_by: Vec<(ClipId, EffectId)>,
}

/// Live LUT-identity result over the assets referenced by possibly-active
/// nodes in one immutable export document (CC4 §2.3).
///
/// The mirror of [`ExportMediaPreflightReport`] for looks. A `missing`,
/// `changed`, or `unreadable` asset referenced by a node that could evaluate
/// blocks managed proof and export; an asset referenced only by bypassed or
/// `mix = 0` nodes does not block, because those nodes are never evaluated.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportLutPreflightReport {
    /// Asset ids checked, in `Document::lut_assets` order. Assets no
    /// possibly-active node references are intentionally absent.
    pub checked_lut_assets: Vec<LutAssetId>,
    /// Every status other than `verified`, retained with its typed backend
    /// reason for UI and agent recovery surfaces.
    pub issues: Vec<ExportLutPreflightIssue>,
}

impl ExportLutPreflightReport {
    /// Return whether every look a frame could need hashed to its recorded
    /// identity at preflight time.
    #[must_use]
    pub const fn export_ready(&self) -> bool {
        self.issues.is_empty()
    }

    /// Produce a concise human-readable summary while preserving the full
    /// typed report for callers that need individual recovery actions.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.issues.is_empty() {
            return format!(
                "{} referenced LUT asset(s) are present and hash-verified",
                self.checked_lut_assets.len()
            );
        }
        let details = self
            .issues
            .iter()
            .map(|issue| {
                let reason = issue
                    .reason
                    .as_deref()
                    .unwrap_or("no backend reason was provided");
                format!("{} ({:?}): {reason}", issue.title, issue.kind)
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Export blocked: {} LUT asset(s) need restore or replacement: {details}",
            self.issues.len()
        )
    }
}

/// Recheck every LUT asset a frame could need immediately before a proof or an
/// export is accepted (CC4 §2.3).
///
/// The observation comes from the caller's store-backed probe rather than the
/// persisted document, for the same reason M41's media preflight does: the
/// bytes are machine-local and can change while a project is open. Core
/// supplies only the document-side half — which assets are referenced by nodes
/// that could evaluate — because it has no filesystem concept.
///
/// Assets referenced only by nodes that can never evaluate (bypassed on every
/// frame, `mix = 0` on every frame, or unbound) are skipped entirely, so a
/// look an operator has switched off cannot block a delivery.
#[must_use]
pub fn export_lut_preflight_with(
    document: &Document,
    availability_for: &dyn Fn(&LutAsset) -> LutAvailabilityStatus,
) -> ExportLutPreflightReport {
    let mut checked_lut_assets = Vec::new();
    let mut issues = Vec::new();
    for asset in &document.lut_assets {
        let referenced_by = possibly_active_lut_references(document, asset.id);
        if referenced_by.is_empty() {
            continue;
        }
        checked_lut_assets.push(asset.id);
        let availability = availability_for(asset);
        if availability.kind == LutAvailabilityKind::Verified {
            continue;
        }
        issues.push(ExportLutPreflightIssue {
            lut_asset: asset.id,
            title: asset.title.clone(),
            sha256: asset.sha256.clone(),
            kind: availability.kind,
            reason: availability.reason,
            path: availability.path,
            referenced_by,
        });
    }
    ExportLutPreflightReport {
        checked_lut_assets,
        issues,
    }
}

/// Every node that references one asset and could evaluate on some frame.
fn possibly_active_lut_references(document: &Document, id: LutAssetId) -> Vec<(ClipId, EffectId)> {
    let referencing = document.lut_asset_references(id);
    // Shots included: a look inside one is drawn wherever the shot is shown.
    document
        .reachable_tracks()
        .into_iter()
        .flat_map(|track| &track.clips)
        .flat_map(|clip| clip.effects.iter().map(move |effect| (clip.id, effect)))
        .filter(|(clip, effect)| {
            referencing.contains(&(*clip, effect.id)) && crate::lut_node_may_be_active(effect)
        })
        .map(|(clip, effect)| (clip, effect.id))
        .collect()
}

/// Fixed cache families exposed by the media runtime. The generated-proxy
/// family is present in the contract so clients can distinguish an intentional
/// unsupported feature from an empty cache; M41 does not generate proxies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum MediaCacheFamily {
    PreviewMemory,
    VisualAssets,
    DerivedAnalysis,
    Transcripts,
    GeneratedProxy,
}

/// Inventory for one owned or explicitly unsupported cache family.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MediaCacheFamilyStatus {
    pub family: MediaCacheFamily,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub root: Option<PathBuf>,
    pub file_count: u64,
    pub bytes: u64,
    /// The family can be repopulated by an active worker or normal preview
    /// activity after a clear. This avoids promising permanence to callers.
    pub may_repopulate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub note: Option<String>,
}

/// Snapshot of the fixed media-cache families.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MediaCacheInventory {
    pub families: Vec<MediaCacheFamilyStatus>,
}

/// Result of a scoped cache clear. Clearing is idempotent: absent roots and
/// already-removed files report zero removed files and bytes.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MediaCacheClearResult {
    pub family: MediaCacheFamily,
    pub supported: bool,
    pub removed_file_count: u64,
    pub removed_bytes: u64,
    pub may_repopulate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTexture {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// PF1 R-1: the transport stamp a preview request takes on the caller's
/// thread. `seq` increments on every transport call; `epoch` also on `seek`,
/// `play`, `pause` and `set_document` (not `request_frame`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameStamp {
    pub epoch: u64,
    pub seq: u64,
}

impl FrameStamp {
    /// R-2: whether work stamped `self` still speaks for the transport whose
    /// newest issued stamp is `latest`: the same epoch and not superseded.
    #[must_use]
    pub fn is_current(self, latest: Self) -> bool {
        self.epoch == latest.epoch && self.seq >= latest.seq
    }
}

/// PF1 R-4 (review B F2): a caller's cancellation of the agent-lane media
/// requests it makes (thumbnails, frame proofs, cache inventory). `scope`
/// makes the token current on the calling thread; an agent-lane request
/// made inside it stops waiting once the token is cancelled, and its queued
/// job is discarded unanswered. The MCP server cancels it when a client
/// cancels a tool call, so the synchronous tool handlers keep their shape.
#[derive(Debug, Clone, Default)]
pub struct AgentCancel(Arc<AtomicBool>);

thread_local! {
    static CURRENT_AGENT_CANCEL: std::cell::RefCell<Option<AgentCancel>> =
        const { std::cell::RefCell::new(None) };
}

impl AgentCancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Run `run` with this token current on this thread.
    pub fn scope<T>(&self, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<AgentCancel>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT_AGENT_CANCEL.with(|current| *current.borrow_mut() = self.0.take());
            }
        }
        let previous =
            CURRENT_AGENT_CANCEL.with(|current| current.borrow_mut().replace(self.clone()));
        let _restore = Restore(previous);
        run()
    }

    /// The token current on this thread, if any.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT_AGENT_CANCEL.with(|current| current.borrow().clone())
    }
}

/// PF1 R-2: one preview candidate. The consumer validates it against
/// [`Playback::stamp`] before it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFrame {
    pub at: TimeCode,
    pub stamp: FrameStamp,
    pub texture: FrameTexture,
}

/// PF1 R-5: playback health since the latest `play` (a seek while playing
/// keeps counting). Fields a stage does not measure yet stay zero.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlaybackStats {
    /// Due frames: every acked or dropped playback frame.
    pub due_frames: u64,
    pub on_time: u64,
    pub late: u64,
    pub dropped: u64,
    /// Playback frames dropped at a deadline an agent job delayed (R-4).
    pub dropped_agent: u64,
    pub max_held_ms: f64,
    pub max_av_offset_ms: f64,
    /// The longest gap between output callbacks that advanced the clock
    /// (recorded in the callback, so a blocked worker cannot hide it).
    pub max_clock_stall_ms: f64,
    /// Underruns before the programme's end (R31: G11 counts these).
    pub underrun_events: u64,
    pub underrun_frames: u64,
    /// Underruns once the whole programme is in the ring: the callbacks that
    /// straddle or follow its end, reported apart (R31).
    pub post_end_underrun_events: u64,
    pub post_end_underrun_frames: u64,
    pub lookahead_starved: u64,
    /// R38 (review B F3): required reader regions merged, as a last
    /// resort, to fit the reader limit (each merge of each job).
    pub regions_merged: u64,
    /// Amendment R41: a source's regions folded past H-1's two readers per
    /// source into its second (each fold of each job).
    pub regions_folded: u64,
    /// Amendment R41: backward seeks by a merged region's reader, at most
    /// one per job per merged region (the degraded mode's cost).
    pub merged_rewinds: u64,
    /// Amendment R43 (RS-1): retirements whose readers were still alive at
    /// the deadline, so the frame rendered with them detached (each wait,
    /// of each new document or cache clear).
    pub retire_overruns: u64,
    /// Amendment R47: K-3 frames whose required set detached readers
    /// detained (their slots, permits or bytes), so it rendered
    /// synchronously rather than waiting; also in `sync_fallback_frames`.
    pub detained_fallback_frames: u64,
    /// Amendment R47: readers a preview's shutdown left running (alive at
    /// its deadline, stuck in IO), detached rather than joined.
    pub shutdown_detached_readers: u64,
    /// Amendment R49 (S2c-1): paused jobs taken and then superseded before
    /// they published (a newer epoch, a `play`, shutdown, or a newer drag
    /// target once the wait reached its deadline).
    pub paused_abandoned: u64,
    /// S2c-1: seeks made by the preview's reader decoders (a K-3
    /// synchronous fallback render's seeks are not counted).
    pub reader_seeks: u64,
    pub sync_fallback_frames: u64,
    /// Decoders open now in this engine's renderers (preview, proofs,
    /// export).
    pub sync_decoders: u64,
    /// Colour-conversion table bytes live now, process-wide (R28).
    pub live_table_bytes: u64,
    pub slot_starved: u64,
    /// Stamped preview failures suppressed as superseded or old-epoch (R-2).
    pub stale_errors: u64,
    pub permits_in_use: u64,
    /// R34: paint acks dropped because the engine's bounded ack queue was
    /// full.
    pub acks_overflowed: u64,
    /// R34: paint acks that matched no due frame: a duplicate, a frame
    /// never due, or history past the engine's caps.
    pub acks_unmatched: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The renderer implementation that produced a managed monitor proof.
///
/// This is intentionally a core-owned vocabulary: proof manifests must not
/// expose a `wgpu` type or make a backend-specific claim that a test double
/// cannot support.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum MonitorProofRenderKind {
    GpuPreview,
    TestDouble,
}

/// Backend provenance attached to one full-resolution managed proof.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MonitorProofMetadata {
    pub render_kind: MonitorProofRenderKind,
    /// Stable backend identifier, such as `vulkan` or `dx12`.
    pub backend: String,
    /// Adapter/device name reported by the active renderer.
    pub adapter: String,
    /// True when the renderer is known to be a software fallback.
    pub software_fallback: bool,
    /// True only when the renderer can honestly claim a GPU compositor path.
    pub gpu_claim: bool,
    /// Full-raster proof marker. Managed proof must always set this to true.
    pub full_resolution: bool,
}

impl MonitorProofMetadata {
    /// Metadata for deterministic analysis/test doubles. It never claims GPU
    /// rendering and makes the non-production backend explicit.
    #[must_use]
    pub fn test_double() -> Self {
        Self {
            render_kind: MonitorProofRenderKind::TestDouble,
            backend: "test_double".to_owned(),
            adapter: "test_double".to_owned(),
            software_fallback: true,
            gpu_claim: false,
            full_resolution: true,
        }
    }
}

/// One full-resolution managed monitor proof and its renderer provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorProof {
    pub image: RgbaImage,
    pub metadata: MonitorProofMetadata,
}

/// Row-major, top-left-origin linear RGBA readback of the working surface.
///
/// `pixels.len() == width * height * 4`, interleaved red, green, blue, alpha.
/// Values are **scene-linear** BT.709/D65 light with no transfer and no
/// clamp: they may be negative and may exceed `1.0`, which is the entire
/// reason CC6 §2.3 names this surface. It is not display-referred, it is not
/// a CPU reference, and a proxy raster may never be substituted for it.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearRgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<f32>,
}

/// Always `"working_linear_post_composite"`.
///
/// Equals [`crate::ScopeStage::WorkingLinearPostComposite`]'s wire name: one
/// vocabulary, two consumers (CC6 §2.1).
pub const WORKING_PROOF_STAGE: &str = "working_linear_post_composite";

/// SDR working proofs use `"scene_linear_bt709_f32"`: BT.709 primaries, D65, linear light, no
/// clamp.
pub const WORKING_PROOF_ENCODING: &str = "scene_linear_bt709_f32";

/// Scene-linear Rec.2020 working RGB, before monitoring or delivery.
pub const HDR_WORKING_PROOF_ENCODING: &str = "scene_linear_bt2020_f32";

/// Provenance for one full-raster scene-linear working proof.
///
/// This composes [`MonitorProofMetadata`] rather than extending
/// [`MonitorProofRenderKind`], for CC5 §4.1's reason verbatim: that vocabulary
/// names the renderer implementation, not an output target.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct WorkingProofMetadata {
    /// Renderer provenance, reused unchanged from the managed monitor proof.
    pub render: MonitorProofMetadata,
    /// Always [`WORKING_PROOF_STAGE`].
    pub stage: String,
    /// [`WORKING_PROOF_ENCODING`] or [`HDR_WORKING_PROOF_ENCODING`].
    pub encoding: String,
    /// Rendered raster aspect ratio (`width / height`) in millionths.
    pub raster_aspect_millionths: i64,
}

/// One full-raster scene-linear working proof and its renderer provenance.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkingProof {
    pub image: LinearRgbaImage,
    pub metadata: WorkingProofMetadata,
}

/// One HDR source read by an SDR working proof. Counts cover the native
/// decoded raster before scaling, cropping, compositing or ROI selection.
/// Pixel counts use `decoded_pixels` as their denominator. Channel counts
/// use three times that many RGB samples.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputTransformReport {
    pub asset: AssetId,
    /// Requested position on the source clock, including a freeze's held frame.
    pub source_frame: TimeCode,
    pub decoded_pixels: u64,
    /// Negative PQ signal channels set to zero before transfer decoding.
    pub below_black_channels: u64,
    /// Channels above the resolved input EETF source ceiling.
    pub clipped_channels: u64,
    /// Pixels compressed to fit the Rec.709 gamut.
    pub compressed_pixels: u64,
    /// Pixels whose luminance was clamped during gamut fitting.
    pub clamped_luma_pixels: u64,
}

/// Native pictures contributing to one SDR proof. Keep the first 64
/// distinct (asset, source frame) pairs in identifier order even if the
/// renderer traverses their layers in another order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputTransformEvidence {
    rows: Vec<InputTransformReport>,
    truncated: bool,
}

impl InputTransformEvidence {
    pub const LIMIT: usize = 64;

    pub fn record(&mut self, report: InputTransformReport) {
        let key = (report.asset, report.source_frame);
        let Err(index) = self
            .rows
            .binary_search_by_key(&key, |row| (row.asset, row.source_frame))
        else {
            return;
        };
        if self.rows.len() == Self::LIMIT {
            self.truncated = true;
            if index == Self::LIMIT {
                return;
            }
            self.rows.pop();
        }
        self.rows.insert(index, report);
    }

    #[must_use]
    pub fn into_parts(self) -> (Vec<InputTransformReport>, bool) {
        (self.rows, self.truncated)
    }
}

/// The input and reference interval measured by an HDR working proof.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NodeDomainStage {
    /// Incoming grade709 RGB against the allowed curve point range [-0.2, 1.2].
    Curves,
    /// Incoming grade709 RGB against nominal black and white [0, 1].
    /// The sign-preserving CDL itself has no input limit.
    Wheels,
    /// Grade709 RGB before the selector clamps to [0, Gmax].
    Qualifier,
    /// Working RGB after exposure and white balance, before the tonal
    /// weights saturate at nominal black and reference white [0, 1].
    PrimaryTonal,
}

/// Full-proof evaluations of one HDR stage, summed across all placements
/// of the clip at this project frame. Each evaluated pixel counts once per
/// placement, before later compositing, independent of the final visibility.
/// Qualifiers count even where their coverage prevents the transform.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct NodeDomainReport {
    pub clip: ClipId,
    pub effect: EffectId,
    pub project_frame: i64,
    pub stage: NodeDomainStage,
    pub evaluated_pixels: u64,
    /// At least one channel strictly below the interval.
    pub below_pixels: u64,
    /// At least one channel strictly above the interval.
    pub above_pixels: u64,
    /// Union of the two counts. A pixel may cross both boundaries.
    pub outside_pixels: u64,
}

/// Stable coverage encoding recorded in every [`MatteProofMetadata`].
///
/// The coverage raster carries `round(255 · clamp(m, 0, 1))` in all three
/// colour channels with an opaque alpha and **no transfer function at all**.
/// It is an integer quantization of a coverage scalar, not a monitoring
/// transform, which is why it is named separately from a monitor proof.
pub const MATTE_COVERAGE_ENCODING: &str = "linear_coverage_u8";

/// Full coverage in [`MATTE_COVERAGE_ENCODING`]: `m = 1` encodes to code 255.
pub const MATTE_COVERAGE_SCALE: u16 = 255;

/// Provenance and resolved matte identity for one full-raster matte proof.
///
/// This composes [`MonitorProofMetadata`] rather than extending
/// [`MonitorProofRenderKind`]: that vocabulary names the renderer
/// implementation (`GpuPreview` / `TestDouble`), not an output target. Adding
/// a `Matte` render kind would make provenance mean two things at once, so the
/// output target is stated by this struct's own fields instead.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MatteProofMetadata {
    /// Renderer provenance, reused unchanged from the managed monitor proof.
    pub render: MonitorProofMetadata,
    /// The clip whose colour node was inspected.
    pub clip: ClipId,
    /// The matte-carrying colour node's effect identity.
    pub effect: EffectId,
    /// The colour-node kind that carries the matte, such as `color_wheels`.
    pub node_kind: String,
    /// Always [`MATTE_COVERAGE_ENCODING`].
    pub coverage_encoding: String,
    /// Always [`MATTE_COVERAGE_SCALE`].
    pub coverage_scale: u16,
    /// Rendered raster aspect ratio (`width / height`) in millionths.
    pub raster_aspect_millionths: i64,
    /// The node's resolved `matte_enabled` state.
    pub matte_enabled: bool,
    /// Number of resolved matte windows contributing to the coverage.
    pub window_count: u8,
    /// True when the node's qualifier contributes to the coverage.
    pub qualifier_enabled: bool,
}

/// One full-raster matte coverage proof and its renderer provenance.
///
/// `coverage` is `R = G = B = round(255 · m)` with `A = 255` everywhere; see
/// [`MATTE_COVERAGE_ENCODING`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatteProof {
    pub coverage: RgbaImage,
    pub metadata: MatteProofMetadata,
}

/// Typed failures produced while rendering a matte proof.
///
/// A matte proof never returns a blank frame: a node that contributes nothing
/// fails with a stable code instead, so a caller cannot mistake "no coverage
/// was requested" for "coverage is empty".
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MatteProofError {
    #[error("matte_proof_node_inactive: colour node is inactive: {reason}")]
    NodeInactive {
        /// Stable inactivity reason token, such as `bypassed` or `matte_excluded`.
        reason: String,
    },
    #[error("matte_proof_no_matte: colour node carries no matte")]
    NoMatte,
    #[error("matte_proof_effect_not_found: clip {clip} carries no effect {effect}")]
    EffectNotFound { clip: ClipId, effect: EffectId },
    /// The clip exists but is not an active visual layer at the proved frame.
    ///
    /// Distinct from [`Self::EffectNotFound`] on purpose: "your node id is
    /// wrong" and "your node is fine but this clip is not on screen at this
    /// timecode" have different recoveries, and collapsing them sent callers
    /// hunting for a node that was never missing (CC5 §4.1).
    #[error("matte_proof_clip_not_visible: clip {clip} is not an active visual layer at {at}")]
    ClipNotVisible {
        clip: ClipId,
        /// The project frame at which the clip was not on screen.
        at: TimeCode,
    },
    #[error(
        "matte_proof_not_a_color_node: effect {effect} on clip {clip} is {name}, which cannot carry a matte"
    )]
    NotAColorNode {
        clip: ClipId,
        effect: EffectId,
        /// The effect name that was found instead of a matte-capable node.
        name: String,
    },
}

impl MatteProofError {
    /// Stable machine-readable status code for agent and UI consumers.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NodeInactive { .. } => "matte_proof_node_inactive",
            Self::NoMatte => "matte_proof_no_matte",
            Self::EffectNotFound { .. } => "matte_proof_effect_not_found",
            Self::ClipNotVisible { .. } => "matte_proof_clip_not_visible",
            Self::NotAColorNode { .. } => "matte_proof_not_a_color_node",
        }
    }
}

impl From<MatteProofError> for MediaError {
    /// Carried typed rather than flattened into [`MediaError::Backend`]
    /// (`IN1b` §3.9 rule 36), so `recovery_code()` keeps answering with
    /// [`MatteProofError::code`].
    fn from(error: MatteProofError) -> Self {
        Self::MatteProof(error)
    }
}

/// Typed failures produced while measuring a coverage raster.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MatteCoverageError {
    #[error("matte_coverage_invalid_dimensions: coverage raster is {observed}, allowed {allowed}")]
    InvalidDimensions {
        /// The rejected `WIDTHxHEIGHT` raster.
        observed: String,
        /// The requirement that was violated.
        allowed: &'static str,
    },
    #[error(
        "matte_coverage_buffer_length_mismatch: coverage buffer is {observed} bytes, allowed {allowed} bytes"
    )]
    BufferLengthMismatch { observed: usize, allowed: u64 },
    #[error(
        "matte_coverage_alpha_not_opaque: coverage pixel ({x}, {y}) has alpha {observed}, allowed {allowed}"
    )]
    AlphaNotOpaque {
        x: u32,
        y: u32,
        observed: u8,
        allowed: u8,
    },
    #[error(
        "matte_coverage_not_grey: coverage pixel ({x}, {y}) is ({red}, {green}, {blue}), allowed {allowed}"
    )]
    NotGrey {
        x: u32,
        y: u32,
        red: u8,
        green: u8,
        blue: u8,
        /// The requirement that was violated.
        allowed: &'static str,
    },
    #[error("matte_coverage_overflow: coverage statistic {operation} overflowed")]
    ArithmeticOverflow { operation: &'static str },
}

impl MatteCoverageError {
    /// Stable machine-readable status code for agent and UI consumers.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidDimensions { .. } => "matte_coverage_invalid_dimensions",
            Self::BufferLengthMismatch { .. } => "matte_coverage_buffer_length_mismatch",
            Self::AlphaNotOpaque { .. } => "matte_coverage_alpha_not_opaque",
            Self::NotGrey { .. } => "matte_coverage_not_grey",
            Self::ArithmeticOverflow { .. } => "matte_coverage_overflow",
        }
    }
}

impl From<MatteCoverageError> for MediaError {
    /// Carried typed rather than flattened into [`MediaError::Backend`]
    /// (`IN1b` §3.9 rule 36).
    fn from(error: MatteCoverageError) -> Self {
        Self::MatteCoverage(error)
    }
}

impl From<crate::ScopeError> for MediaError {
    /// Carried typed rather than flattened into [`MediaError::Backend`]
    /// (`IN2B` §6 rule 2, d16 — the rule 36 precedent).
    fn from(error: crate::ScopeError) -> Self {
        Self::Scope(error)
    }
}

/// Number of buckets in a [`MatteCoverageStatistics`] coverage histogram.
pub const MATTE_COVERAGE_HISTOGRAM_BUCKETS: usize = 16;

/// Deterministic integer statistics of one matte coverage raster.
///
/// Every value is derived from the 8-bit coverage codes alone: no floating
/// point is used, and no project state is consulted.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MatteCoverageStatistics {
    /// Pixels with `m > 0`: the set the correction touched at all.
    pub covered_pixel_count: u64,
    /// Pixels at code 255.
    pub full_pixel_count: u64,
    /// Pixels in codes `1..=254`.
    pub partial_pixel_count: u64,
    /// Every pixel in the raster, covered or not.
    pub total_pixel_count: u64,
    /// `floor(covered · 10000 / total)`, the CC2 integer-floor rule.
    pub covered_basis_points: u32,
    /// Counts for `bucket = min(15, floor(code · 16 / 256))`, over **every**
    /// pixel including code 0, so the buckets sum to `total_pixel_count`.
    pub coverage_histogram: [u64; MATTE_COVERAGE_HISTOGRAM_BUCKETS],
    /// The tightest half-open pixel rectangle containing every `m > 0` pixel,
    /// converted to basis points, or `None` when coverage is empty.
    ///
    /// The pixel rectangle `[left, right) × [top, bottom)` converts with the
    /// CC2 ROI rule read in reverse: a start boundary floors and an exclusive
    /// end boundary ceils, so the reported rectangle covers every covered
    /// pixel completely.  Concretely
    /// `x = floor(left · 10000 / width)` and
    /// `width = ceil(right · 10000 / width) − x`, and likewise on the vertical
    /// axis.  Feeding the result back through
    /// [`NormalizedRoi::to_pixels`](crate::NormalizedRoi::to_pixels) therefore
    /// never drops a covered pixel.
    pub bounding_box_basis_points: Option<NormalizedRoi>,
    /// The coverage-weighted centroid `Σ m·p / Σ m` in basis points, with `p`
    /// the pixel centre `((x + 0.5) / width, (y + 0.5) / height)`, rounded
    /// half away from zero.  `None` when coverage is empty.
    ///
    /// This is a statistic *of the matte*, not a colour measurement, so
    /// weighting by partial coverage is correct here and does not contradict
    /// CC2's "partial alpha is not a weight" rule, which governs scope inputs.
    pub centroid_basis_points: Option<(i64, i64)>,
    /// Always true: the centroid above is coverage-weighted.
    pub weighted_by_coverage: bool,
}

/// Measure a matte coverage raster.
///
/// The raster must be exactly what a matte proof produces: `R = G = B` in
/// every pixel and `A = 255` everywhere.  Both requirements are checked rather
/// than assumed, because a caller can hand this function any RGBA image and a
/// silently mis-encoded coverage would produce plausible but wrong statistics.
///
/// # Errors
///
/// Returns [`MatteCoverageError`] for zero dimensions, a pixel buffer whose
/// length contradicts the dimensions, a non-opaque or non-grey pixel, or
/// statistic arithmetic that cannot be represented.
pub fn matte_coverage_statistics(
    coverage: &RgbaImage,
) -> Result<MatteCoverageStatistics, MatteCoverageError> {
    if coverage.width == 0 || coverage.height == 0 {
        return Err(MatteCoverageError::InvalidDimensions {
            observed: format!("{}x{}", coverage.width, coverage.height),
            allowed: "width and height must both be non-zero",
        });
    }
    let total_pixel_count = u64::from(coverage.width)
        .checked_mul(u64::from(coverage.height))
        .ok_or(MatteCoverageError::ArithmeticOverflow {
            operation: "total_pixel_count",
        })?;
    let allowed_bytes =
        total_pixel_count
            .checked_mul(4)
            .ok_or(MatteCoverageError::ArithmeticOverflow {
                operation: "pixel buffer length",
            })?;
    if usize::try_from(allowed_bytes).ok() != Some(coverage.pixels.len()) {
        return Err(MatteCoverageError::BufferLengthMismatch {
            observed: coverage.pixels.len(),
            allowed: allowed_bytes,
        });
    }

    let scan = scan_coverage(coverage)?;

    let covered_basis_points = u32::try_from(
        scan.covered_pixel_count
            .checked_mul(u64::from(SCOPE_BASIS_POINTS))
            .ok_or(MatteCoverageError::ArithmeticOverflow {
                operation: "covered_basis_points",
            })?
            / total_pixel_count,
    )
    .map_err(|_| MatteCoverageError::ArithmeticOverflow {
        operation: "covered_basis_points",
    })?;

    let bounding_box_basis_points = if scan.covered_pixel_count == 0 {
        None
    } else {
        Some(coverage_bounding_box(
            (scan.left, scan.right, coverage.width),
            (scan.top, scan.bottom, coverage.height),
        )?)
    };
    let centroid_basis_points = if scan.coverage_sum == 0 {
        None
    } else {
        Some((
            weighted_centre(scan.weighted_x, scan.coverage_sum, coverage.width)?,
            weighted_centre(scan.weighted_y, scan.coverage_sum, coverage.height)?,
        ))
    };

    Ok(MatteCoverageStatistics {
        covered_pixel_count: scan.covered_pixel_count,
        full_pixel_count: scan.full_pixel_count,
        partial_pixel_count: scan.partial_pixel_count,
        total_pixel_count,
        covered_basis_points,
        coverage_histogram: scan.coverage_histogram,
        bounding_box_basis_points,
        centroid_basis_points,
        weighted_by_coverage: true,
    })
}

/// Per-pixel coverage evidence accumulated by [`scan_coverage`].
struct CoverageScan {
    covered_pixel_count: u64,
    full_pixel_count: u64,
    partial_pixel_count: u64,
    coverage_histogram: [u64; MATTE_COVERAGE_HISTOGRAM_BUCKETS],
    /// Half-open pixel bounds of the covered set, valid only when
    /// `covered_pixel_count` is non-zero.
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    /// `Σ m`, and `Σ m·(2p + 1)` on each axis, for the weighted centroid.
    coverage_sum: u128,
    weighted_x: u128,
    weighted_y: u128,
}

/// Walk a validated coverage raster once, rejecting any pixel that is not an
/// opaque grey coverage sample.
fn scan_coverage(coverage: &RgbaImage) -> Result<CoverageScan, MatteCoverageError> {
    let mut scan = CoverageScan {
        covered_pixel_count: 0,
        full_pixel_count: 0,
        partial_pixel_count: 0,
        coverage_histogram: [0; MATTE_COVERAGE_HISTOGRAM_BUCKETS],
        left: u32::MAX,
        top: u32::MAX,
        right: 0,
        bottom: 0,
        coverage_sum: 0,
        weighted_x: 0,
        weighted_y: 0,
    };
    let (pixels, _) = coverage.pixels.as_chunks::<4>();
    let mut samples = pixels.iter();
    for y in 0..coverage.height {
        for x in 0..coverage.width {
            let &[code, green, blue, alpha] =
                samples
                    .next()
                    .ok_or(MatteCoverageError::ArithmeticOverflow {
                        operation: "pixel buffer length",
                    })?;
            if alpha != 255 {
                return Err(MatteCoverageError::AlphaNotOpaque {
                    x,
                    y,
                    observed: alpha,
                    allowed: 255,
                });
            }
            if green != code || blue != code {
                return Err(MatteCoverageError::NotGrey {
                    x,
                    y,
                    red: code,
                    green,
                    blue,
                    allowed: "red, green, and blue must be equal",
                });
            }
            scan.coverage_histogram[usize::from(code >> 4)] += 1;
            if code == 0 {
                continue;
            }
            scan.covered_pixel_count += 1;
            if code == 255 {
                scan.full_pixel_count += 1;
            } else {
                scan.partial_pixel_count += 1;
            }
            scan.left = scan.left.min(x);
            scan.top = scan.top.min(y);
            scan.right = scan.right.max(x + 1);
            scan.bottom = scan.bottom.max(y + 1);
            let weight = u128::from(code);
            scan.coverage_sum += weight;
            scan.weighted_x += weight * (u128::from(x) * 2 + 1);
            scan.weighted_y += weight * (u128::from(y) * 2 + 1);
        }
    }
    Ok(scan)
}

/// Convert a half-open pixel rectangle to a normalized basis-point rectangle,
/// flooring each start boundary and ceiling each exclusive end boundary.
fn coverage_bounding_box(
    horizontal: (u32, u32, u32),
    vertical: (u32, u32, u32),
) -> Result<NormalizedRoi, MatteCoverageError> {
    let (left, right, width) = horizontal;
    let (top, bottom, height) = vertical;
    let (x_basis_points, width_basis_points) = coverage_span(left, right, width)?;
    let (y_basis_points, height_basis_points) = coverage_span(top, bottom, height)?;
    Ok(NormalizedRoi::new(
        x_basis_points,
        y_basis_points,
        width_basis_points,
        height_basis_points,
    ))
}

/// One axis of [`coverage_bounding_box`], returning `(start, extent)`.
fn coverage_span(start: u32, end: u32, extent: u32) -> Result<(u32, u32), MatteCoverageError> {
    let scale = u64::from(SCOPE_BASIS_POINTS);
    let extent = u64::from(extent);
    let start_basis_points = u64::from(start) * scale / extent;
    let end_basis_points = (u64::from(end) * scale).div_ceil(extent);
    let overflow = MatteCoverageError::ArithmeticOverflow {
        operation: "bounding_box_basis_points",
    };
    let start_basis_points = u32::try_from(start_basis_points).map_err(|_| overflow.clone())?;
    let end_basis_points = u32::try_from(end_basis_points).map_err(|_| overflow.clone())?;
    let span = end_basis_points
        .checked_sub(start_basis_points)
        .ok_or(overflow)?;
    Ok((start_basis_points, span))
}

/// `Σ m·(2p + 1) · 5000 / (extent · Σ m)` rounded half away from zero, which
/// is `Σ m·centre / Σ m` in basis points for pixel centres `(p + 0.5)`.
fn weighted_centre(
    weighted: u128,
    coverage_sum: u128,
    extent: u32,
) -> Result<i64, MatteCoverageError> {
    let overflow = MatteCoverageError::ArithmeticOverflow {
        operation: "centroid_basis_points",
    };
    let half_scale = u128::from(SCOPE_BASIS_POINTS) / 2;
    let numerator = weighted
        .checked_mul(half_scale)
        .ok_or_else(|| overflow.clone())?;
    let denominator = coverage_sum
        .checked_mul(u128::from(extent))
        .ok_or_else(|| overflow.clone())?;
    // Every value is non-negative, so half-up rounding is half away from zero.
    let doubled_denominator = denominator.checked_mul(2).ok_or_else(|| overflow.clone())?;
    let rounded = numerator
        .checked_mul(2)
        .and_then(|doubled| doubled.checked_add(denominator))
        .ok_or_else(|| overflow.clone())?
        / doubled_denominator;
    i64::try_from(rounded).map_err(|_| overflow)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveformPeak {
    pub minimum: i16,
    pub maximum: i16,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveformData {
    pub asset: AssetId,
    /// Monotonic request generation supplied by the caller. This is runtime
    /// delivery metadata only and is deliberately excluded from the
    /// content-addressed disk cache serialization.
    #[serde(skip, default)]
    pub request_generation: u64,
    /// The requesting asset's media path. Asset ids are per-document, so
    /// with several projects open the path is the identity consumers key
    /// by. Not persisted: the disk cache is content-addressed, and the
    /// serving worker rebinds the path per request.
    #[serde(skip)]
    pub path: std::path::PathBuf,
    pub content_sha256: String,
    pub source_fps: Rational,
    pub source_frames: TimeCode,
    pub peaks: Vec<WaveformPeak>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    pub asset: AssetId,
    pub source_at: TimeCode,
    pub max_width: u32,
}

#[derive(Debug, Clone)]
pub struct ThumbnailFrame {
    pub key: ThumbnailKey,
    /// Monotonic request generation supplied by the caller. This is runtime
    /// delivery metadata only and is not part of the thumbnail cache key.
    pub request_generation: u64,
    /// See [`WaveformData::path`]: the content identity behind the id.
    pub path: std::path::PathBuf,
    pub image: Arc<RgbaImage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualRequestKind {
    Waveform,
    Thumbnail(ThumbnailKey),
}

#[derive(Debug, Clone)]
pub enum VisualAssetResult {
    Waveform(Arc<WaveformData>),
    Thumbnail(ThumbnailFrame),
    Failed {
        asset: AssetId,
        /// Monotonic request generation supplied by the caller. This remains
        /// available when a worker cannot produce a waveform or thumbnail.
        request_generation: u64,
        /// See [`WaveformData::path`]: the content identity behind the id.
        path: std::path::PathBuf,
        request: VisualRequestKind,
        message: String,
    },
}

#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportSettings {
    pub fps: Rational,
    pub resolution: (u32, u32),
    /// Colour metadata declared for the encoded delivery, and the authority
    /// for the delivery encode itself.
    ///
    /// [`Self::managed_lane`] selects the transform. On an HDR timeline use
    /// [`ColorDescription::youtube_hlg`] for HLG or a Rec.709 description
    /// for SDR. The graph and encoder share the requested bit depth.
    pub delivery_color: ColorDescription,
    pub video_codec: String,
    pub audio_codec: String,
    pub video_bitrate: u64,
    pub audio_bitrate: u64,
    /// AU3 §5.6: when `Some`, the export brings the finished master to this
    /// target before encoding. A job parameter rather than a profile fact:
    /// [`DeliveryProfile::export_settings`](crate::DeliveryProfile::export_settings)
    /// leaves it `None`, so every existing call site encodes byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub loudness_normalization: Option<LoudnessTarget>,
    /// Runtime cancellation token. Deliberately **not** serialized: it is a
    /// live handle, not a setting, and a deserialized value reconstructs a
    /// fresh, uncancelled token (CC6 §9.5).
    #[serde(skip)]
    pub cancellation: ExportCancellation,
}

/// Delivery loudness measured from decoded PCM using the ITU-R BS.1770
/// K-weighting and gating model. Decibel values use hundredths so agent and
/// project contracts remain deterministic and JSON-safe.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct AudioLoudness {
    /// Gated programme loudness. `None` means the decoded signal was silent.
    pub integrated_lufs_hundredths: Option<i32>,
    /// Highest decoded sample before loudness weighting. `None` means silence.
    pub sample_peak_dbfs_hundredths: Option<i32>,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_frames: u64,
    /// AU3 §2.1: the loudest complete 400 ms window. `None` under 400 ms or
    /// when silent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub momentary_max_lufs_hundredths: Option<i32>,
    /// AU3 §2.1: the loudest complete 3 s window. `None` under 3 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub short_term_max_lufs_hundredths: Option<i32>,
    /// AU3 §2.1: EBU Tech 3342 loudness range. `None` under two gated windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub loudness_range_lu_hundredths: Option<i32>,
    /// AU3 §2.1 / §3.6: oversampled true peak. `None` means digital silence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub true_peak_dbtp_hundredths: Option<i32>,
}

/// What the export's loudness normalization step did (AU3 §5.2).
///
/// Present only when the job asked for normalization
/// ([`ExportSettings::loudness_normalization`]); a skipped step still reports
/// its two measurements and names the reason it was skipped.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportAudioReport {
    pub target: LoudnessTarget,
    pub before: AudioLoudness,
    /// Equal to `before` when the step was skipped.
    /// `after.true_peak_dbtp_hundredths` is the pre-encode true peak.
    pub after: AudioLoudness,
    /// Sum of the passes' gains; 0 when skipped.
    pub applied_gain_hundredths: i32,
    /// 0 (skipped), 1, or 2.
    pub limiter_passes: u8,
    /// `max(0, before.true_peak + applied_gain - after.true_peak)`: how far
    /// the limiter pulled the true peak down, derived from the two meter
    /// readings. 0 when the limiter was an identity or the step was skipped.
    pub peak_reduction_hundredths: i32,
    /// `after.integrated` within `target ± tolerance`. A miss still exports
    /// (AU3 §5.6 F11): this field is what says so.
    pub on_target: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub skipped_reason: Option<String>,
}

/// What an export reports about itself beyond the written file (AU3 §5.2).
///
/// Deliberately all-optional: [`Export::export_document_reporting`]'s default
/// returns [`ExportReport::default`], which serializes to `{}`.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ExportReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub audio: Option<ExportAudioReport>,
    /// Full-frame display light on managed deliveries. Absent for legacy SDR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub programme_light: Option<Box<crate::ProgrammeLight>>,
}

/// A measurement of the written file's audio (AU3 §5.3).
///
/// Like [`DeliveryVerification`], a verification is a measurement: it never
/// moves, renames, or deletes the file.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct DeliveryAudioVerification {
    pub output_path: PathBuf,
    pub measured: AudioLoudness,
    /// The measurement lane: always 48 000.
    pub sample_rate: u32,
    /// The measurement lane: always 2.
    pub channels: u16,
    /// Decoded frames at 48 kHz; may differ from the source by AAC priming and
    /// padding (AU3 §5.8).
    pub sample_frames: u64,
    /// `settings.loudness_normalization` as the job ran (AU3 §5.3): `Some`
    /// only when normalization was asked for. With `None` the verification is
    /// a reference measurement and raises nothing.
    pub target: Option<LoudnessTarget>,
    pub exceptions: Vec<AudioQcException>,
    /// No `Error`-severity exception.
    pub technical_pass: bool,
}

/// Live loudness telemetry (AU3 §3.9). Integers only; not serialized, like
/// [`MixPeaks`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoudnessSnapshot {
    pub momentary_lufs_hundredths: Option<i32>,
    pub short_term_lufs_hundredths: Option<i32>,
    pub integrated_lufs_hundredths: Option<i32>,
    pub loudness_range_lu_hundredths: Option<i32>,
    pub true_peak_dbtp_hundredths: Option<i32>,
    /// Whole seconds measured since the last reset, as of the audible position.
    pub programme_seconds: u32,
}

/// Which processing chain a mix point belongs to (AU2 §3.8).
///
/// [`AudioChain::Master`] slots exist only from AU2 Part B; Part A emits
/// [`AudioChain::Bus`] keys only.
///
/// `PartialOrd`, `Ord`, `Serialize` and `Deserialize` are on the derive list
/// because `IncidentSubject::Chain` carries an `AudioChain` and the incident
/// dedup key is ordered (`IN1b` §3.3 rule 19). `AudioBusId` already derives
/// them all, so no wrapper is needed, and `AudioChain` is serialised nowhere
/// else, so the additions move no byte. `JsonSchema` is deliberately not
/// added: `IncidentSubject` carries none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum AudioChain {
    Bus(AudioBusId),
    Master,
}

/// Post-track-stage, post-bus, and post-limiter peak telemetry (AU1 §4.1).
///
/// Telemetry, not document state: the vectors follow document order and are
/// empty whenever nothing is playing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MixPeaks {
    pub tracks: Vec<(TrackId, [f32; 2])>,
    pub buses: Vec<(AudioBusId, [f32; 2])>,
    pub master: [f32; 2],
    /// AU2 §3.8: per-node gain reduction in decibels, always `>= 0`, keyed by
    /// the owning chain and the effect's id. One entry per node with a gain
    /// computer — `audio_compressor`, `audio_ducking`, `audio_gate`, and
    /// `audio_true_peak_limiter` — in chain order.
    pub gain_reduction: Vec<(AudioChain, EffectId, f32)>,
}

/// A read-only mix level measurement request (AU1 §6.1). `None` measures the
/// whole document.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MixLevelRequest {
    /// Omitted or `null` measures the whole document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub range: Option<std::ops::Range<TimeCode>>,
}

/// Measured loudness for one track's post-track-stage stem (AU1 §6.1).
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct TrackLevels {
    pub track: TrackId,
    pub kind: TrackKind,
    pub mix: TrackMix,
    pub audible: bool,
    pub bus: Option<AudioBusId>,
    pub levels: AudioLoudness,
}

/// Measured loudness for one bus stem, after its effect chain (AU1 §6.1).
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct BusLevels {
    pub bus: AudioBusId,
    pub name: String,
    pub levels: AudioLoudness,
}

/// Per-track, per-bus, and master loudness over one project range (AU1 §6.1).
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MixLevelReport {
    pub range: std::ops::Range<TimeCode>,
    pub any_solo: bool,
    /// Every document track, in document order.
    pub tracks: Vec<TrackLevels>,
    /// Every bus, in document order.
    pub buses: Vec<BusLevels>,
    pub master: AudioLoudness,
}

/// Which mix point a spectrum measurement reads (AU2 §5.9).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum MixSpectrumPoint {
    /// The summed master, after the master chain.
    Master,
    /// One track's post-track-stage stem.
    Track(TrackId),
    /// One bus stem, after its effect chain.
    Bus(AudioBusId),
}

/// A read-only third-octave spectrum request (AU2 §5.9). `None` measures the
/// whole document.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MixSpectrumRequest {
    /// Omitted or `null` measures the whole document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub range: Option<std::ops::Range<TimeCode>>,
    pub point: MixSpectrumPoint,
}

/// One third-octave band of a spectrum measurement (AU2 §5.9).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct SpectrumBand {
    /// ISO nominal centre frequency in tenths of a hertz.
    pub center_hertz_tenths: u32,
    /// Band level in hundredths of a dBFS; `None` when the band measured
    /// silent.
    pub level_dbfs_hundredths: Option<i32>,
    /// True when the band is narrower than the analysis window's main lobe, so
    /// its reading is dominated by leakage from its neighbours (AU2 §5.9).
    pub window_limited: bool,
}

/// The measured third-octave spectrum of one mix point (AU2 §5.9).
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MixSpectrumReport {
    pub range: std::ops::Range<TimeCode>,
    pub point: MixSpectrumPoint,
    pub sample_rate: u32,
    pub sample_frames: u64,
    /// How many Welch segments the average covers.
    pub segments: u32,
    /// 31 ISO third-octave bands, low to high.
    pub bands: Vec<SpectrumBand>,
}

/// AU5 §3.7: learn a noise floor from one project range at one mix point.
///
/// The same shape as [`MixSpectrumRequest`] because the profile *is*
/// `mix_spectrum` with a different reduction; the three things that differ
/// are named in AU5 §3.7 rule 61 and live in media.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub struct MixNoiseProfileRequest {
    /// Omitted or `null` measures the whole document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub range: Option<std::ops::Range<TimeCode>>,
    pub point: MixSpectrumPoint,
}

/// One learned noise profile (AU5 §3.7).
///
/// `bands` is on the wire unit AU5 §3.3 rule 43 defines once — the band level
/// `band_level_hundredths` reports, carried in tenth dB, so a full-scale sine
/// reads 0 — and is exactly the 31 values `audio_denoise`'s
/// `profile_band01_tenth_db` … `profile_band31_tenth_db` rows take, low band to
/// high.
///
/// At the profile's 4 096-frame window the Hann main lobe is 46.9 Hz, so the
/// **eleven** bands from 20 Hz to 200 Hz are narrower than the lobe and their
/// readings are dominated by leakage from their neighbours. They are still
/// reported as learned: AU5 §3.3 rule 44's interpolation is what smooths them,
/// and the alternative — refusing to learn the bottom of the spectrum, which is
/// exactly where rumble lives — would be worse.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub struct NoiseProfileReport {
    pub range: std::ops::Range<TimeCode>,
    pub point: MixSpectrumPoint,
    pub sample_rate: u32,
    pub sample_frames: u64,
    /// How many analysis windows the percentile is taken over.
    pub windows: u32,
    /// 31 ISO third-octave bands, low to high, in tenth dB — exactly the
    /// values `audio_denoise`'s [`NOISE_PROFILE_PARAMETER_NAMES`](crate::NOISE_PROFILE_PARAMETER_NAMES)
    /// rows take.
    pub bands: [i32; crate::NOISE_PROFILE_BAND_COUNT],
}

/// AU5 §3.8: short-window RMS levels over one project range at one mix point.
///
/// `window_milliseconds` is `1..=1000` and `hop_milliseconds` is
/// `1..=window_milliseconds`; both are rejected outside their range **by
/// name**, so a caller learns which one it got wrong.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub struct MixWindowRequest {
    /// Omitted or `null` measures the whole document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub range: Option<std::ops::Range<TimeCode>>,
    pub point: MixSpectrumPoint,
    /// `1..=1000`.
    pub window_milliseconds: u32,
    /// `1..=window_milliseconds`.
    pub hop_milliseconds: u32,
}

/// The measured short-window RMS levels of one mix point (AU5 §3.8).
///
/// Deliberately **not** BS.1770 — no 400 ms gating block, no K-weighting —
/// which is exactly why AU4's `plan_clip_fades` wanted it.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub struct MixWindowLevelReport {
    pub range: std::ops::Range<TimeCode>,
    pub point: MixSpectrumPoint,
    pub sample_rate: u32,
    pub window_milliseconds: u32,
    pub hop_milliseconds: u32,
    /// One entry per window, in order: dBFS hundredths, or `None` for a window
    /// under `SILENCE_POWER`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(default)]
    pub windows: Vec<Option<i32>>,
}

#[derive(Debug, Clone, Default)]
pub struct ExportCancellation(Arc<AtomicBool>);

impl ExportCancellation {
    /// Propagate an abandoned inspection into the render thread and I/O.
    #[must_use]
    pub fn for_agent_request() -> Self {
        AgentCancel::current().map_or_else(Self::default, |token| Self(token.0))
    }

    /// Share the cancellation signal with a native I/O adapter.
    #[must_use]
    pub fn shared_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl PartialEq for ExportCancellation {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ExportCancellation {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportProgress {
    pub completed_frames: u64,
    pub total_frames: u64,
}

pub type ProgressSink = Sender<ExportProgress>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Paused,
    Playing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    Position(TimeCode),
    PlaybackStateChanged(PlaybackState),
    Error(MediaError),
    /// PF1 R-2: a preview-path failure carrying its job's stamp. Consumers
    /// treat it as `Error` only while the stamp is current and not superseded.
    StampedError(FrameStamp, MediaError),
}

impl MediaEvent {
    /// The error either error variant carries.
    #[must_use]
    pub fn error(&self) -> Option<&MediaError> {
        match self {
            Self::Error(error) | Self::StampedError(_, error) => Some(error),
            Self::Position(_) | Self::PlaybackStateChanged(_) => None,
        }
    }
}

/// One recognized word. Both boundaries are half-open source-frame positions
/// in the owning asset's exact frame rate. Recognizer boundaries are approximate
/// decoder alignments: an end can be one encoder frame after token emission,
/// not the measured end of speech. Frame precision does not imply acoustic accuracy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptWord {
    pub text: String,
    pub source_start: TimeCode,
    pub source_end: TimeCode,
    /// Optional stable diarization label. Local recognizer transcripts leave it
    /// unset; speaker-aware backends can populate it without changing edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

/// Derived, reproducible speech data for one media asset. This deliberately
/// does not live in `Document` or the operation journal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetTranscript {
    pub asset: AssetId,
    pub content_sha256: String,
    pub source_fps: Rational,
    pub words: Vec<TranscriptWord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptStatus {
    NotRequested,
    Queued,
    Hashing,
    /// Recognition stopped because its model is not installed. Only the person can approve
    /// the download, so this waits for them instead of running.
    AwaitingModel {
        model_id: String,
        model_name: String,
        download_bytes: u64,
    },
    DownloadingModel {
        model_name: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Transcribing {
        progress_percent: u8,
    },
    Ready(Arc<AssetTranscript>),
    NoSpeech,
    Cancelled,
    Failed(String),
}

impl TranscriptStatus {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Hashing
                | Self::DownloadingModel { .. }
                | Self::Transcribing { .. }
        )
    }
}

/// A source word mapped through a clip onto the project timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineTranscriptWord {
    pub text: String,
    pub speaker: Option<String>,
    pub asset: AssetId,
    pub track: TrackId,
    pub clip: ClipId,
    pub source_start: TimeCode,
    pub source_end: TimeCode,
    pub project_start: TimeCode,
    pub project_end: TimeCode,
}

/// A half-open silent range in one asset's exact source-frame time base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SilenceSpan {
    pub source_start: TimeCode,
    pub source_end: TimeCode,
}

/// Derived, reproducible audio-energy analysis for one media asset.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSilences {
    pub asset: AssetId,
    pub content_sha256: String,
    pub source_fps: Rational,
    pub source_frames: TimeCode,
    /// Detection threshold in hundredths of a dBFS (for example, -4000 is -40 dBFS).
    pub threshold_dbfs_hundredths: i32,
    pub window_milliseconds: u32,
    pub spans: Vec<SilenceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SilenceStatus {
    NotRequested,
    Queued,
    Hashing,
    Analyzing,
    Ready(Arc<AssetSilences>),
    NoAudio,
    Cancelled,
    Failed(String),
}

impl SilenceStatus {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Queued | Self::Hashing | Self::Analyzing)
    }
}

/// One candidate scene boundary. Confidence is stored as basis points from
/// 0.00% through 100.00% so the derived contract remains deterministic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneChange {
    pub source_frame: TimeCode,
    pub confidence_basis_points: u16,
}

/// Derived, reproducible scene-difference analysis for one media asset.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSceneChanges {
    pub asset: AssetId,
    pub content_sha256: String,
    pub source_fps: Rational,
    pub source_frames: TimeCode,
    pub proxy_width: u32,
    pub changes: Vec<SceneChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneStatus {
    NotRequested,
    Queued,
    Hashing,
    Analyzing,
    Ready(Arc<AssetSceneChanges>),
    NoVideo,
    Cancelled,
    Failed(String),
}

impl SceneStatus {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Queued | Self::Hashing | Self::Analyzing)
    }
}

/// A source silence span mapped through one clip onto project frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineSilenceSpan {
    pub asset: AssetId,
    pub track: TrackId,
    pub clip: ClipId,
    pub source_start: TimeCode,
    pub source_end: TimeCode,
    pub project_start: TimeCode,
    pub project_end: TimeCode,
}

/// A source scene boundary mapped through one clip onto a project frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineSceneChange {
    pub asset: AssetId,
    pub track: TrackId,
    pub clip: ClipId,
    pub source_frame: TimeCode,
    pub project_frame: TimeCode,
    pub confidence_basis_points: u16,
}

/// One locally detected rhythmic onset in an asset's exact source-frame grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeatMarker {
    pub source_frame: TimeCode,
    /// Relative onset strength from 0.00% through 100.00%.
    pub strength_basis_points: u16,
}

/// Derived, reproducible rhythmic analysis for one audio-capable asset.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetBeats {
    pub asset: AssetId,
    pub content_sha256: String,
    pub source_fps: Rational,
    pub source_frames: TimeCode,
    /// Robust interval estimate in thousandths of a beat per minute.
    pub estimated_bpm_milli: u32,
    pub beats: Vec<BeatMarker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeatStatus {
    NotRequested,
    Queued,
    Hashing,
    Analyzing { progress_percent: Option<u8> },
    Ready(Arc<AssetBeats>),
    NoAudio,
    Cancelled,
    Failed(String),
}

impl BeatStatus {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Queued | Self::Hashing | Self::Analyzing { .. })
    }
}

/// One source beat mapped through a real-time media clip onto project frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineBeat {
    pub asset: AssetId,
    pub track: TrackId,
    pub clip: ClipId,
    pub source_frame: TimeCode,
    pub project_frame: TimeCode,
    pub strength_basis_points: u16,
    pub estimated_bpm_milli: u32,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum AnalysisKind {
    Transcript,
    Silence,
    Scene,
    Beat,
}

impl AnalysisKind {
    pub const ALL: [Self; 4] = [Self::Transcript, Self::Silence, Self::Scene, Self::Beat];
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum AnalysisPhase {
    NotRequested,
    Queued,
    Hashing,
    Downloading,
    Analyzing,
    Ready,
    Unavailable,
    Cancelled,
    Failed,
}

/// Provider-neutral lifecycle record for one derived-media job.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct AnalysisJobStatus {
    pub asset: AssetId,
    pub kind: AnalysisKind,
    pub phase: AnalysisPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One CC1 source-colour refusal, with everything the incident layer needs to
/// classify it without re-probing and without parsing a rendered string
/// (IN1 §4.1 rule 2).
///
/// The `#[error]` attribute carries the **entire** historical sentence the two
/// nested formats used to build, minus the two label fragments `IN2B` §8 D-B4
/// removed, and the path twice, so a log reader, a screenshot and a prose
/// assertion see no change on the day the type changed underneath them
/// (IN1 §4.1 rules 2–3). The status fields are derived from the
/// carried [`crate::ColorSourceError`] accessors as trailing format arguments,
/// never by re-running the classifier.
///
/// It lives behind a `Box` in [`MediaError::SourceColorForAsset`] so
/// `MediaError` stays small enough for every `Result<_, MediaError>` in the
/// workspace; the box is what keeps `clippy::result_large_err` quiet without an
/// allow.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "managed decode for asset {asset} ({}) failed: \
managed source profile rejected for {} (assumption={assumption:?}): \
{error} [source_color={}, field={}, observed={}, allowed={}, recovery={}, \
assumption={assumption:?}, description={description:?}]. Recovery: apply an explicit \
supported source-colour override, transcode to a supported integer format, or relink to \
compatible media.",
    path.display(),
    path.display(),
    error.code(),
    error.field(),
    error.observed(),
    error.allowed_values(),
    error.recovery_action()
)]
pub struct SourceColorRefusal {
    /// The asset whose managed decode was refused.
    pub asset: AssetId,
    /// The source path involved in the refused managed decode.
    pub path: PathBuf,
    /// The typed CC1 refusal.
    pub error: crate::ColorSourceError,
    /// The exact probed description at the moment of refusal. The incident's
    /// `evidence.probed` is this value; the revert restores these bytes.
    pub description: ColorDescription,
    /// The explicit profile assumption in force at the refusal.
    pub assumption: Option<crate::ColorSourceProfileAssumption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MediaError {
    #[error("application data directory: {0}")]
    DataDirectory(String),
    #[error("unsupported_codec: {codec} is outside the supported media profile")]
    UnsupportedCodec { codec: String },
    #[error(
        "owned_media_admission_required: activate Studio to preview or analyse this project's owned media"
    )]
    MediaAdmissionRequired,
    #[error("owned_media_temporarily_unavailable: waiting for renewed snapshot read authority")]
    MediaReadTemporarilyUnavailable,
    #[error("owned_media_operation_unavailable: this operation has no certified source route")]
    OwnedMediaOperationUnavailable,
    #[error("owned_export_input_unavailable: {input} has no certified export route")]
    OwnedExportInputUnavailable { input: String },
    #[error("media operation is not implemented")]
    NotImplemented,
    #[error("media operation was cancelled")]
    Cancelled,
    /// The managed renderer cannot prove that a decoder's native format is a
    /// supported integer source surface. This remains structured so proof
    /// callers can offer a stable recovery action instead of parsing text.
    #[error(
        "unsupported_decoder_format: {reason} (path={path}, format={format}, declared_bit_depth={declared_bit_depth:?}, decoder_bit_depth={decoder_bit_depth:?})"
    )]
    UnsupportedDecoderFormat {
        /// The source path involved in the failed managed decode.
        // The error keeps an immutable path, without a platform-specific growable buffer header.
        path: Box<Path>,
        /// The `FFmpeg` pixel-format name when available.
        format: String,
        /// The declared source integer depth, if it was valid enough to read.
        declared_bit_depth: Option<u8>,
        /// The decoder's native integer depth, if it was recognized.
        decoder_bit_depth: Option<u8>,
        /// A stable human-readable reason for recovery surfaces.
        reason: String,
    },
    /// A managed delivery encode was refused with a typed colour reason.
    ///
    /// Structured rather than a `Backend(String)` so a rejection carries the
    /// same four facts a source rejection has carried since CC0 (CC6 §4.2).
    #[error(transparent)]
    DeliveryColor(#[from] crate::DeliveryColorError),
    /// Post-export delivery verification could not produce an honest
    /// measurement (CC6 §4.2).
    #[error(transparent)]
    DeliveryVerification(#[from] crate::DeliveryVerificationError),
    /// A colour QC measurement was refused with a typed reason (CC6 §3.8).
    ///
    /// [`crate::color_qc::nodes`] renders through an [`Analysis`] backend, so
    /// every refusal it raises has to travel as a `MediaError`. Carrying the
    /// [`crate::ColorQcError`] itself keeps `field`, `observed`,
    /// `allowed_values`, and `recovery_action` intact all the way to an agent
    /// or UI surface, which would otherwise have to parse the rendered
    /// message back apart to recover the code.
    ///
    /// Not `#[from]` only because `color_qc.rs` owns the hand-written
    /// `From<ColorQcError> for MediaError`, which builds exactly this variant
    /// (errata E32); `?` on a `ColorQcError` therefore keeps the typed refusal,
    /// and nothing flattens it to [`Self::Backend`] any more.
    #[error(transparent)]
    ColorQc(crate::ColorQcError),
    /// AU2 §5.9: a spectrum range shorter than two Welch segments.
    ///
    /// Typed rather than a formatted [`Self::Backend`] string so a caller can
    /// tell "the range is too short" from a backend failure and widen it.
    #[error("mix spectrum needs at least {required} sample frames; got {sample_frames}")]
    MixSpectrumRangeTooShort { sample_frames: u64, required: u64 },
    /// AU3 §2.5: a loudness range shorter than one 400 ms gating block
    /// (19 200 sample frames at 48 kHz), refused before anything is decoded.
    ///
    /// Typed like its sibling so that, after a refusal-free measurement,
    /// `integrated_lufs_hundredths == None` means the range was gated out
    /// entirely — silent — and nothing else.
    #[error("mix loudness needs at least {required} sample frames; got {sample_frames}")]
    MixLoudnessRangeTooShort { sample_frames: u64, required: u64 },
    /// A colour failure after source classification, with its render location.
    #[error("colour context: {field}={observed}, expected {allowed}{}", ColorRenderLocation::suffix(.location.as_deref()))]
    ColorContextInvalid {
        field: &'static str,
        observed: String,
        allowed: &'static str,
        location: Option<Box<ColorRenderLocation>>,
        reason: crate::ColorFailureKind,
    },
    /// CC1's typed source rejection, carried intact out of the decoder.
    ///
    /// Its `Display` is never observed on the production path: every
    /// `SourceColor` becomes a [`Self::SourceColorForAsset`] before it leaves
    /// `kinewright-media` (IN1 §4.2 rule 6), so this text may be short.
    #[error("managed source profile rejected: {0}")]
    SourceColor(#[from] crate::ColorSourceError),
    /// The same refusal with the asset, the path, the probed description and
    /// the assumption `contextual_managed_decode_error` exists to add.
    ///
    /// Boxed so the path, probed description and typed refusal stay out of
    /// every `Result<_, MediaError>` payload. `MediaError` is the workspace's
    /// shared media return type. `Display` forwards through the box to
    /// [`SourceColorRefusal`], which owns the template.
    #[error("{0}")]
    SourceColorForAsset(Box<SourceColorRefusal>),
    /// A matte proof was refused with a typed reason (`IN1b` §3.9 rule 36).
    ///
    /// Transparent, and passed through rather than flattened into
    /// [`Self::Backend`], so `recovery_code()` still answers with
    /// [`MatteProofError::code`]. The rendered text is the inner error's text
    /// verbatim: the code string is already the first token of every
    /// `#[error]` template on the inner enum.
    #[error(transparent)]
    MatteProof(MatteProofError),
    /// A coverage measurement was refused with a typed reason
    /// (`IN1b` §3.9 rule 36). Transparent for the same reason
    /// [`Self::MatteProof`] is.
    #[error(transparent)]
    MatteCoverage(MatteCoverageError),
    /// A scopes measurement was refused with a typed reason (`IN2B` §6 rule 2,
    /// d16 — the `IN1b` §3.9 rule 36 precedent, which the matte arms above
    /// are).
    ///
    /// Transparent like the matte arms, so the rendered text is the inner
    /// error's text verbatim — and [`Self::recovery_code`] answers `None`,
    /// which routes to `media_backend_unclassified` per `IN1b` §5.1 rule 11
    /// step 1.
    #[error(transparent)]
    Scope(crate::ScopeError),
    /// A LUT-store or room-tone-store failure, carried with the store's own
    /// stable code (`IN1b` §6.2 rule 4, ruling N4/CR-D1).
    ///
    /// `LutStoreErrorCode`'s eleven codes and `RoomToneStoreErrorCode`'s ten
    /// live in `kinewright-media` and used to reach this crate flattened into
    /// [`Self::Backend`], which is why the agent surface reconstructed them by
    /// hand from the rendered text (`IN1b` §12 cut item 2). This variant is the
    /// typed path: the code travels as data and
    /// [`Self::recovery_code`] answers with it.
    ///
    /// The template renders the bare `message`, with no label: `message` is
    /// the **whole rendering**, which is what lets every existing caller read
    /// it the way it read `Backend`'s `String`. The label `IN1b` §13 D-B4
    /// named is gone, removed by `IN2B` §8; IN1 §9 clause 11's template is
    /// 708 B after the removal (erratum E-B5) and the agent's served text
    /// does not move.
    #[error("{message}")]
    Store {
        /// The store's own stable code, from `LutStoreErrorCode::as_str` or
        /// `RoomToneStoreErrorCode::as_str`.
        code: &'static str,
        /// The store's own rendered refusal, without the label.
        message: String,
    },
    /// MO2 R10 (N6 R-C): a non-`Normal` blend produced a non-finite or
    /// f16-overflowing working value. The compositor fills `layer` from its
    /// sticky per-layer validity flag; the frame renderer adds the clip and
    /// project frame from its layer-to-clip mapping. Code-less, so it routes
    /// to `media_backend_unclassified` like [`Self::Backend`].
    #[error(
        "non_finite_render: layer {layer} (clip {clip:?}, frame {at:?}) blended to a non-finite or f16-overflowing working value"
    )]
    NonFiniteRender {
        /// Index into the composited bottom-to-top layer slice.
        layer: usize,
        /// The clip that layer was resolved from, when the caller knows it.
        clip: Option<ClipId>,
        /// The project frame being rendered, when the caller knows it.
        at: Option<TimeCode>,
    },
    /// MO2 R8 (review-1 B1): the render entry refused a document that
    /// violates a document invariant, disabled clips included. Boxed to keep
    /// `MediaError` small. It has no recovery code of its own: its incident
    /// delegates code and evidence to the wrapped `OpError`.
    #[error("invalid_document: {0}")]
    InvalidDocument(Box<crate::OpError>),
    #[error("{0}")]
    Backend(String),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<MediaError>() == 80);

impl MediaError {
    /// Return the machine-readable recovery code, when this error has one.
    ///
    /// `Some` for **10 of 18** variants after `IN1b` §3.9 rule 36, the
    /// N4/CR-D1 addendum, `IN2B` §6 rule 2 and MO2 R8/R10: the eight that
    /// answer `None` are `NotImplemented`, `Cancelled`, the two mix-range
    /// refusals, `Backend`, `Scope`, `NonFiniteRender` and `InvalidDocument`,
    /// and `IN1b` §5.1 rule 11 step 1 routes those to
    /// `media_backend_unclassified`.
    #[must_use]
    pub const fn recovery_code(&self) -> Option<&'static str> {
        match self {
            Self::UnsupportedCodec { .. } => Some("unsupported_codec"),
            Self::UnsupportedDecoderFormat { .. } => Some("unsupported_decoder_format"),
            Self::DeliveryColor(error) => Some(error.code()),
            Self::DeliveryVerification(error) => Some(error.code()),
            Self::ColorQc(error) => Some(error.code()),
            Self::ColorContextInvalid { .. } => Some("color_context_invalid"),
            Self::SourceColor(error) => Some(error.code()),
            Self::SourceColorForAsset(refusal) => Some(refusal.error.code()),
            Self::MatteProof(error) => Some(error.code()),
            Self::MatteCoverage(error) => Some(error.code()),
            Self::Store { code, .. } => Some(code),
            Self::OwnedExportInputUnavailable { .. } => Some("owned_export_input_unavailable"),
            Self::MediaReadTemporarilyUnavailable => Some("owned_media_temporarily_unavailable"),
            Self::MediaAdmissionRequired
            | Self::OwnedMediaOperationUnavailable
            | Self::NotImplemented
            | Self::Cancelled
            | Self::MixSpectrumRangeTooShort { .. }
            | Self::MixLoudnessRangeTooShort { .. }
            | Self::Scope(_)
            | Self::NonFiniteRender { .. }
            | Self::InvalidDocument(_)
            | Self::DataDirectory(_)
            | Self::Backend(_) => None,
        }
    }
}

/// AU4 §4.4: what a document change asks the running engine to do without
/// re-cueing.
///
/// Defined here rather than in the app because the engine's
/// `Control::UpdateAudio(LiveAudioChange, Arc<Document>)` (AU4 §3.8 rule 75)
/// carries it across the crate boundary; the app computes it from a journal
/// command and sends it, and `kinewright-media` branches on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiveAudioChange {
    /// Re-cue: this change is not one the running engine can absorb.
    #[default]
    None,
    /// `AudioMixProcessor::update_audio_mix` only.
    Mix,
    /// `AudioMixer::update_clip_shaping` only.
    ClipShaping,
    /// Both, mix first, from the same document.
    Both,
}

pub trait Playback: Send + Sync {
    fn set_document(&self, doc: Arc<Document>);
    fn request_frame(&self, t: TimeCode);
    /// Preview candidates; the consumer validates each against [`Self::stamp`].
    fn frames(&self) -> Receiver<PreviewFrame>;
    /// Non-blocking playback status stream. Implementations may coalesce ticks.
    fn events(&self) -> Receiver<MediaEvent>;
    fn play(&self, from: TimeCode);
    fn pause(&self);
    /// Seek transport and audio to an exact project frame without blocking the caller.
    fn seek(&self, to: TimeCode);
    /// Read the atomically published audio-master position.
    fn position(&self) -> TimeCode;
    /// Read the current post-limiter master output peaks for left and right.
    fn output_peaks(&self) -> [f32; 2];
    /// AU1 §4.2: per-track, per-bus, and master post-stage peaks. Empty when
    /// nothing is playing. Default: empty so test doubles need no change.
    fn mix_peaks(&self) -> MixPeaks {
        MixPeaks::default()
    }
    /// AU1 §5.3 / AU2 §5.8: apply a document that differs only in `audio_mix`
    /// (track mix, buses, master, pan law) without stopping playback; the
    /// engine re-cues instead when the declared lookahead changes. Default:
    /// `self.set_document(doc)`.
    fn update_audio_mix(&self, doc: Arc<Document>) {
        self.set_document(doc);
    }
    /// AU4 §3.8 rule 75: apply a document that differs only in clip audio
    /// shaping (`SetClipAudio`, `SetClipGainEnvelope`) without stopping
    /// playback; the engine re-cues instead when the segment layout changed.
    /// Default: `self.set_document(doc)`, so test doubles need no change.
    fn update_clip_shaping(&self, doc: Arc<Document>) {
        self.set_document(doc);
    }
    /// AU4 §3.8 rule 75 / §4.4 rule 89: apply **one** live-audio change,
    /// whichever halves it names, from **one** document.
    ///
    /// This is the method the app calls, and it is the reason
    /// `Control::UpdateAudio` carries the kind beside the document: a `Both`
    /// batch — one Mixer operation and one inspector operation inside a single
    /// coalesced gesture — must cross the control channel once, so the two
    /// halves cannot interleave with each other or with a re-cue. Sending
    /// `Mix` and then `ClipShaping` as two calls would give exactly the
    /// interleaving rule 89 forbids.
    ///
    /// Default: dispatch to the two halves, so a test double that overrides
    /// neither still behaves and a double that overrides one still sees it.
    fn update_audio(&self, change: LiveAudioChange, doc: Arc<Document>) {
        match change {
            LiveAudioChange::None => self.set_document(doc),
            LiveAudioChange::Mix => self.update_audio_mix(doc),
            LiveAudioChange::ClipShaping => self.update_clip_shaping(doc),
            LiveAudioChange::Both => {
                self.update_audio_mix(Arc::clone(&doc));
                self.update_clip_shaping(doc);
            }
        }
    }
    /// AU3 §2.2 / §3.9: the live loudness snapshot published by audible
    /// position. Default: [`LoudnessSnapshot::default`] so test doubles need
    /// no change.
    fn loudness(&self) -> LoudnessSnapshot {
        LoudnessSnapshot::default()
    }
    /// AU3 §2.2: restart the integrated, range, and true-peak measurement at
    /// the audible position. Default: nothing to reset.
    fn reset_loudness(&self) {}
    /// AU6 §13: monitor-only gain in tenth dB, applied after the master so a
    /// loudness-matched A/B hold is not a document edit. Default: ignore.
    fn set_monitor_gain_tenth_db(&self, _gain_tenth_db: i32) {}
    /// PF1 R-2: the newest transport stamp issued. Default: zero, so a double
    /// that stamps nothing shows every frame it sends.
    fn stamp(&self) -> FrameStamp {
        FrameStamp::default()
    }
    /// PF1 R-5: playback health. Default: nothing measured.
    fn stats(&self) -> PlaybackStats {
        PlaybackStats::default()
    }
    /// PF1 R-5: the frame stamped `stamp` at `at` was painted and submitted
    /// at `painted`, `expired` if playback's clock had already passed `at`
    /// at that paint; R-5 judges it by that instant (an expired paint is
    /// late, never on time). Called once per bound frame, at a later root
    /// epoch. Default: ignore.
    fn ack_presented(
        &self,
        _stamp: FrameStamp,
        _at: TimeCode,
        _painted: std::time::Instant,
        _expired: bool,
    ) {
    }
}

/// Progress checkpoints in the shared media probe, in the order they occur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeEvent {
    HashedBytes(u64),
    MetadataStarted,
}

/// A probe calls the observer synchronously. Returning false requests cancellation.
pub trait ProbeObserver {
    fn observe(&self, event: ProbeEvent) -> bool;

    /// Check cancellation while reading metadata without starting a new phase.
    fn cancelled(&self) -> bool {
        false
    }

    /// A shared latch the native I/O callback can check during an open or read.
    /// Observers with an external supervisor set it when the probe is stopped.
    fn interrupt_flag(&self) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        None
    }
}

impl ProbeObserver for () {
    fn observe(&self, _: ProbeEvent) -> bool {
        true
    }
}

/// Bounded review media on the immutable document clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFormat {
    /// Continuous picture and sound in one embedded resource.
    Mp4,
    /// The server pairs the mixer output with a timed contact sheet.
    FramesAndAudio,
}

#[derive(Debug)]
pub struct ReviewMedia {
    pub bytes: Vec<u8>,
    pub resolution: Option<(u32, u32)>,
    /// Count before AAC padding, on the 48 kHz stereo program clock.
    pub sample_frames: u64,
    /// For stills and audio, the pre-quantization stereo sample peak per
    /// covered picture frame, in whole dBFS with a -120 dBFS floor.
    pub frame_peak_dbfs: Option<Vec<i16>>,
}

impl ReviewMedia {
    /// Keep both the rendered duration and the number of compositor passes bounded.
    ///
    /// # Errors
    /// Refuses an empty, out-of-bounds or oversized interval including handles.
    pub fn validate_range(
        document: &Document,
        range: &std::ops::Range<TimeCode>,
    ) -> Result<(), MediaError> {
        if !document.fps.is_valid()
            || range.start < TimeCode::ZERO
            || range.is_empty()
            || range.end > document.duration
        {
            return Err(MediaError::Backend(
                "review must cover a nonempty range within the source or program".into(),
            ));
        }
        let frames = range.end.0 - range.start.0;
        if frames > 360
            || frames * i64::from(document.fps.denominator())
                > 6 * i64::from(document.fps.numerator())
        {
            return Err(MediaError::Backend(
                "review including handles exceeds 6 seconds or 360 frames".into(),
            ));
        }
        Ok(())
    }
}

pub trait Analysis: Send + Sync {
    /// Import a local model into the saved project's store.
    ///
    /// # Errors
    /// Refuses imports without store access or when the source is invalid.
    fn import_model(
        &self,
        _project_path: &std::path::Path,
        _source: &std::path::Path,
        _id: crate::ModelAssetId,
    ) -> Result<crate::ModelAsset, MediaError> {
        Err(MediaError::MediaAdmissionRequired)
    }

    /// Inspect the verified project copy of a previously imported model.
    ///
    /// # Errors
    /// Refuses a missing grant or an unavailable or invalid stored model.
    fn model_parts(
        &self,
        _project_path: &std::path::Path,
        _asset: &crate::ModelAsset,
    ) -> Result<Vec<String>, MediaError> {
        Err(MediaError::MediaAdmissionRequired)
    }

    /// List eligible perspective cameras in the verified project copy.
    ///
    /// # Errors
    /// Refuses a missing grant or an unavailable or invalid stored model.
    fn model_cameras(
        &self,
        _project_path: &std::path::Path,
        _asset: &crate::ModelAsset,
    ) -> Result<Vec<String>, MediaError> {
        Err(MediaError::MediaAdmissionRequired)
    }

    /// Give previews the store of the saved project these models belong to.
    fn publish_model_store(&self, _document: &Document, _project_path: &std::path::Path) {}

    /// Return the selected stream and decoded stereo frame count at 48 kHz.
    ///
    /// # Errors
    /// Refuses unadmitted, changed or unavailable recordings and cancellation.
    fn measure_recording(
        &self,
        _asset: &MediaAsset,
        _cancellation: &ExportCancellation,
    ) -> Result<(u32, u64), MediaError> {
        Err(MediaError::MediaAdmissionRequired)
    }

    /// Render a short interval without touching playback or publishing an export.
    ///
    /// # Errors
    /// Refuses unsupported backends, unadmitted media and invalid ranges.
    fn review_range(
        &self,
        _document: Arc<Document>,
        _range: std::ops::Range<TimeCode>,
        _format: ReviewFormat,
    ) -> Result<ReviewMedia, MediaError> {
        Err(MediaError::NotImplemented)
    }

    /// Inspect a media file and return its project metadata.
    ///
    /// # Errors
    ///
    /// Returns a media error when the file cannot be probed.
    fn probe(&self, path: &Path) -> Result<MediaAsset, MediaError>;

    /// Inspect through the shared probe and report checkpoints when supported.
    ///
    /// # Errors
    ///
    /// Returns the probe's error or a typed cancellation when an observer stops
    /// a probe that reports checkpoints.
    fn probe_observed(
        &self,
        path: &Path,
        _observer: &dyn ProbeObserver,
    ) -> Result<MediaAsset, MediaError> {
        self.probe(path)
    }

    /// Inspect whether the source path is currently available and, when the
    /// file can be read, compare its fingerprint with the imported identity.
    /// Stateful media backends should override this to return verified,
    /// changed, and unreadable observations rather than the conservative
    /// default.
    fn media_availability(&self, asset: &MediaAsset) -> MediaAvailabilityStatus {
        if !asset.path.is_file() {
            return MediaAvailabilityStatus {
                kind: MediaAvailabilityKind::OfflineMissing,
                observed_fingerprint: None,
                reason: Some(format!(
                    "media path is missing or not a regular file: {}",
                    asset.path.display()
                )),
            };
        }
        MediaAvailabilityStatus {
            kind: MediaAvailabilityKind::OnlineUnverified,
            observed_fingerprint: None,
            reason: Some("source identity is not available for verification".to_owned()),
        }
    }
    /// Decode a thumbnail at an exact project frame.
    ///
    /// # Errors
    ///
    /// Returns a media error when decoding or compositing fails.
    fn thumbnail_at(&self, t: TimeCode, max_w: u32) -> Result<RgbaImage, MediaError>;
    /// Decode a thumbnail against an explicit immutable document without
    /// changing the live playback document.
    ///
    /// Backends that do not maintain playback state may use the default.
    /// Stateful backends should override this method so branch proofs cannot
    /// disturb the user's monitor or transport.
    ///
    /// # Errors
    ///
    /// Returns a media error when decoding or compositing fails.
    fn thumbnail_for_document(
        &self,
        _document: Arc<Document>,
        t: TimeCode,
        max_w: u32,
    ) -> Result<RgbaImage, MediaError> {
        self.thumbnail_at(t, max_w)
    }
    /// Render one exact project frame at the document's full resolution for
    /// managed colour proof. This is intentionally separate from thumbnail
    /// rendering: proxy dimensions cannot establish full-raster conformance.
    ///
    /// Stateful backends should use a branch-scoped renderer and must not
    /// mutate the live playback document or reuse a stale proxy surface.
    ///
    /// # Errors
    ///
    /// Returns a media error when the backend cannot provide a managed
    /// full-resolution proof frame.
    fn monitor_proof_for_document(
        &self,
        _document: Arc<Document>,
        _t: TimeCode,
    ) -> Result<MonitorProof, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Render one exact project frame's matte coverage for a single colour
    /// node, at the document's full resolution.
    ///
    /// Like [`Analysis::monitor_proof_for_document`] this is deliberately
    /// separate from thumbnail and monitor rendering. The backend must render
    /// the target clip in isolation, so no other layer composites over the
    /// coverage, at the document's full raster; a proxy raster cannot
    /// establish coverage conformance. The readback applies **no transfer at
    /// all**: the coverage image is `round(255 · clamp(m, 0, 1))` in every
    /// colour channel with `A = 255`, an integer quantization of a coverage
    /// scalar rather than a monitoring transform.
    ///
    /// The returned [`MatteProofMetadata::render`] is ordinary renderer
    /// provenance: [`MonitorProofRenderKind`] names the renderer
    /// implementation, not an output target, and is never extended with a
    /// matte value. The output target is stated by the matte metadata's own
    /// fields.
    ///
    /// Stateful backends must use a branch-scoped renderer and must not mutate
    /// the live playback document or reuse a stale proxy surface.
    ///
    /// # Errors
    ///
    /// Returns a media error when the backend cannot render an isolated
    /// full-resolution coverage frame. A node that is inactive or carries no
    /// matte fails typed — see [`MatteProofError`] — rather than returning a
    /// blank frame.
    fn matte_proof_for_document(
        &self,
        _document: Arc<Document>,
        _at: TimeCode,
        _clip: ClipId,
        _effect: EffectId,
    ) -> Result<MatteProof, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Render one exact project frame's composited **scene-linear** working
    /// surface at the document's full resolution (CC6 §2.2).
    ///
    /// Like [`Analysis::monitor_proof_for_document`] this is deliberately
    /// separate from thumbnail and monitor rendering, and for the same reason:
    /// proxy dimensions cannot establish full-raster conformance. It takes no
    /// scale and binds full resolution, so **no proxy working proof can be
    /// produced at all** — a QC consumer that finds
    /// `metadata.render.full_resolution == false` refuses typed rather than
    /// measuring a raster it cannot vouch for (CC6 §2.3).
    ///
    /// The readback applies **no transfer and no clamp**: values are the
    /// production `Rgba16Float` composite target's own linear light, which may
    /// be negative and may exceed `1.0`. That is the surface CC6 measures,
    /// because the delivery clamp is the only clamp in the managed pipeline
    /// and nothing downstream of it can count what it ate.
    ///
    /// Stateful backends must use a branch-scoped renderer and must not mutate
    /// the live playback document or reuse a stale proxy surface.
    ///
    /// # Errors
    ///
    /// Returns a media error when the backend cannot render an isolated
    /// full-resolution linear frame.
    fn working_proof_for_document(
        &self,
        _document: Arc<Document>,
        _at: TimeCode,
    ) -> Result<WorkingProof, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Report the HDR inputs converted to SDR in this proof render, once per
    /// asset and requested source frame, including conversions with zero counts.
    /// A truncated report still describes only the retained source frames.
    /// An empty list means no conversions ran. Backends without measurement
    /// return the ordinary proof and `None`.
    ///
    /// # Errors
    ///
    /// Returns a media error if the proof or its requested measurement fails.
    fn working_proof_with_inputs_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
    ) -> Result<(WorkingProof, Option<InputTransformEvidence>), MediaError> {
        self.working_proof_for_document(document, at)
            .map(|proof| (proof, None))
    }
    /// Render a working proof and measure the HDR stages evaluated in that
    /// same render. An empty list means no stages ran, including on SDR.
    /// Backends without measurement return the ordinary proof and `None`.
    ///
    /// # Errors
    ///
    /// Returns a media error if the proof or its requested measurement fails.
    fn working_proof_with_domains_for_document(
        &self,
        document: Arc<Document>,
        at: TimeCode,
    ) -> Result<(WorkingProof, Option<Vec<NodeDomainReport>>), MediaError> {
        self.working_proof_for_document(document, at)
            .map(|proof| (proof, None))
    }
    /// Decode a finished delivery encode and compare it against a freshly
    /// rendered delivery reference (CC6 §6.1).
    ///
    /// The implementation decodes through the crate's own bindings-based
    /// decoder in one seek-based pass over a bounded, deterministic frame
    /// sample; probes the written file's tags; measures the decoded file's
    /// **native** `Y'CbCr` planes; and compares against the per-lane budgets the
    /// request carries. It is a measurement: it must never move, rename, or
    /// delete the encode it just read.
    ///
    /// # Errors
    ///
    /// Returns a media error when the output cannot be decoded, a sampled
    /// reference render is not full-resolution, or the decoded frame count
    /// disagrees with the document's implied count.
    fn verify_delivery_output(
        &self,
        _document: Arc<Document>,
        _path: &Path,
        _settings: &ExportSettings,
        _request: DeliveryVerificationRequest,
    ) -> Result<DeliveryVerification, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Look up rendered light for a complete export of this document and job.
    /// Run on a worker. A candidate hit can require reading source files.
    /// A missing or stale measurement yields `None`.
    ///
    /// # Errors
    /// Returns an error on cancellation, lost authority or unreadable inputs.
    fn programme_light_for_document(
        &self,
        _document: Arc<Document>,
        _settings: &ExportSettings,
    ) -> Result<Option<crate::ProgrammeLight>, MediaError> {
        Ok(None)
    }
    /// Measure the audio of a written delivery file and raise the delivery
    /// exceptions its target asks for (AU3 §5.3).
    ///
    /// `target` is the job's [`ExportSettings::loudness_normalization`]: with
    /// `None` the verification is a reference measurement with no exceptions.
    /// The file is only read.
    ///
    /// # Errors
    ///
    /// Returns a media error when the file cannot be opened, holds no audio
    /// stream, or cannot be decoded or measured.
    fn verify_delivery_audio(
        &self,
        path: &Path,
        target: Option<LoudnessTarget>,
    ) -> Result<DeliveryAudioVerification, MediaError> {
        let _ = (path, target);
        Err(MediaError::NotImplemented)
    }
    /// Queue derived speech recognition without blocking the caller. Repeated
    /// requests for the same asset are coalesced by the implementation.
    fn request_transcription(&self, asset: MediaAsset);
    /// Queue speech recognition with an optional ISO 639-1 language hint.
    /// Backends that do not support hints fall back to ordinary transcription.
    fn request_transcription_with_language(&self, asset: MediaAsset, _language: Option<&str>) {
        self.request_transcription(asset);
    }
    /// Return the latest state for an asset's derived transcript.
    ///
    /// Takes the full asset, not just its id: asset ids are per-document, so
    /// with several projects open the same id can name different files. The
    /// asset's path is the identity derived data is keyed by.
    fn transcript_status(&self, asset: &MediaAsset) -> TranscriptStatus;
    /// Return words currently audible on the timeline, optionally restricted
    /// to a half-open range of project frames.
    ///
    /// # Errors
    ///
    /// Returns a media error when timeline/source frame mapping fails.
    fn timeline_transcript(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
    ) -> Result<Vec<TimelineTranscriptWord>, MediaError>;

    /// Locate a word from the current asset transcript in the open timeline.
    /// Prefer the selected clip, then its earliest remaining placement.
    /// An index belongs to the displayed transcript, even for repeated words.
    /// Return no position if that transcript or its timing cannot be verified.
    ///
    /// # Errors
    /// Returns a media error if access or projection fails.
    fn selected_word(
        &self,
        _document: &Document,
        _transcript: &Arc<AssetTranscript>,
        _index: usize,
        _selected: Option<ClipId>,
    ) -> Result<Option<TimeCode>, MediaError> {
        Ok(None)
    }

    /// Queue windowed-RMS silence analysis without blocking the caller.
    fn request_silence_detection(&self, asset: MediaAsset);
    /// See [`Analysis::transcript_status`] for why this takes the full asset.
    fn silence_status(&self, asset: &MediaAsset) -> SilenceStatus;
    /// Return detected silence spans mapped into project time.
    ///
    /// # Errors
    ///
    /// Returns a media error when timeline/source frame mapping fails.
    fn timeline_silences(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
        minimum_source_frames: TimeCode,
    ) -> Result<Vec<TimelineSilenceSpan>, MediaError>;
    /// Queue proxy-resolution scene analysis without blocking the caller.
    fn request_scene_detection(&self, asset: MediaAsset);
    /// See [`Analysis::transcript_status`] for why this takes the full asset.
    fn scene_status(&self, asset: &MediaAsset) -> SceneStatus;
    /// Return scene changes mapped into project time.
    ///
    /// # Errors
    ///
    /// Returns a media error when timeline/source frame mapping fails.
    fn timeline_scene_changes(
        &self,
        document: &Document,
        range: Option<std::ops::Range<TimeCode>>,
        minimum_confidence_basis_points: u16,
    ) -> Result<Vec<TimelineSceneChange>, MediaError>;
    /// Measure a decoded source asset using the delivery loudness contract.
    ///
    /// # Errors
    ///
    /// Returns a media error when audio cannot be decoded or measured.
    fn asset_loudness(&self, _asset: &MediaAsset) -> Result<AudioLoudness, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Render the current audio graph in memory and measure its delivery loudness.
    ///
    /// # Errors
    ///
    /// Returns a media error when timeline audio cannot be rendered or measured.
    fn timeline_loudness(&self, _document: &Document) -> Result<AudioLoudness, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Measure per-track, per-bus, and master loudness over a project range
    /// through the AU1 track stage (AU1 §6.1).
    ///
    /// # Errors
    ///
    /// Returns a media error when the range is invalid or the mix cannot be
    /// rendered or measured.
    fn mix_levels(
        &self,
        _document: &Document,
        _request: &MixLevelRequest,
    ) -> Result<MixLevelReport, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Measure the third-octave spectrum of one mix point over a project
    /// range, through the real mix path (AU2 §5.9).
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::MixSpectrumRangeTooShort`] when the range holds
    /// fewer than two Welch segments, or a media error when the range is
    /// invalid or the mix cannot be rendered or measured.
    fn mix_spectrum(
        &self,
        document: &Document,
        request: &MixSpectrumRequest,
    ) -> Result<MixSpectrumReport, MediaError> {
        let _ = (document, request);
        Err(MediaError::NotImplemented)
    }
    /// Measure the post-clamp master over a project range and report the
    /// evidence-only audio QC findings (AU3 §2.4, §3.10).
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::MixLoudnessRangeTooShort`] when the clamped
    /// range holds fewer than one 400 ms gating block, or a media error when
    /// the range is invalid or the mix cannot be rendered or measured.
    fn audio_qc(
        &self,
        document: &Document,
        request: &AudioQcRequest,
    ) -> Result<AudioQcReport, MediaError> {
        let _ = (document, request);
        Err(MediaError::NotImplemented)
    }
    /// AU5 §3.7: learn a noise floor from one project range at one point,
    /// synchronously through the real mix path.
    ///
    /// The profile must describe what the *node* sees — post track gain, pan
    /// and routing, pre-chain — which an asset-domain analysis structurally
    /// cannot, so this is deliberately not a cached `AnalysisKind`.
    ///
    /// # Errors
    ///
    /// [`MediaError::NotImplemented`] by default; a range rendering fewer than
    /// `NOISE_PROFILE_MINIMUM_FRAMES` audio sample frames is refused with
    /// [`MediaError::MixLoudnessRangeTooShort`], re-spelled with the
    /// noise-profile minimum; or a media error when the range is invalid or the
    /// mix cannot be rendered.
    fn mix_noise_profile(
        &self,
        document: &Document,
        request: &MixNoiseProfileRequest,
    ) -> Result<NoiseProfileReport, MediaError> {
        let _ = (document, request);
        Err(MediaError::NotImplemented)
    }
    /// AU5 §3.8: short-window RMS levels over one project range at one point.
    ///
    /// Deliberately **not** BS.1770 — no 400 ms gating block, no K-weighting —
    /// which is exactly why `plan_clip_fades` wanted it.
    ///
    /// # Errors
    ///
    /// [`MediaError::NotImplemented`] by default;
    /// [`MediaError::MixLoudnessRangeTooShort`] for a range under one window;
    /// or a media error when the range or either millisecond argument is
    /// invalid, or the mix cannot be rendered.
    fn mix_window_levels(
        &self,
        document: &Document,
        request: &MixWindowRequest,
    ) -> Result<MixWindowLevelReport, MediaError> {
        let _ = (document, request);
        Err(MediaError::NotImplemented)
    }
    /// AU5 §3.9: measure one mix point for the three repair artefacts —
    /// percentile SNR, mains hum excess and click density — over one render.
    ///
    /// # Errors
    ///
    /// [`MediaError::NotImplemented`] by default, or a media error when the
    /// range is invalid or the mix cannot be rendered or measured.
    fn audio_repair(
        &self,
        document: &Document,
        request: &AudioRepairRequest,
    ) -> Result<AudioRepairReport, MediaError> {
        let _ = (document, request);
        Err(MediaError::NotImplemented)
    }
    /// Queue deterministic beat/onset analysis without blocking the caller.
    fn request_beat_detection(&self, _asset: MediaAsset) {}
    /// Return the latest beat-analysis state for an asset.
    fn beat_status(&self, _asset: &MediaAsset) -> BeatStatus {
        BeatStatus::NotRequested
    }
    /// Return detected beats mapped into project time.
    ///
    /// # Errors
    ///
    /// Returns a media error when timeline/source frame mapping fails.
    fn timeline_beats(
        &self,
        _document: &Document,
        _range: Option<std::ops::Range<TimeCode>>,
        _minimum_strength_basis_points: u16,
    ) -> Result<Vec<TimelineBeat>, MediaError> {
        Ok(Vec::new())
    }
    /// Find where recordings of one event fall against `reference` by their
    /// sound, in the order given. Blocks while it decodes every recording.
    ///
    /// # Errors
    ///
    /// Returns a media error when a recording cannot be decoded or the work was
    /// cancelled. A recording that does not match is an answer, not an error.
    fn match_sound(
        &self,
        _reference: &MediaAsset,
        _others: &[MediaAsset],
        _cancellation: &ExportCancellation,
    ) -> Result<Vec<crate::SoundMatch>, MediaError> {
        Err(MediaError::NotImplemented)
    }
    /// Return a uniform lifecycle view over every analysis family.
    fn analysis_jobs(&self, asset: &MediaAsset) -> Vec<AnalysisJobStatus> {
        analysis_job_statuses(self, asset)
    }
    /// Cancel all analysis owned by this session before its authority is revoked.
    fn cancel_all_analysis(&self) {}

    /// Cooperatively cancel queued or running work. Repeated cancellation is harmless.
    fn cancel_analysis(&self, _asset: &MediaAsset, _kind: AnalysisKind) -> bool {
        false
    }
    /// Queue a content-addressed waveform extraction without blocking the caller.
    fn request_waveform(&self, asset: MediaAsset, request_generation: u64) -> bool;
    /// Queue one source-frame thumbnail without blocking the caller.
    fn request_thumbnail(
        &self,
        asset: MediaAsset,
        source_at: TimeCode,
        max_width: u32,
        request_generation: u64,
    ) -> bool;
    /// Bounded stream of ready waveform and thumbnail data.
    fn visual_asset_results(&self) -> Receiver<VisualAssetResult>;
    /// Authority owning retained timeline visuals. Stateless backends return none.
    /// A revoked session returns none so callers discard its cached pixels.
    fn visual_cache_identity(&self) -> Option<crate::LegacyMediaIdentity> {
        None
    }
    /// Return inventory for the fixed media-cache families. The default is an
    /// empty inventory for stateless test backends.
    fn cache_inventory(&self) -> MediaCacheInventory {
        MediaCacheInventory {
            families: Vec::new(),
        }
    }
    /// Clear one owned cache family. Implementations must not interpret this
    /// as permission to delete project files, source media, or model weights.
    ///
    /// # Errors
    ///
    /// Returns a media error when the cache family cannot be inspected or
    /// cleared safely, or when the implementation does not own that family.
    fn clear_cache(&self, _family: MediaCacheFamily) -> Result<MediaCacheClearResult, MediaError> {
        Err(MediaError::NotImplemented)
    }
}

/// Recheck every timeline-referenced source immediately before an export is
/// accepted or started.
///
/// The observation comes from the active [`Analysis`] backend rather than the
/// persisted document, because file availability and content identity are
/// machine-local and can change while a project is open. Only
/// [`MediaAvailabilityKind::OnlineVerified`] is accepted. In particular,
/// `OnlineUnverified` legacy sources are blocked until they have been
/// verified through import/relink, preventing a same-path replacement from
/// silently entering delivery. Audio sources use the same rule as visual
/// sources, while unused media-pool entries are excluded.
#[must_use]
pub fn export_media_preflight(
    document: &Document,
    analysis: &dyn Analysis,
) -> ExportMediaPreflightReport {
    export_media_preflight_with(document, |asset| analysis.media_availability(asset))
}

fn export_media_preflight_with(
    document: &Document,
    mut availability_for: impl FnMut(&MediaAsset) -> MediaAvailabilityStatus,
) -> ExportMediaPreflightReport {
    let mut checked_assets = Vec::new();
    let mut issues = Vec::new();
    for asset in document.timeline_referenced_media_assets() {
        checked_assets.push(asset.id);
        let availability = availability_for(asset);
        if availability.kind != MediaAvailabilityKind::OnlineVerified {
            issues.push(ExportMediaPreflightIssue {
                asset: asset.id,
                asset_name: asset.name.clone(),
                availability,
            });
        }
    }
    ExportMediaPreflightReport {
        checked_assets,
        issues,
    }
}

fn analysis_job_statuses<A: Analysis + ?Sized>(
    analysis: &A,
    asset: &MediaAsset,
) -> Vec<AnalysisJobStatus> {
    vec![
        transcript_job_status(asset.id, analysis.transcript_status(asset)),
        silence_job_status(asset.id, analysis.silence_status(asset)),
        scene_job_status(asset.id, analysis.scene_status(asset)),
        beat_job_status(asset.id, analysis.beat_status(asset)),
    ]
}

fn job(
    asset: AssetId,
    kind: AnalysisKind,
    phase: AnalysisPhase,
    progress_percent: Option<u8>,
    error: Option<String>,
) -> AnalysisJobStatus {
    AnalysisJobStatus {
        asset,
        kind,
        phase,
        progress_percent,
        error,
    }
}

fn transcript_job_status(asset: AssetId, status: TranscriptStatus) -> AnalysisJobStatus {
    match status {
        TranscriptStatus::NotRequested => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::NotRequested,
            None,
            None,
        ),
        TranscriptStatus::Queued => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Queued,
            Some(0),
            None,
        ),
        TranscriptStatus::Hashing => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Hashing,
            None,
            None,
        ),
        TranscriptStatus::AwaitingModel { model_name, .. } => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Unavailable,
            None,
            Some(format!(
                "speech model {model_name:?} is not installed; the person must approve its download in Kinewright"
            )),
        ),
        TranscriptStatus::DownloadingModel {
            downloaded_bytes,
            total_bytes,
            ..
        } => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Downloading,
            total_bytes.and_then(|total| percent(downloaded_bytes, total)),
            None,
        ),
        TranscriptStatus::Transcribing { progress_percent } => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Analyzing,
            Some(progress_percent),
            None,
        ),
        TranscriptStatus::Ready(_) => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Ready,
            Some(100),
            None,
        ),
        TranscriptStatus::NoSpeech => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Unavailable,
            Some(100),
            None,
        ),
        TranscriptStatus::Cancelled => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Cancelled,
            None,
            None,
        ),
        TranscriptStatus::Failed(error) => job(
            asset,
            AnalysisKind::Transcript,
            AnalysisPhase::Failed,
            None,
            Some(error),
        ),
    }
}

fn silence_job_status(asset: AssetId, status: SilenceStatus) -> AnalysisJobStatus {
    let (phase, progress, error) = match status {
        SilenceStatus::NotRequested => (AnalysisPhase::NotRequested, None, None),
        SilenceStatus::Queued => (AnalysisPhase::Queued, Some(0), None),
        SilenceStatus::Hashing => (AnalysisPhase::Hashing, None, None),
        SilenceStatus::Analyzing => (AnalysisPhase::Analyzing, None, None),
        SilenceStatus::Ready(_) => (AnalysisPhase::Ready, Some(100), None),
        SilenceStatus::NoAudio => (AnalysisPhase::Unavailable, Some(100), None),
        SilenceStatus::Cancelled => (AnalysisPhase::Cancelled, None, None),
        SilenceStatus::Failed(error) => (AnalysisPhase::Failed, None, Some(error)),
    };
    job(asset, AnalysisKind::Silence, phase, progress, error)
}

fn scene_job_status(asset: AssetId, status: SceneStatus) -> AnalysisJobStatus {
    let (phase, progress, error) = match status {
        SceneStatus::NotRequested => (AnalysisPhase::NotRequested, None, None),
        SceneStatus::Queued => (AnalysisPhase::Queued, Some(0), None),
        SceneStatus::Hashing => (AnalysisPhase::Hashing, None, None),
        SceneStatus::Analyzing => (AnalysisPhase::Analyzing, None, None),
        SceneStatus::Ready(_) => (AnalysisPhase::Ready, Some(100), None),
        SceneStatus::NoVideo => (AnalysisPhase::Unavailable, Some(100), None),
        SceneStatus::Cancelled => (AnalysisPhase::Cancelled, None, None),
        SceneStatus::Failed(error) => (AnalysisPhase::Failed, None, Some(error)),
    };
    job(asset, AnalysisKind::Scene, phase, progress, error)
}

fn beat_job_status(asset: AssetId, status: BeatStatus) -> AnalysisJobStatus {
    let (phase, progress, error) = match status {
        BeatStatus::NotRequested => (AnalysisPhase::NotRequested, None, None),
        BeatStatus::Queued => (AnalysisPhase::Queued, Some(0), None),
        BeatStatus::Hashing => (AnalysisPhase::Hashing, None, None),
        BeatStatus::Analyzing { progress_percent } => {
            (AnalysisPhase::Analyzing, progress_percent, None)
        }
        BeatStatus::Ready(_) => (AnalysisPhase::Ready, Some(100), None),
        BeatStatus::NoAudio => (AnalysisPhase::Unavailable, Some(100), None),
        BeatStatus::Cancelled => (AnalysisPhase::Cancelled, None, None),
        BeatStatus::Failed(error) => (AnalysisPhase::Failed, None, Some(error)),
    };
    job(asset, AnalysisKind::Beat, phase, progress, error)
}

fn percent(value: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    Some(u8::try_from(value.saturating_mul(100).saturating_div(total).min(100)).unwrap_or(100))
}

pub trait Export: Send + Sync {
    /// Export the current document to a media file.
    ///
    /// # Errors
    ///
    /// Returns a media error when export fails or is cancelled.
    fn export(
        &self,
        out: &Path,
        settings: ExportSettings,
        progress: ProgressSink,
    ) -> Result<(), MediaError>;

    /// Export an explicit immutable document without replacing live playback.
    ///
    /// The default preserves compatibility for stateless test backends.
    /// Stateful production backends should override it.
    ///
    /// # Errors
    ///
    /// Returns a media error when export fails or is cancelled.
    fn export_document(
        &self,
        _document: Arc<Document>,
        out: &Path,
        settings: ExportSettings,
        progress: ProgressSink,
    ) -> Result<(), MediaError> {
        self.export(out, settings, progress)
    }

    /// Export an explicit immutable document and report what the export did
    /// beyond writing the file (AU3 §5.2).
    ///
    /// The default delegates to [`Export::export_document`] and reports
    /// nothing, so a backend that performs no loudness normalization needs no
    /// change.
    ///
    /// # Errors
    ///
    /// Returns a media error when export fails or is cancelled.
    fn export_document_reporting(
        &self,
        document: Arc<Document>,
        out: &Path,
        settings: ExportSettings,
        progress: ProgressSink,
    ) -> Result<ExportReport, MediaError> {
        self.export_document(document, out, settings, progress)
            .map(|()| ExportReport::default())
    }

    /// Write one clip as numbered PNG files with transparency into `folder`,
    /// which appears only once every file is written and checked.
    ///
    /// # Errors
    ///
    /// Returns a media error when the folder has anything in it, or the export
    /// fails or is cancelled.
    fn export_transparent(
        &self,
        _clip: &crate::IsolatedClip,
        _folder: &Path,
        _cancellation: ExportCancellation,
        _progress: ProgressSink,
    ) -> Result<crate::TransparentExportReport, MediaError> {
        Err(MediaError::Backend(
            "this media backend cannot export with transparency".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Clip, ClipContent, ColorSourceError, IncidentCode, IncidentObservation, IncidentSubject,
        MediaIncident, MediaKind, Rational, ScopeError, TimelineRevision, Track, TrackKind,
    };

    #[test]
    fn review_bounds_use_exact_time_and_include_a_frame_limit() {
        let mut doc = Document {
            fps: Rational::new(30_000, 1_001).unwrap(),
            duration: TimeCode(1_000),
            ..Document::default()
        };
        let range = |start, end| TimeCode(start)..TimeCode(end);
        assert!(ReviewMedia::validate_range(&doc, &range(821, 1_000)).is_ok());
        for bounds in [
            range(820, 1_000),
            range(999, 1_001),
            range(1, 0),
            range(-1, 0),
            range(1, 1),
        ] {
            assert!(ReviewMedia::validate_range(&doc, &bounds).is_err());
        }
        doc.fps = Rational::new(120, 1).unwrap();
        assert!(ReviewMedia::validate_range(&doc, &range(60, 420)).is_ok());
        assert!(ReviewMedia::validate_range(&doc, &range(60, 421)).is_err());
    }

    #[test]
    fn only_the_active_review_inherits_request_cancellation() {
        let token = AgentCancel::default();
        let review = token.scope(ExportCancellation::for_agent_request);
        let other = ExportCancellation::for_agent_request();
        token.cancel();
        assert!(review.is_cancelled());
        assert!(!other.is_cancelled());
    }

    /// Re-review B nit: `AgentCancel::scope` nests, and restores the
    /// enclosing token when its body unwinds, so a panicking handler never
    /// leaves its token current on a pooled thread.
    #[test]
    fn agent_cancel_scopes_nest_and_restore_on_unwind() {
        let is = |token: &AgentCancel| {
            AgentCancel::current().is_some_and(|current| Arc::ptr_eq(&current.0, &token.0))
        };
        let (outer, inner) = (AgentCancel::default(), AgentCancel::default());
        assert!(AgentCancel::current().is_none());
        outer.scope(|| {
            assert!(is(&outer));
            inner.scope(|| assert!(is(&inner), "the inner scope"));
            assert!(is(&outer), "restored after the inner scope");
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                inner.scope(|| panic!("the handler panicked"));
            }));
            assert!(unwound.is_err());
            assert!(is(&outer), "restored by the unwind");
        });
        assert!(AgentCancel::current().is_none(), "none outside");
    }

    /// IN1 §9 clause 11's template: the rendered `Display` of the managed-decode
    /// failure on `in1_untagged.mp4` at `c3a5814`, with the per-run temp path
    /// replaced by `{path}` at both of its two occurrences. A rendered literal
    /// is undischargeable — every IN1 fixture lives under a unique temp stem,
    /// so the path differs per run and per operating system — and the `replace`
    /// form pins every byte that is not the path.
    const IN1_MANAGED_DECODE_REFUSAL: &str = concat!(
        r#"managed decode for asset 1 ({path}) failed: managed source profile rejected "#,
        r#"for {path} (assumption=None): source colour "#,
        r#"primaries are unknown [source_color=unknown_source_primaries, field=primaries, "#,
        r#"observed=unknown, allowed=bt709 or srgb in a supported CC1 profile, recovery=Apply "#,
        r#"an explicit supported source-colour override or relink to compatible media., "#,
        r#"assumption=None, description=ColorDescription { primaries: Unknown, transfer: "#,
        r#"Unknown, matrix: Unknown, range: Unknown, white_point: Unknown, bit_depth: Eight, "#,
        r#"confidence_basis_points: 2000, provenance: Inferred }]. Recovery: apply an explicit "#,
        r#"supported source-colour override, transcode to a supported integer format, or relink"#,
        r#" to compatible media."#,
    );

    fn in1_untagged_mp4_probe() -> ColorDescription {
        ColorDescription {
            primaries: crate::ColorPrimaries::Unknown,
            transfer: crate::ColorTransfer::Unknown,
            matrix: crate::ColorMatrix::Unknown,
            range: crate::ColorRange::Unknown,
            white_point: crate::ColorWhitePoint::Unknown,
            bit_depth: crate::ColorBitDepth::Eight,
            confidence_basis_points: 2_000,
            provenance: crate::ColorProvenance::Inferred,
        }
    }

    fn in1_every_source_colour_error() -> Vec<ColorSourceError> {
        vec![
            ColorSourceError::UnknownPrimaries,
            ColorSourceError::UnsupportedPrimaries(crate::ColorPrimaries::Bt2020),
            ColorSourceError::UnknownTransfer,
            ColorSourceError::UnsupportedTransfer(crate::ColorTransfer::Smpte2084),
            ColorSourceError::UnknownMatrix,
            ColorSourceError::UnsupportedMatrix(crate::ColorMatrix::Bt2020Ncl),
            ColorSourceError::UnknownRange,
            ColorSourceError::UnknownWhitePoint,
            ColorSourceError::UnsupportedWhitePoint(crate::ColorWhitePoint::D50),
            ColorSourceError::UnknownBitDepth,
            ColorSourceError::UnsupportedBitDepth(crate::ColorBitDepth::Float32),
            ColorSourceError::UnsupportedCombination {
                primaries: crate::ColorPrimaries::Bt709,
                transfer: crate::ColorTransfer::Srgb,
                matrix: crate::ColorMatrix::Bt709,
                range: crate::ColorRange::Limited,
            },
        ]
    }

    #[test]
    fn in1_typed_source_colour_errors_carry_their_recovery_code_through_media_error() {
        let errors = in1_every_source_colour_error();
        assert_eq!(errors.len(), 12);
        for error in errors {
            assert_eq!(
                MediaError::SourceColor(error.clone()).recovery_code(),
                Some(error.code())
            );
            assert_eq!(
                MediaError::from(error.clone()).recovery_code(),
                Some(error.code()),
                "`#[from]` must build the same variant"
            );
            assert_eq!(
                MediaError::SourceColorForAsset(Box::new(SourceColorRefusal {
                    asset: AssetId(1),
                    path: PathBuf::from("in1_untagged.mp4"),
                    error: error.clone(),
                    description: in1_untagged_mp4_probe(),
                    assumption: None,
                }))
                .recovery_code(),
                Some(error.code())
            );
        }
    }

    #[test]
    fn in1_the_asset_scoped_refusal_renders_the_historical_sentence() {
        let path = PathBuf::from("/tmp/kinewright-in1/in1_untagged.mp4");
        let error = MediaError::SourceColorForAsset(Box::new(SourceColorRefusal {
            asset: AssetId(1),
            path: path.clone(),
            error: ColorSourceError::UnknownPrimaries,
            description: in1_untagged_mp4_probe(),
            assumption: None,
        }));
        let message = error.to_string();
        assert_eq!(
            message.matches(&path.display().to_string()).count(),
            2,
            "the historical sentence interpolates the path twice"
        );
        assert_eq!(
            message.replace(&path.display().to_string(), "{path}"),
            IN1_MANAGED_DECODE_REFUSAL
        );
        assert_eq!(IN1_MANAGED_DECODE_REFUSAL.len(), 708);
    }

    /// IN2B §12 item 35, §8: no rendering, log line, audit entry or agent
    /// payload in the tree still carries the removed label, and the only
    /// occurrences left are the five kept absence asserts of §8 rule 5.
    ///
    /// The needle is built with `concat!` so this test's own source never
    /// spells the bytes it counts (S-9: a literal needle would self-match).
    /// Files under `tests/` directories count as test source wholesale; every
    /// other file splits at its `#[cfg(test)]` line.
    #[test]
    fn in2b_no_rendered_prefix_remains() {
        fn collect_rust_sources(path: &Path, paths: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(path)
                .expect("the workspace source directory reads")
                .collect::<Result<Vec<_>, _>>()
                .expect("every source entry reads")
            {
                let path = entry.path();
                if path.is_dir() {
                    collect_rust_sources(&path, paths);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    paths.push(path);
                }
            }
        }

        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = manifest
            .ancestors()
            .nth(2)
            .expect("kinewright-core lives two levels under the workspace root");
        assert!(
            root.join("Cargo.toml").is_file() && root.join("crates").is_dir(),
            "the walk starts at the workspace root, not nowhere: {}",
            root.display()
        );
        let needle = concat!("media backend error", ": ");
        let mut paths = Vec::new();
        collect_rust_sources(&root.join("crates"), &mut paths);
        paths.sort();
        assert!(
            paths.len() >= 100,
            "the test read {} files, not the tree",
            paths.len()
        );

        let mut production_hits: Vec<String> = Vec::new();
        let mut test_hits: Vec<String> = Vec::new();
        for path in &paths {
            let text = std::fs::read_to_string(path).expect("every source file reads");
            // IN1b N6's Windows lesson: match line-ending agnostically.
            let text = text.replace("\r\n", "\n");
            let normalised = path.to_string_lossy().replace('\\', "/");
            let (production_region, test_region) = if normalised.contains("/tests/") {
                ("", text.as_str())
            } else {
                match text.split_once("#[cfg(test)]") {
                    Some((head, tail)) => (head, tail),
                    None => (text.as_str(), ""),
                }
            };
            for (index, line) in production_region.lines().enumerate() {
                if line.contains(needle) {
                    production_hits.push(format!("{}:{}", normalised, index + 1));
                }
            }
            let offset = production_region.lines().count();
            for (index, line) in test_region.lines().enumerate() {
                if line.contains(needle) {
                    test_hits.push(format!("{}:{}:{line}", normalised, offset + index + 1));
                }
            }
        }
        assert!(
            production_hits.is_empty(),
            "no rendering keeps the removed label: {production_hits:?}"
        );
        assert_eq!(
            test_hits.len(),
            5,
            "exactly the five kept absence asserts name the removed label: {test_hits:?}"
        );
        for hit in &test_hits {
            assert!(
                hit.contains("assert!(!"),
                "every remaining occurrence is a kept absence assert: {hit}"
            );
        }
        for expected in [
            "kinewright-core/src/media.rs",
            "kinewright-media/src/lut.rs",
            "kinewright-media/src/lut_store.rs",
            "kinewright-media/src/room_tone_store.rs",
            "kinewright-agent/src/server.rs",
        ] {
            assert!(
                test_hits.iter().any(|hit| hit.contains(expected)),
                "the kept absence assert in {expected} still names the removed label: {test_hits:?}"
            );
        }
    }

    #[test]
    fn in1_the_boxed_refusal_keeps_media_error_small_enough_to_return_by_value() {
        // Structured source refusals stay boxed so the shared error remains small.
        // Every `Result<_, MediaError>` in the workspace stays under
        // `clippy::result_large_err`'s 128-byte threshold without an allow.
        assert!(
            std::mem::size_of::<MediaError>() <= 128,
            "MediaError is {} bytes",
            std::mem::size_of::<MediaError>()
        );
        // A deliberate 64-bit-only pin: the figure is pointer-width dependent,
        // and the inequality above is the assertion that discharges the rule.
        // It is kept so that a regrowth of the enum is reported as a number
        // rather than as a silent approach to the threshold.
        assert_eq!(std::mem::size_of::<MediaError>(), 80);
    }

    fn asset(id: u64, kind: MediaKind) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: format!("fixture-{id}.mov").into(),
            name: format!("fixture-{id}"),
            duration: TimeCode(30),
            fps: Rational::new(30, 1).unwrap(),
            kind,
            resolution: Some((1920, 1080)),
            source_fingerprint: MediaSourceFingerprint::unknown(),
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    fn media_clip(id: u64) -> Clip {
        Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(id),
            source_range: TimeCode::ZERO..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: crate::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }
    }

    fn document_with_video_audio_and_unused() -> Document {
        Document {
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(1)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(2)],
                },
            ],
            media_pool: vec![
                asset(1, MediaKind::Video),
                asset(2, MediaKind::Audio),
                asset(3, MediaKind::AudioVideo),
            ],
            duration: TimeCode(30),
            ..Document::default()
        }
    }

    fn status(kind: MediaAvailabilityKind) -> MediaAvailabilityStatus {
        MediaAvailabilityStatus {
            kind,
            observed_fingerprint: None,
            reason: Some("fixture availability".to_owned()),
        }
    }

    #[test]
    fn export_preflight_checks_only_timeline_video_and_audio_sources() {
        let document = document_with_video_audio_and_unused();
        let mut observed = Vec::new();
        let report = export_media_preflight_with(&document, |asset| {
            observed.push(asset.id);
            status(MediaAvailabilityKind::OnlineVerified)
        });

        assert!(report.export_ready());
        assert_eq!(report.checked_assets, vec![AssetId(1), AssetId(2)]);
        assert_eq!(observed, vec![AssetId(1), AssetId(2)]);
    }

    #[test]
    fn export_preflight_blocks_changed_and_legacy_unverified_sources() {
        let document = document_with_video_audio_and_unused();
        let report = export_media_preflight_with(&document, |asset| match asset.id {
            AssetId(1) => status(MediaAvailabilityKind::Changed),
            AssetId(2) => status(MediaAvailabilityKind::OnlineUnverified),
            _ => unreachable!("unused assets are not observed"),
        });

        assert!(!report.export_ready());
        assert_eq!(report.issues.len(), 2);
        assert_eq!(report.issues[0].asset, AssetId(1));
        assert_eq!(
            report.issues[0].availability.kind,
            MediaAvailabilityKind::Changed
        );
        assert_eq!(report.issues[1].asset, AssetId(2));
        assert_eq!(
            report.issues[1].availability.kind,
            MediaAvailabilityKind::OnlineUnverified
        );
        assert!(report.summary().contains("relink or recovery"));
    }

    /// A backend that implements only the trait's required methods.
    ///
    /// Its whole job is to prove that a new defaulted method — CC5's
    /// [`Analysis::matte_proof_for_document`] — cannot silently break an
    /// existing implementation and never invents a proof of its own.
    struct MinimalAnalysis {
        visual_results: Receiver<VisualAssetResult>,
    }

    impl MinimalAnalysis {
        fn new() -> Self {
            let (_sender, visual_results) = crossbeam_channel::unbounded();
            Self { visual_results }
        }
    }

    impl Analysis for MinimalAnalysis {
        fn probe(&self, _path: &Path) -> Result<MediaAsset, MediaError> {
            Err(MediaError::NotImplemented)
        }

        fn thumbnail_at(&self, _t: TimeCode, _max_w: u32) -> Result<RgbaImage, MediaError> {
            Err(MediaError::NotImplemented)
        }

        fn request_transcription(&self, _asset: MediaAsset) {}

        fn transcript_status(&self, _asset: &MediaAsset) -> TranscriptStatus {
            TranscriptStatus::NotRequested
        }

        fn timeline_transcript(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
        ) -> Result<Vec<TimelineTranscriptWord>, MediaError> {
            Ok(Vec::new())
        }

        fn request_silence_detection(&self, _asset: MediaAsset) {}

        fn silence_status(&self, _asset: &MediaAsset) -> SilenceStatus {
            SilenceStatus::NotRequested
        }

        fn timeline_silences(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_source_frames: TimeCode,
        ) -> Result<Vec<TimelineSilenceSpan>, MediaError> {
            Ok(Vec::new())
        }

        fn request_scene_detection(&self, _asset: MediaAsset) {}

        fn scene_status(&self, _asset: &MediaAsset) -> SceneStatus {
            SceneStatus::NotRequested
        }

        fn timeline_scene_changes(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_confidence_basis_points: u16,
        ) -> Result<Vec<TimelineSceneChange>, MediaError> {
            Ok(Vec::new())
        }

        fn request_waveform(&self, _asset: MediaAsset, _request_generation: u64) -> bool {
            false
        }

        fn request_thumbnail(
            &self,
            _asset: MediaAsset,
            _source_at: TimeCode,
            _max_width: u32,
            _request_generation: u64,
        ) -> bool {
            false
        }

        fn visual_asset_results(&self) -> Receiver<VisualAssetResult> {
            self.visual_results.clone()
        }
    }

    #[test]
    fn model_import_requires_store_access_by_default() {
        let analysis = MinimalAnalysis::new();
        let path = Path::new("project.kinewright");
        analysis.publish_model_store(&document_with_video_audio_and_unused(), path);
        assert_eq!(
            analysis.import_model(path, Path::new("scene.glb"), crate::ModelAssetId(1)),
            Err(MediaError::MediaAdmissionRequired)
        );
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let asset = serde_json::from_value(
            cases["AddModelAsset"]["operation"]["AddModelAsset"]["asset"].clone(),
        )
        .unwrap();
        assert_eq!(
            analysis.model_parts(path, &asset),
            Err(MediaError::MediaAdmissionRequired)
        );
        assert_eq!(
            analysis.model_cameras(path, &asset),
            Err(MediaError::MediaAdmissionRequired)
        );
    }

    /// CC5 §4.1: the matte proof is a defaulted trait method, so a backend
    /// that cannot render coverage fails typed rather than returning a frame.
    #[test]
    fn matte_proof_defaults_to_not_implemented() {
        let analysis = MinimalAnalysis::new();
        let document = Arc::new(document_with_video_audio_and_unused());

        assert_eq!(
            analysis.matte_proof_for_document(
                Arc::clone(&document),
                TimeCode::ZERO,
                ClipId(1),
                EffectId(1),
            ),
            Err(MediaError::NotImplemented)
        );
        // The monitor proof default is unchanged.
        assert_eq!(
            analysis.monitor_proof_for_document(document, TimeCode::ZERO),
            Err(MediaError::NotImplemented)
        );
    }

    /// CC6 §2.2/§6.1: the working proof and the delivery verification are
    /// defaulted trait methods, so a backend that can render neither fails
    /// typed rather than inventing a proof or a pass.
    #[test]
    fn working_proof_delivery_verification_and_audio_qc_default_to_not_implemented() {
        let analysis = MinimalAnalysis::new();
        let document = Arc::new(document_with_video_audio_and_unused());
        // AU3 §2.5: the audio QC measurement defaults the same way.
        assert_eq!(
            analysis
                .audio_qc(&document, &AudioQcRequest::default())
                .err(),
            Some(MediaError::NotImplemented)
        );
        let settings = crate::DeliveryProfile::SourceMaster.export_settings(
            &document,
            crate::DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        );

        assert_eq!(
            analysis
                .working_proof_for_document(Arc::clone(&document), TimeCode::ZERO)
                .err(),
            Some(MediaError::NotImplemented)
        );
        assert_eq!(
            analysis
                .working_proof_with_inputs_for_document(Arc::clone(&document), TimeCode::ZERO)
                .err(),
            Some(MediaError::NotImplemented)
        );
        assert_eq!(
            analysis
                .working_proof_with_domains_for_document(Arc::clone(&document), TimeCode::ZERO)
                .err(),
            Some(MediaError::NotImplemented)
        );
        assert_eq!(
            analysis
                .verify_delivery_output(
                    document,
                    Path::new("never-read.mp4"),
                    &settings,
                    crate::DeliveryVerificationRequest::new(
                        crate::DeliveryEncodeDepth::Eight,
                        settings.delivery_color.clone(),
                    ),
                )
                .err(),
            Some(MediaError::NotImplemented)
        );
    }

    /// CC6 §9.7: the two new typed delivery errors carry their own recovery
    /// codes through `MediaError`, while a backend error still carries none.
    #[test]
    fn typed_delivery_errors_carry_their_recovery_code_through_media_error() {
        let color = MediaError::from(crate::DeliveryColorError::EncoderPixelFormatUnavailable {
            observed: "yuv420p".to_owned(),
            allowed: "yuv420p10le".to_owned(),
        });
        assert_eq!(
            color.recovery_code(),
            Some("delivery_encoder_pixel_format_unavailable")
        );
        let verification =
            MediaError::from(crate::DeliveryVerificationError::PlaneOutOfContainer {
                observed: "1024".to_owned(),
                allowed: "0..=1023",
            });
        assert_eq!(
            verification.recovery_code(),
            Some("delivery_verification_plane_out_of_container")
        );
        assert_eq!(
            MediaError::Backend("opaque".to_owned()).recovery_code(),
            None
        );
        assert_eq!(MediaError::NotImplemented.recovery_code(), None);
    }

    /// CC6 §3.8: every `ColorQcError` variant survives the trip through
    /// `MediaError` with its own code, so the per-node attribution path never
    /// has to recover a typed refusal by parsing a rendered message.
    #[test]
    fn every_color_qc_refusal_keeps_its_code_through_media_error() {
        for expected in [
            crate::ColorQcError::ProxyProofRefused {
                observed: "false".to_owned(),
                allowed: "true",
            },
            crate::ColorQcError::RasterLengthMismatch {
                observed: "3".to_owned(),
                allowed: "4".to_owned(),
            },
            crate::ColorQcError::EmptyPopulation {
                observed: "0 visible pixels".to_owned(),
                allowed: "at least one",
            },
            crate::ColorQcError::NodeBudgetExceeded {
                observed: "17".to_owned(),
                allowed: "1..=16",
            },
            crate::ColorQcError::MatteRegionRasterMismatch {
                observed: "8x8".to_owned(),
                allowed: "16x16".to_owned(),
            },
            crate::ColorQcError::NodeRemovalRejected {
                clip: crate::ClipId(1),
                effect: crate::EffectId(2),
                reason: "clips are not sorted".to_owned(),
            },
        ] {
            let carried = MediaError::ColorQc(expected.clone());
            assert_eq!(carried.recovery_code(), Some(expected.code()));
            assert_eq!(carried.to_string(), expected.to_string());
            assert_eq!(carried, MediaError::ColorQc(expected));
        }
    }

    /// `IN1b` §9 clause 15: `recovery_code()` is `Some` for **9 of 15**
    /// variants after the N4/CR-D1 addendum added `Store` and `IN2B` §6 rule 2
    /// added the codeless `Scope`, both matte enums survive their `From` impls
    /// typed, and the rendered text is the inner error's text verbatim — the
    /// same code token it carried as a `Backend` string, with no wrapper label
    /// (`IN1b` §3.9 rule 36; the label itself is gone after `IN2B` §8 D-B4).
    /// The clause's own figure of 8 of 13 is amended by erratum `IN1b`-A-R12.
    #[test]
    fn in1b_matte_failures_keep_their_code_through_media_error() {
        let proof = MatteProofError::NoMatte;
        let coverage = MatteCoverageError::InvalidDimensions {
            observed: "0x0".to_owned(),
            allowed: "a non-empty raster",
        };

        let carried_proof = MediaError::from(proof.clone());
        assert_eq!(carried_proof, MediaError::MatteProof(proof.clone()));
        assert_eq!(carried_proof.recovery_code(), Some(proof.code()));
        assert_eq!(carried_proof.to_string(), proof.to_string());
        assert!(carried_proof.to_string().starts_with(proof.code()));
        assert!(!carried_proof.to_string().contains("media backend error: "));

        let carried_coverage = MediaError::from(coverage.clone());
        assert_eq!(
            carried_coverage,
            MediaError::MatteCoverage(coverage.clone())
        );
        assert_eq!(carried_coverage.recovery_code(), Some(coverage.code()));
        assert_eq!(carried_coverage.to_string(), coverage.to_string());
        assert!(carried_coverage.to_string().starts_with(coverage.code()));

        // Nine of seventeen carry a code (MO2 R8/R10 added the code-less
        // `InvalidDocument` and `NonFiniteRender`); the eight that do not are
        // the ones `IN1b` §5.1 rule 11 step 1 routes to
        // `media_backend_unclassified`.
        let every_variant = [
            MediaError::NotImplemented,
            MediaError::Cancelled,
            MediaError::UnsupportedDecoderFormat {
                path: std::path::PathBuf::new().into_boxed_path(),
                format: String::new(),
                declared_bit_depth: None,
                decoder_bit_depth: None,
                reason: String::new(),
            },
            MediaError::DeliveryColor(crate::DeliveryColorError::UnsupportedCodec {
                observed: String::new(),
                allowed: "",
            }),
            MediaError::DeliveryVerification(crate::DeliveryVerificationError::NotFullResolution {
                observed: String::new(),
                allowed: "",
            }),
            MediaError::ColorQc(crate::ColorQcError::EmptyPopulation {
                observed: String::new(),
                allowed: "",
            }),
            MediaError::MixSpectrumRangeTooShort {
                sample_frames: 1,
                required: 2,
            },
            MediaError::MixLoudnessRangeTooShort {
                sample_frames: 1,
                required: 2,
            },
            MediaError::SourceColor(crate::ColorSourceError::UnknownPrimaries),
            MediaError::SourceColorForAsset(Box::new(SourceColorRefusal {
                asset: crate::AssetId(1),
                path: std::path::PathBuf::new(),
                error: crate::ColorSourceError::UnknownPrimaries,
                description: crate::ColorDescription::unknown(),
                assumption: None,
            })),
            MediaError::MatteProof(proof),
            MediaError::MatteCoverage(coverage),
            MediaError::Scope(crate::ScopeError::EmptyFrames),
            MediaError::Store {
                code: "lut_store_root_invalid",
                message: String::new(),
            },
            MediaError::ColorContextInvalid {
                field: "peak_nits",
                observed: "0".to_owned(),
                allowed: "400..=10000",
                location: None,
                reason: crate::ColorFailureKind::Settings,
            },
            MediaError::NonFiniteRender {
                layer: 0,
                clip: None,
                at: None,
            },
            MediaError::InvalidDocument(Box::new(crate::OpError::InvalidResolution)),
            MediaError::Backend(String::new()),
        ];
        assert_eq!(every_variant.len(), 18);
        assert_eq!(
            every_variant
                .iter()
                .filter(|error| error.recovery_code().is_some())
                .count(),
            10
        );
    }

    /// `IN2B` §12 item 13 (`IN2B` §6 rule 2, d16): the scope error rides typed
    /// to unclassified.
    #[test]
    fn in2b_the_scope_error_rides_typed_to_unclassified() {
        let inner = ScopeError::EmptyFrames;
        let error = MediaError::Scope(inner.clone());
        assert_eq!(error.to_string(), inner.to_string());
        assert_eq!(error.recovery_code(), None);
        assert_eq!(MediaError::from(inner), error);
        let observation = IncidentObservation::from_media_error(
            &error,
            IncidentSubject::Project,
            TimelineRevision(1),
        );
        assert_eq!(
            observation.code,
            IncidentCode::Media(MediaIncident::BackendUnclassified)
        );
        assert_eq!(observation.code.code(), "media_backend_unclassified");
    }
}
