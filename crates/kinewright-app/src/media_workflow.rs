//! Human-facing media availability, relink, and cache controls.
//!
//! The Core document remains the source of truth for edits.  This module owns
//! the machine-local observations and the small amount of asynchronous UI
//! state needed to turn a probed replacement into exactly one
//! `RelinkAsset` operation.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{
    Analysis, AssetId, ClipContent, ClipId, ColorStage, Command, CompositeId, Document, Effect,
    EffectId, IncidentCode, IncidentEvidence, IncidentObservation, IncidentSubject, Keyframe,
    LUT_ASSET_ID_PARAMETER, LabelIncident, LutAsset, LutAssetId, LutNodeParams, MediaAsset,
    MediaAvailabilityKind, MediaAvailabilityStatus, MediaCacheClearResult, MediaCacheFamily,
    MediaCacheFamilyStatus, MediaError, MediaKind, MediaSourceFingerprint, Operation,
    RejectionIncident, RelinkCandidate, ThreePointMode, TimeCode, TimelineRevision, TrackId,
    WorkingSpace,
};
use kinewright_media::{LutAssetImport, LutStore};

use crate::{
    app::KinewrightApp,
    display_text::{DETAIL_CHARS, ROW_CHARS, copyable_label, display_text},
    project::session_index_by_id,
    theme::{self, color, space, type_size},
};

mod lut_choice;
pub(crate) use lut_choice::{LutImportChoice, lut_space_buttons};

#[derive(Debug)]
pub(crate) struct RelinkProbeResponse {
    session_id: u64,
    asset_id: AssetId,
    expected_revision: TimelineRevision,
    path: PathBuf,
    result: Result<MediaAsset, MediaError>,
}

/// A selected Source viewer revalidates a cached verified observation at most
/// once every five minutes. Availability hashes the entire source, so this
/// deliberately conservative bound prevents stale display pixels without
/// turning an open viewer into a continuous large-file hashing loop. An edit
/// click always requires a current asynchronous verification (or attaches to
/// the one already in flight for this exact source).
pub(crate) const SOURCE_VERIFIED_FRESHNESS: Duration = Duration::from_mins(5);

#[derive(Debug, Clone)]
pub(crate) struct MediaStatusResponse {
    pub(crate) session_id: u64,
    pub(crate) asset_id: AssetId,
    pub(crate) request_id: u64,
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: MediaSourceFingerprint,
    pub(crate) status: MediaAvailabilityStatus,
}
pub(crate) fn media_status_work(
    analysis: Arc<dyn Analysis>,
    asset: MediaAsset,
    session_id: u64,
    request_id: u64,
    output: std::sync::mpsc::Sender<MediaStatusResponse>,
) -> impl FnOnce() + Send + 'static {
    move || {
        let status = analysis.media_availability(&asset);
        let _ = output.send(MediaStatusResponse {
            session_id,
            asset_id: asset.id,
            request_id,
            path: asset.path,
            fingerprint: asset.source_fingerprint,
            status,
        });
    }
}

pub(crate) type CacheClearResponse = (MediaCacheFamily, Result<MediaCacheClearResult, MediaError>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingSourceEdit {
    pub(crate) session_id: u64,
    /// The timeline that was open when the person asked.
    pub(crate) timeline: CompositeId,
    pub(crate) request_id: u64,
    pub(crate) asset_id: AssetId,
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: MediaSourceFingerprint,
    pub(crate) expected_revision: TimelineRevision,
    pub(crate) selected_asset: Option<AssetId>,
    pub(crate) source_position: TimeCode,
    pub(crate) timeline_in: TimeCode,
    pub(crate) source_in: TimeCode,
    pub(crate) source_out: TimeCode,
    pub(crate) video_target: Option<TrackId>,
    pub(crate) audio_target: Option<TrackId>,
    pub(crate) mode: ThreePointMode,
}

impl PendingSourceEdit {
    #[must_use]
    pub(crate) fn matches_response(&self, response: &MediaStatusResponse) -> bool {
        self.session_id == response.session_id
            && self.request_id == response.request_id
            && self.asset_id == response.asset_id
            && self.path == response.path
            && self.fingerprint == response.fingerprint
    }
}

/// The live, ephemeral state that must remain unchanged while a human edit is
/// waiting for its mandatory source verification. This deliberately lives
/// outside the serialized document so it can be compared without constructing
/// egui widgets in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceEditContext {
    pub(crate) session_id: u64,
    pub(crate) timeline: CompositeId,
    pub(crate) asset_id: AssetId,
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: MediaSourceFingerprint,
    pub(crate) revision: TimelineRevision,
    pub(crate) selected_asset: Option<AssetId>,
    pub(crate) source_position: TimeCode,
    pub(crate) timeline_in: TimeCode,
    pub(crate) source_in: TimeCode,
    pub(crate) source_out: TimeCode,
    pub(crate) video_target: Option<TrackId>,
    pub(crate) audio_target: Option<TrackId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceEditDispatchIntent {
    pub(crate) session_id: u64,
    pub(crate) expected_revision: TimelineRevision,
    pub(crate) operation: Operation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceEditRejection {
    SupersededResponse,
    SourceNoLongerVerified,
    SourceMissing,
    SessionChanged,
    SourceSelectionChanged,
    AssetIdentityChanged,
    RevisionChanged,
    TimelinePositionChanged,
    SourcePositionChanged,
    SourceMarksChanged,
    SourceRoutesChanged,
}

impl SourceEditRejection {
    fn message(self) -> &'static str {
        match self {
            Self::SupersededResponse => {
                "Source verification was superseded before the edit could be applied"
            }
            Self::SourceNoLongerVerified => {
                "Source verification did not confirm the original online source; no edit was applied"
            }
            Self::SourceMissing => {
                "Selected source asset is no longer available; no edit was applied"
            }
            Self::SessionChanged => "Project session changed while Source was being verified",
            Self::SourceSelectionChanged => {
                "Source selection changed while Source was being verified; no edit was applied"
            }
            Self::AssetIdentityChanged => {
                "Source file identity changed while Source was being verified; no edit was applied"
            }
            Self::RevisionChanged => {
                "Timeline changed while Source was being verified; no edit was applied"
            }
            Self::TimelinePositionChanged => {
                "Program position changed while Source was being verified; no edit was applied"
            }
            Self::SourcePositionChanged => {
                "Source position changed while Source was being verified; no edit was applied"
            }
            Self::SourceMarksChanged => {
                "Source In/Out changed while Source was being verified; no edit was applied"
            }
            Self::SourceRoutesChanged => {
                "Patch destinations changed while Source was being verified; no edit was applied"
            }
        }
    }

    /// The incident code a Source-monitor refusal carries
    /// (`IN1b` §2.2 rule 8).
    const fn incident_code(self) -> IncidentCode {
        match self {
            Self::SupersededResponse
            | Self::SourceNoLongerVerified
            | Self::SourceMissing
            | Self::SessionChanged
            | Self::SourceSelectionChanged
            | Self::AssetIdentityChanged
            | Self::RevisionChanged
            | Self::TimelinePositionChanged
            | Self::SourcePositionChanged
            | Self::SourceMarksChanged
            | Self::SourceRoutesChanged => IncidentCode::Rejection(RejectionIncident::SourceEdit),
        }
    }

    /// An observation from this refusal, with the caller's subject.
    ///
    /// Evidence is `SourceEdit { reason }` over the same `&'static str` the
    /// message is, so nothing is restated: every one of the eleven messages
    /// ends "no edit was applied", which is what `Blocks` means here.
    fn incident_observation(
        self,
        subject: IncidentSubject,
        revision: TimelineRevision,
    ) -> IncidentObservation {
        IncidentObservation {
            code: self.incident_code(),
            subject,
            observed: self.message().to_owned(),
            allowed: None,
            evidence: IncidentEvidence::SourceEdit {
                reason: self.message().to_owned(),
            },
            revision,
            name: None,
            transient: false,
        }
    }
}

/// Create the single Core command that may follow a completed Source
/// revalidation. Every field is checked before this intent exists, leaving the
/// caller no fail-open route around the async boundary.
pub(crate) fn source_edit_dispatch_intent(
    pending: &PendingSourceEdit,
    response: &MediaStatusResponse,
    current: Option<&SourceEditContext>,
) -> Result<SourceEditDispatchIntent, SourceEditRejection> {
    if !pending.matches_response(response) {
        return Err(SourceEditRejection::SupersededResponse);
    }
    if response.status.kind != MediaAvailabilityKind::OnlineVerified {
        return Err(SourceEditRejection::SourceNoLongerVerified);
    }
    let Some(current) = current else {
        return Err(SourceEditRejection::SourceMissing);
    };
    if current.session_id != pending.session_id {
        return Err(SourceEditRejection::SessionChanged);
    }
    if current.selected_asset != pending.selected_asset
        || current.selected_asset != Some(pending.asset_id)
    {
        return Err(SourceEditRejection::SourceSelectionChanged);
    }
    if current.asset_id != pending.asset_id
        || current.path != pending.path
        || current.fingerprint != pending.fingerprint
    {
        return Err(SourceEditRejection::AssetIdentityChanged);
    }
    if current.revision != pending.expected_revision {
        return Err(SourceEditRejection::RevisionChanged);
    }
    if current.timeline != pending.timeline || current.timeline_in != pending.timeline_in {
        return Err(SourceEditRejection::TimelinePositionChanged);
    }
    if current.source_position != pending.source_position {
        return Err(SourceEditRejection::SourcePositionChanged);
    }
    if current.source_in != pending.source_in || current.source_out != pending.source_out {
        return Err(SourceEditRejection::SourceMarksChanged);
    }
    if current.video_target != pending.video_target || current.audio_target != pending.audio_target
    {
        return Err(SourceEditRejection::SourceRoutesChanged);
    }
    Ok(SourceEditDispatchIntent {
        session_id: pending.session_id,
        expected_revision: pending.expected_revision,
        operation: Operation::PatchedThreePointEdit {
            asset: pending.asset_id,
            source_in: Some(pending.source_in),
            source_out: Some(pending.source_out),
            timeline_in: Some(pending.timeline_in),
            timeline_out: None,
            mode: pending.mode,
            video_track: pending.video_target,
            audio_track: pending.audio_target,
        },
    })
}

/// Consume a matching pending edit exactly once. A late response from an
/// older generation cannot consume a newer edit, and a duplicate response
/// cannot produce a second dispatch intent.
pub(crate) fn take_source_edit_dispatch_intent(
    pending_edit: &mut Option<PendingSourceEdit>,
    response: &MediaStatusResponse,
    current: Option<&SourceEditContext>,
) -> Result<Option<SourceEditDispatchIntent>, SourceEditRejection> {
    let Some(pending) = pending_edit.as_ref() else {
        return Ok(None);
    };
    if !pending.matches_response(response) {
        return Ok(None);
    }
    let pending = pending_edit
        .take()
        .expect("a matching pending Source edit must still be present");
    source_edit_dispatch_intent(&pending, response, current).map(Some)
}

pub(crate) const SOURCE_EDIT_REFRESH_CANCELED_MESSAGE: &str =
    "Source edit canceled by media refresh; no edit was applied";

/// Cancel the human edit tied to a status generation before that generation
/// is invalidated. A refresh may drop the old response entirely, so waiting
/// for `handle_media_status_response` to clear this slot would leave Source
/// controls locked forever.
#[must_use]
pub(crate) fn cancel_pending_source_edit_for_session(
    pending_edit: &mut Option<PendingSourceEdit>,
    session_id: u64,
) -> bool {
    if pending_edit
        .as_ref()
        .is_some_and(|pending| pending.session_id == session_id)
    {
        pending_edit.take();
        true
    } else {
        false
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SourceMediaStatus {
    pub(crate) status: Option<MediaAvailabilityStatus>,
    pub(crate) refresh_after: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingLegacyRelink {
    pub(crate) session_id: u64,
    pub(crate) asset_id: AssetId,
    pub(crate) expected_revision: TimelineRevision,
    pub(crate) candidate: RelinkCandidate,
    pub(crate) asset_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RelinkRevisionConflict {
    pub(crate) expected: TimelineRevision,
    pub(crate) actual: TimelineRevision,
}

impl RelinkRevisionConflict {
    /// The incident code a relink revision gate carries (`IN1b` §2.2 rule 8).
    ///
    /// Declared in the app crate, which owns the trigger; the code and the
    /// class stay core's (IN1 §2.1 rule 2).
    #[allow(
        clippy::unused_self,
        reason = "`IN1b` §2.2 rule 8 declares the accessor on the value, not as \
                  an associated function; this one is a struct with no variants \
                  to match on, and the uniform shape is what lets the four \
                  out-of-core enums be read the same way"
    )]
    pub(crate) const fn incident_code(self) -> IncidentCode {
        IncidentCode::EditRevisionConflict
    }

    /// An observation from this refusal, with the caller's subject.
    ///
    /// The constructor is core's `revision_conflict`, so the evidence is
    /// `Revision { expected, actual }` and the incident is stated against the
    /// revision the document is actually on — the one the person must make the
    /// edit against now.
    pub(crate) fn incident_observation(self, subject: IncidentSubject) -> IncidentObservation {
        IncidentObservation {
            code: self.incident_code(),
            ..IncidentObservation::revision_conflict(subject, self.expected, self.actual)
        }
    }
}

/// Check the revision captured before the file picker result was probed.
/// Core repeats this gate atomically when it receives the operation.
pub(crate) fn validate_relink_revision(
    expected: TimelineRevision,
    actual: TimelineRevision,
) -> Result<(), RelinkRevisionConflict> {
    if expected == actual {
        Ok(())
    } else {
        Err(RelinkRevisionConflict { expected, actual })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelinkPreflight {
    Ready,
    NeedsLegacyConfirmation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RelinkRejection {
    CandidateUnverified,
    FingerprintMismatch {
        expected: MediaSourceFingerprint,
        candidate: MediaSourceFingerprint,
    },
}

impl RelinkRejection {
    /// The incident code a relink refusal carries (`IN1b` §2.2 rule 8).
    pub(crate) const fn incident_code(&self) -> IncidentCode {
        match self {
            Self::CandidateUnverified | Self::FingerprintMismatch { .. } => {
                IncidentCode::Rejection(RejectionIncident::Relink)
            }
        }
    }

    /// An observation from this refusal, against the asset it refused to
    /// replace — one media file that keeps refusing is one problem.
    pub(crate) fn incident_observation(
        &self,
        asset: AssetId,
        revision: TimelineRevision,
    ) -> IncidentObservation {
        IncidentObservation {
            code: self.incident_code(),
            subject: IncidentSubject::Asset(asset),
            observed: self.message(asset),
            allowed: None,
            evidence: IncidentEvidence::Relink {
                reason: self.message(asset),
            },
            revision,
            name: None,
            transient: false,
        }
    }

    pub(crate) fn message(&self, asset: AssetId) -> String {
        match self {
            Self::CandidateUnverified => format!(
                "Cannot relink asset {asset}: the replacement did not produce a verified source fingerprint"
            ),
            Self::FingerprintMismatch {
                expected,
                candidate,
            } => format!(
                "Cannot relink asset {asset}: source fingerprint mismatch (expected {}, candidate {})",
                fingerprint_summary(expected),
                fingerprint_summary(candidate)
            ),
        }
    }
}

/// Build the Core candidate from probe output while deliberately ignoring the
/// probe's generated asset id.  Relink targets the existing asset id carried by
/// the operation, so no duplicate asset can be created by this workflow.
#[must_use]
pub(crate) fn build_relink_candidate(path: PathBuf, probed: &MediaAsset) -> RelinkCandidate {
    RelinkCandidate {
        path,
        fingerprint: probed.source_fingerprint.clone(),
        kind: probed.kind,
        fps: probed.fps,
        duration: probed.duration,
        resolution: probed.resolution,
    }
}

/// Perform the UI-side identity gate before dispatching Core.  Core repeats
/// the same validation, but this gate lets the human see a useful error and
/// ensures legacy projects never silently opt into an unverified relink.
pub(crate) fn preflight_relink(
    target: &MediaAsset,
    candidate: &RelinkCandidate,
) -> Result<RelinkPreflight, RelinkRejection> {
    if !candidate.fingerprint.is_verified() {
        return Err(RelinkRejection::CandidateUnverified);
    }
    if target.source_fingerprint.is_verified() {
        if target.source_fingerprint == candidate.fingerprint {
            Ok(RelinkPreflight::Ready)
        } else {
            Err(RelinkRejection::FingerprintMismatch {
                expected: target.source_fingerprint.clone(),
                candidate: candidate.fingerprint.clone(),
            })
        }
    } else {
        Ok(RelinkPreflight::NeedsLegacyConfirmation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceDisplayState {
    Checking,
    OnlineVerified,
    OnlineUnverified,
    Offline,
    Changed,
    Unreadable,
}

impl SourceDisplayState {
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Checking => "CHECKING SOURCE…",
            Self::OnlineVerified => "ONLINE · VERIFIED",
            Self::OnlineUnverified => "ONLINE · UNVERIFIED",
            Self::Offline => "OFFLINE",
            Self::Changed => "CHANGED",
            Self::Unreadable => "UNREADABLE",
        }
    }

    #[must_use]
    pub(crate) const fn is_warning(self) -> bool {
        !matches!(self, Self::OnlineVerified)
    }

    #[must_use]
    pub(crate) const fn blocks_preview(self) -> bool {
        matches!(self, Self::Offline | Self::Changed | Self::Unreadable)
    }

    /// Source imagery and source edits require a live, identity-verified
    /// observation.  This is intentionally stricter than `blocks_preview`:
    /// Program may continue showing its current live frame while a source
    /// status check is pending or while a legacy source is unverified, but the
    /// Source viewer must never request or reuse pixels in those states.
    #[must_use]
    pub(crate) const fn allows_verified_source_access(self) -> bool {
        matches!(self, Self::OnlineVerified)
    }

    #[must_use]
    pub(crate) const fn description(self) -> &'static str {
        match self {
            Self::Checking => "Checking source availability…",
            Self::OnlineVerified => "Source is readable and matches its imported fingerprint.",
            Self::OnlineUnverified => {
                "Source is readable, but this legacy asset has no verified fingerprint."
            }
            Self::Offline => "Source file is missing. Playback will not substitute black frames.",
            Self::Changed => {
                "The file at this path changed. Relink to the original source before playback."
            }
            Self::Unreadable => {
                "The source cannot be read. Check permissions or relink to a readable file."
            }
        }
    }
}

#[must_use]
pub(crate) fn source_display_state(status: Option<&MediaAvailabilityStatus>) -> SourceDisplayState {
    status.map_or(SourceDisplayState::Checking, |status| match status.kind {
        MediaAvailabilityKind::OnlineVerified => SourceDisplayState::OnlineVerified,
        MediaAvailabilityKind::OnlineUnverified => SourceDisplayState::OnlineUnverified,
        MediaAvailabilityKind::OfflineMissing => SourceDisplayState::Offline,
        MediaAvailabilityKind::Changed => SourceDisplayState::Changed,
        MediaAvailabilityKind::Unreadable => SourceDisplayState::Unreadable,
    })
}

/// Decide whether a cached source frame is safe to display for the current
/// availability observation.  Keeping the `has_texture` part in this pure
/// helper makes the stale-texture rule explicit at the Source viewer boundary:
/// no cached texture is valid unless the current observation is verified.
#[must_use]
pub(crate) const fn should_display_source_texture(
    state: SourceDisplayState,
    has_texture: bool,
) -> bool {
    has_texture && state.allows_verified_source_access()
}

/// A forced edit revalidation is stricter than a cached verified observation:
/// even previously decoded Source pixels stay hidden until its exact response
/// arrives.
#[must_use]
pub(crate) const fn source_access_is_allowed(
    state: SourceDisplayState,
    revalidation_pending: bool,
) -> bool {
    !revalidation_pending && state.allows_verified_source_access()
}

/// Source edit eligibility is kept independent of egui so the UI and its
/// tests share the same fail-closed availability rule.  Dispatch repeats the
/// availability check against the current live status before sending Core.
#[must_use]
pub(crate) const fn source_edit_is_eligible(
    state: SourceDisplayState,
    duration: i64,
    source_in: i64,
    source_out: i64,
    route_valid: bool,
) -> bool {
    state.allows_verified_source_access()
        && duration > 0
        && source_in >= 0
        && source_out > source_in
        && source_out <= duration
        && route_valid
}

/// The forced availability generation freezes Source controls as well as the
/// image surface. This avoids a second click or a changed ephemeral context
/// while the exact edit request is being checked.
#[must_use]
pub(crate) const fn source_edit_controls_are_enabled(
    state: SourceDisplayState,
    kind: MediaKind,
    duration: i64,
    source_in: i64,
    source_out: i64,
    route_valid: bool,
    revalidation_pending: bool,
) -> bool {
    // N5 K5: stills are placed from the bin — Core's R9 refuses three-point
    // edits on them, so Source Insert/Overwrite never arms for `Image`.
    !matches!(kind, MediaKind::Image)
        && !revalidation_pending
        && source_edit_is_eligible(state, duration, source_in, source_out, route_valid)
}

#[must_use]
const fn availability_invalidates_visuals(status: &MediaAvailabilityStatus) -> bool {
    matches!(status.kind, MediaAvailabilityKind::Changed)
}

pub(crate) fn paint_source_status(ui: &mut egui::Ui, state: SourceDisplayState) {
    let status_color = if state.is_warning() {
        if state.blocks_preview() {
            color::STATUS_DANGER
        } else {
            color::STATUS_WARNING
        }
    } else {
        color::STATUS_SUCCESS
    };
    ui.colored_label(
        status_color,
        egui::RichText::new(state.label()).font(theme::semibold(type_size::CAPTION)),
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachePresentation {
    pub(crate) title: &'static str,
    pub(crate) persistence: &'static str,
    pub(crate) description: &'static str,
    pub(crate) clearable: bool,
}

#[must_use]
pub(crate) fn cache_presentation(status: &MediaCacheFamilyStatus) -> CachePresentation {
    match status.family {
        MediaCacheFamily::PreviewMemory => CachePresentation {
            title: "Preview memory",
            persistence: "Ephemeral · memory only",
            description: "Scaled decode frames used for interactive playback; no generated proxy file exists.",
            clearable: status.supported,
        },
        MediaCacheFamily::VisualAssets => CachePresentation {
            title: "Visual assets",
            persistence: "Persistent · derived cache",
            description: "Content-addressed thumbnails and waveforms; regenerable from source media.",
            clearable: status.supported,
        },
        MediaCacheFamily::DerivedAnalysis => CachePresentation {
            title: "Derived analysis",
            persistence: "Persistent · derived cache",
            description: "Content-addressed silence, scene, and beat results; regenerable from source media.",
            clearable: status.supported,
        },
        MediaCacheFamily::Transcripts => CachePresentation {
            title: "Transcripts",
            persistence: "Persistent · derived cache",
            description: "Content-addressed speech recognition results; regenerable from source media.",
            clearable: status.supported,
        },
        MediaCacheFamily::GeneratedProxy => CachePresentation {
            title: "Generated proxy",
            persistence: "Unsupported",
            description: "Kinewright does not generate proxy media files in this milestone.",
            clearable: false,
        },
    }
}

#[derive(Debug, Default)]
pub(crate) struct MediaStatusStore {
    entries: HashMap<(u64, AssetId), MediaStatusEntry>,
    pending: HashMap<(u64, AssetId, PathBuf), u64>,
    next_request_id: u64,
}

#[derive(Debug, Clone)]
struct MediaStatusEntry {
    path: PathBuf,
    fingerprint: MediaSourceFingerprint,
    status: MediaAvailabilityStatus,
    observed_at: Instant,
}

impl MediaStatusStore {
    pub(crate) fn status(
        &self,
        session_id: u64,
        asset: &MediaAsset,
    ) -> Option<MediaAvailabilityStatus> {
        self.entries
            .get(&(session_id, asset.id))
            .filter(|entry| {
                entry.path == asset.path && entry.fingerprint == asset.source_fingerprint
            })
            .map(|entry| entry.status.clone())
    }

    /// Read the Source viewer's status with a bounded verified-observation
    /// lifetime.  Only `OnlineVerified` expires automatically: failure states
    /// remain stable until refresh/relink, while the expensive success path is
    /// periodically proven again.  Expiry removes the entry before returning,
    /// so the caller paints Checking and cannot retrieve a cached texture.
    fn source_status_at(
        &mut self,
        session_id: u64,
        asset: &MediaAsset,
        now: Instant,
    ) -> SourceMediaStatus {
        let key = (session_id, asset.id);
        let Some(entry) = self.entries.get(&key) else {
            return SourceMediaStatus {
                status: None,
                refresh_after: None,
            };
        };
        if entry.path != asset.path || entry.fingerprint != asset.source_fingerprint {
            self.entries.remove(&key);
            return SourceMediaStatus {
                status: None,
                refresh_after: None,
            };
        }
        if entry.status.kind != MediaAvailabilityKind::OnlineVerified {
            return SourceMediaStatus {
                status: Some(entry.status.clone()),
                refresh_after: None,
            };
        }
        let age = now.saturating_duration_since(entry.observed_at);
        if age >= SOURCE_VERIFIED_FRESHNESS {
            self.entries.remove(&key);
            SourceMediaStatus {
                status: None,
                refresh_after: None,
            }
        } else {
            SourceMediaStatus {
                status: Some(entry.status.clone()),
                refresh_after: Some(
                    SOURCE_VERIFIED_FRESHNESS
                        .checked_sub(age)
                        .expect("verified observation age was checked against its freshness bound"),
                ),
            }
        }
    }

    fn next_request_id(&mut self) -> u64 {
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        self.next_request_id
    }

    pub(crate) fn begin(&mut self, session_id: u64, asset: &MediaAsset) -> Option<u64> {
        if self.status(session_id, asset).is_some() {
            return None;
        }
        let key = (session_id, asset.id, asset.path.clone());
        if self.pending.contains_key(&key) {
            return None;
        }
        let request_id = self.next_request_id();
        self.pending.insert(key, request_id);
        Some(request_id)
    }

    /// The sole in-flight availability generation for this exact source, if
    /// any. Edit clicks attach to this full-file check instead of spawning a
    /// second concurrent hash of the same media.
    pub(crate) fn pending_request_id(&self, session_id: u64, asset: &MediaAsset) -> Option<u64> {
        self.pending
            .get(&(session_id, asset.id, asset.path.clone()))
            .copied()
    }

    /// Start a new generation when a cached observation exists, or join an
    /// existing one for this exact source. This makes repeated clicks and
    /// display-expiry checks incapable of launching concurrent full-file
    /// hashes. When a new generation is required, the old observation is
    /// removed immediately and older responses are rejected by request id.
    pub(crate) fn begin_forced(&mut self, session_id: u64, asset: &MediaAsset) -> u64 {
        if let Some(request_id) = self.pending_request_id(session_id, asset) {
            return request_id;
        }
        self.entries.remove(&(session_id, asset.id));
        self.pending.retain(|(session, pending_asset, _), _| {
            *session != session_id || *pending_asset != asset.id
        });
        let request_id = self.next_request_id();
        self.pending
            .insert((session_id, asset.id, asset.path.clone()), request_id);
        request_id
    }

    pub(crate) fn accepts_response(
        &self,
        session_id: u64,
        asset_id: AssetId,
        path: &std::path::Path,
        request_id: u64,
    ) -> bool {
        self.pending
            .get(&(session_id, asset_id, path.to_path_buf()))
            .is_some_and(|pending_id| *pending_id == request_id)
    }

    pub(crate) fn finish(
        &mut self,
        session_id: u64,
        asset_id: AssetId,
        request_id: u64,
        path: PathBuf,
        fingerprint: MediaSourceFingerprint,
        status: MediaAvailabilityStatus,
    ) -> bool {
        self.finish_at(
            session_id,
            asset_id,
            request_id,
            path,
            fingerprint,
            status,
            Instant::now(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_at(
        &mut self,
        session_id: u64,
        asset_id: AssetId,
        request_id: u64,
        path: PathBuf,
        fingerprint: MediaSourceFingerprint,
        status: MediaAvailabilityStatus,
        observed_at: Instant,
    ) -> bool {
        if !self.accepts_response(session_id, asset_id, &path, request_id) {
            return false;
        }
        self.pending.remove(&(session_id, asset_id, path.clone()));
        self.entries.insert(
            (session_id, asset_id),
            MediaStatusEntry {
                path,
                fingerprint,
                status,
                observed_at,
            },
        );
        true
    }

    pub(crate) fn cancel_request(
        &mut self,
        session_id: u64,
        asset_id: AssetId,
        path: &std::path::Path,
        request_id: u64,
    ) {
        let key = (session_id, asset_id, path.to_path_buf());
        if self
            .pending
            .get(&key)
            .is_some_and(|pending_id| *pending_id == request_id)
        {
            self.pending.remove(&key);
        }
    }

    pub(crate) fn invalidate(&mut self, session_id: u64, asset_id: AssetId) {
        self.entries.remove(&(session_id, asset_id));
        self.pending
            .retain(|(session, asset, _), _| *session != session_id || *asset != asset_id);
    }

    pub(crate) fn remove_session(&mut self, session_id: u64) {
        self.entries
            .retain(|(session, _), _| *session != session_id);
        self.pending
            .retain(|(session, _, _), _| *session != session_id);
    }

    pub(crate) fn path_has_changed_observation(&self, path: &std::path::Path) -> bool {
        self.entries.values().any(|entry| {
            entry.path == path && matches!(entry.status.kind, MediaAvailabilityKind::Changed)
        })
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

fn fingerprint_summary(fingerprint: &MediaSourceFingerprint) -> String {
    match (&fingerprint.content_sha256, fingerprint.byte_len) {
        (Some(hash), Some(byte_len)) => format!(
            "{}… ({} bytes)",
            hash.chars().take(12).collect::<String>(),
            byte_len
        ),
        _ => "unknown".to_owned(),
    }
}

/// A successful relink establishes a fresh source observation even when the
/// restored original bytes leave the persisted path and fingerprint unchanged.
#[must_use]
pub(crate) fn media_asset_requires_refresh(
    previous: Option<&MediaAsset>,
    current: &MediaAsset,
    last_operation: Option<&Operation>,
) -> bool {
    previous.is_none_or(|previous| {
        previous.path != current.path || previous.source_fingerprint != current.source_fingerprint
    }) || matches!(
        last_operation.map(Operation::edit),
        Some(Operation::RelinkAsset { asset, .. }) if *asset == current.id
    )
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl KinewrightApp {
    pub(crate) fn choose_relink_for_asset(&mut self, asset_id: AssetId) {
        let Some(asset) = self.focused().document.asset(asset_id).cloned() else {
            // Appendix B row 79.
            self.note_label(
                LabelIncident::Media,
                IncidentSubject::Asset(asset_id),
                format!("Asset {asset_id} no longer exists"),
            );
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Media",
                &[
                    "mp4", "mov", "mkv", "webm", "avi", "wav", "mp3", "flac", "ogg", "m4a", "aac",
                    "png", "jpg", "jpeg", "webp", "bmp", "tiff",
                ],
            )
            .pick_file()
        else {
            return;
        };
        self.start_relink_probe(asset.id, path);
    }

    fn start_relink_probe(&mut self, asset_id: AssetId, path: PathBuf) {
        if self.focused().studio_host_managed() {
            self.status =
                "Relinking is unavailable in Studio until the replacement source can be admitted."
                    .into();
            return;
        }
        let session_id = self.focused().id;
        let expected_revision = self.focused().revision;
        let media = Arc::clone(&self.focused().analysis());
        let result_tx = self.relink_probe_tx.clone();
        self.relink_probe_pending = self.relink_probe_pending.saturating_add(1);
        self.status = format!("Checking replacement {}…", path.display());
        self.spawn_media_worker("kinewright-relink-probe", move || {
            let result = media.probe(&path);
            let _ = result_tx.send(RelinkProbeResponse {
                session_id,
                asset_id,
                expected_revision,
                path,
                result,
            });
        })
        .expect("failed to spawn media relink probe worker");
    }

    fn spawn_media_status_request(
        &mut self,
        session_id: u64,
        asset: &MediaAsset,
        request_id: u64,
    ) -> bool {
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.id == session_id)
        else {
            return false;
        };
        let work = media_status_work(
            project.analysis(),
            asset.clone(),
            session_id,
            request_id,
            self.media_status_tx.clone(),
        );
        if self
            .spawn_media_worker("kinewright-media-status", work)
            .is_ok()
        {
            true
        } else {
            self.media_statuses
                .cancel_request(session_id, asset.id, &asset.path, request_id);
            false
        }
    }

    pub(crate) fn ensure_media_status(
        &mut self,
        asset: &MediaAsset,
    ) -> Option<MediaAvailabilityStatus> {
        let session_id = self.focused().id;
        if let Some(status) = self.media_statuses.status(session_id, asset) {
            return Some(status);
        }
        if let Some(request_id) = self.media_statuses.begin(session_id, asset) {
            let _ = self.spawn_media_status_request(session_id, asset, request_id);
        }
        None
    }

    /// Source imagery uses a time-bounded verified observation.  Once it
    /// expires this returns Checking immediately, starts exactly one async
    /// recheck, and gives the viewer a repaint deadline for the next expiry.
    pub(crate) fn source_media_status_for_asset(
        &mut self,
        asset: &MediaAsset,
    ) -> SourceMediaStatus {
        let session_id = self.focused().id;
        let snapshot = self
            .media_statuses
            .source_status_at(session_id, asset, Instant::now());
        if snapshot.status.is_none()
            && let Some(request_id) = self.media_statuses.begin(session_id, asset)
        {
            let _ = self.spawn_media_status_request(session_id, asset, request_id);
        }
        snapshot
    }

    /// Force an availability verification for a human Source edit. If the
    /// Source viewer already has the same full verification in flight, attach
    /// the edit to that generation rather than reading the whole file twice.
    /// The caller stores the captured edit context against the returned
    /// request id and dispatches only after that exact response is accepted.
    pub(crate) fn force_source_edit_media_revalidation(
        &mut self,
        asset: &MediaAsset,
    ) -> Option<u64> {
        let session_id = self.focused().id;
        if let Some(request_id) = self.media_statuses.pending_request_id(session_id, asset) {
            return Some(request_id);
        }
        let request_id = self.media_statuses.begin_forced(session_id, asset);
        self.spawn_media_status_request(session_id, asset, request_id)
            .then_some(request_id)
    }

    pub(crate) fn queue_media_status_checks_for_project(&mut self, project_index: usize) {
        let Some(project) = self.projects.get(project_index) else {
            return;
        };
        let assets = project.document.media_pool.clone();
        for asset in assets {
            let _ = self.ensure_media_status_for_project(project_index, &asset);
        }
    }

    pub(crate) fn refresh_media_statuses_for_focused_project(&mut self) {
        self.focused_mut().models.refresh();
        let session_id = self.focused().id;
        // Appendix B row 80: the cancelled edit's own asset, read before the
        // cancel takes it.
        let cancelled_asset = self
            .pending_source_edit
            .as_ref()
            .map(|pending| pending.asset_id);
        if cancel_pending_source_edit_for_session(&mut self.pending_source_edit, session_id) {
            let subject = cancelled_asset.map_or(IncidentSubject::Project, IncidentSubject::Asset);
            self.note_label(
                LabelIncident::SourceMonitor,
                subject,
                SOURCE_EDIT_REFRESH_CANCELED_MESSAGE,
            );
        }
        let assets = self
            .focused()
            .document
            .media_pool
            .iter()
            .map(|asset| (asset.id, asset.path.clone()))
            .collect::<Vec<_>>();
        for (asset_id, path) in assets {
            self.media_statuses.invalidate(session_id, asset_id);
            self.visual_cache.invalidate_path(&path);
        }
        self.queue_media_status_checks_for_project(self.focused_project);
    }

    fn ensure_media_status_for_project(
        &mut self,
        project_index: usize,
        asset: &MediaAsset,
    ) -> Option<MediaAvailabilityStatus> {
        let project = self.projects.get(project_index)?;
        let session_id = project.id;
        if let Some(status) = self.media_statuses.status(session_id, asset) {
            return Some(status);
        }
        if let Some(request_id) = self.media_statuses.begin(session_id, asset) {
            let _ = self.spawn_media_status_request(session_id, asset, request_id);
        }
        None
    }

    pub(crate) fn media_status_for_asset(
        &mut self,
        asset: &MediaAsset,
    ) -> Option<MediaAvailabilityStatus> {
        self.ensure_media_status(asset)
    }

    #[must_use]
    pub(crate) fn source_edit_revalidation_pending(&self) -> bool {
        self.pending_source_edit.is_some()
    }

    fn source_edit_context(&self, pending: &PendingSourceEdit) -> Option<SourceEditContext> {
        let project_index = session_index_by_id(pending.session_id, &self.projects)?;
        let session = &self.projects[project_index];
        let asset = session.document.asset(pending.asset_id)?;
        Some(SourceEditContext {
            session_id: session.id,
            timeline: session.open_timeline(),
            asset_id: asset.id,
            path: asset.path.clone(),
            fingerprint: asset.source_fingerprint.clone(),
            revision: session.revision,
            selected_asset: session.selected_asset,
            source_position: session.source_position,
            timeline_in: session.position,
            source_in: session.source_in,
            source_out: session.source_out,
            video_target: session.source_video_target,
            audio_target: session.source_audio_target,
        })
    }

    fn reject_matching_pending_source_edit(
        &mut self,
        response: &MediaStatusResponse,
        message: &'static str,
    ) {
        if self
            .pending_source_edit
            .as_ref()
            .is_some_and(|pending| pending.matches_response(response))
        {
            self.pending_source_edit = None;
            // Appendix B row 81.
            self.note_label(
                LabelIncident::SourceMonitor,
                IncidentSubject::Asset(response.asset_id),
                message,
            );
        }
    }

    fn complete_pending_source_edit_revalidation(&mut self, response: &MediaStatusResponse) {
        let current = self
            .pending_source_edit
            .as_ref()
            .and_then(|pending| self.source_edit_context(pending));
        match take_source_edit_dispatch_intent(
            &mut self.pending_source_edit,
            response,
            current.as_ref(),
        ) {
            Ok(None) => {}
            // Appendix B row 82: the one typed `Source monitor` site.
            Err(rejection) => {
                let revision = self.focused().revision;
                self.note_observation(
                    rejection
                        .incident_observation(IncidentSubject::Asset(response.asset_id), revision),
                );
            }
            Ok(Some(intent)) => {
                // `Operation::incident_subject()` answers for the patch the
                // intent carries, which is the narrowest id either refusal
                // below can name (`IN1b` §3.3 rule 20).
                let subject = intent.operation.incident_subject();
                let Some(project_index) = session_index_by_id(intent.session_id, &self.projects)
                else {
                    // Appendix B row 83.
                    self.note_label(
                        LabelIncident::SourceMonitor,
                        subject,
                        "Project session closed while Source was being verified",
                    );
                    return;
                };
                if self.projects[project_index].ja1_read_only() {
                    self.status =
                        "Source edit is paused while the Studio save or recovery is resolved."
                            .into();
                    return;
                }
                let session = &mut self.projects[project_index];
                let (expected, operation) = (intent.expected_revision, intent.operation);
                let operations = crate::parent_ui::letting_go(
                    session.view(),
                    session.position,
                    vec![operation.clone()],
                );
                let command = if operations.len() == 1 {
                    Command::DoIfRevision {
                        expected,
                        operation,
                        // `IN1b` §4 rule 3: a foreign send, which does not
                        // correlate — the router's identity match leaves every
                        // outstanding apply alone when this one conflicts.
                        token: None,
                    }
                } else {
                    Command::DoBatchIfRevision {
                        expected,
                        operations,
                    }
                };
                if let Err(error) = session.send_manual_command(command) {
                    // Appendix B row 84.
                    self.note_manual_send_error(
                        error,
                        subject,
                        "Core actor stopped while applying patched source edit",
                    );
                } else {
                    self.status = format!(
                        "Applying verified Source patch at revision {}…",
                        intent.expected_revision
                    );
                }
            }
        }
    }

    fn handle_media_status_response(&mut self, response: &MediaStatusResponse) {
        if !self.media_statuses.accepts_response(
            response.session_id,
            response.asset_id,
            &response.path,
            response.request_id,
        ) {
            self.reject_matching_pending_source_edit(
                response,
                "Source verification was superseded before the edit could be applied",
            );
            return;
        }
        let Some(project_index) = session_index_by_id(response.session_id, &self.projects) else {
            self.reject_matching_pending_source_edit(
                response,
                "Project session closed while Source was being verified",
            );
            return;
        };
        let Some(asset) = self.projects[project_index]
            .document
            .asset(response.asset_id)
        else {
            self.reject_matching_pending_source_edit(
                response,
                "Selected source asset was removed while Source was being verified",
            );
            return;
        };
        if asset.path != response.path || asset.source_fingerprint != response.fingerprint {
            self.reject_matching_pending_source_edit(
                response,
                "Source file identity changed while Source was being verified",
            );
            return;
        }
        let blocked = source_display_state(Some(&response.status)).blocks_preview();
        let status_kind = response.status.kind;
        let invalidates_visuals = availability_invalidates_visuals(&response.status);
        let observed_path = response.path.clone();
        let accepted = self.media_statuses.finish(
            response.session_id,
            response.asset_id,
            response.request_id,
            response.path.clone(),
            response.fingerprint.clone(),
            response.status.clone(),
        );
        debug_assert!(accepted, "status route changed within one UI poll");
        if invalidates_visuals {
            self.visual_cache.block_path(&observed_path);
        } else if matches!(
            status_kind,
            MediaAvailabilityKind::OnlineVerified | MediaAvailabilityKind::OnlineUnverified
        ) && !self
            .media_statuses
            .path_has_changed_observation(&observed_path)
        {
            self.visual_cache
                .invalidate_and_unblock_path(&observed_path);
        }
        if blocked
            && project_index == self.focused_project
            // This response describes a locator in the manual document.
            // A Studio selection reads its own retained snapshot, even when
            // the same asset ID in the manual edit has gone offline.
            && self.focused().studio.selection.is_none()
        {
            self.recheck_loop_sources();
            if self.playhead_media_asset_id() == Some(response.asset_id) {
                self.clear_preview();
                self.playback.pause();
                self.playing = false;
            }
        }
        self.complete_pending_source_edit_revalidation(response);
    }

    fn handle_relink_probe_response(&mut self, response: RelinkProbeResponse) {
        self.relink_probe_pending = self.relink_probe_pending.saturating_sub(1);
        let Some(project_index) = session_index_by_id(response.session_id, &self.projects) else {
            return;
        };
        if let Err(conflict) = validate_relink_revision(
            response.expected_revision,
            self.projects[project_index].revision,
        ) {
            // Appendix B row 85: `edit_revision_conflict` with `Revision`
            // evidence, stated against the asset the relink was for. The
            // project's name leaves the message with the sentence it was
            // interpolated into: an incident is stated against its subject,
            // and the incident log is per-project by construction
            // (IN1 §5.1 rule 1).
            self.note_observation(
                conflict.incident_observation(IncidentSubject::Asset(response.asset_id)),
            );
            return;
        }
        let Some(target) = self.projects[project_index]
            .document
            .asset(response.asset_id)
            .cloned()
        else {
            return;
        };
        match response.result {
            Ok(probed) => {
                let candidate = build_relink_candidate(response.path, &probed);
                match preflight_relink(&target, &candidate) {
                    Ok(RelinkPreflight::Ready) => {
                        self.dispatch_relink(
                            project_index,
                            response.asset_id,
                            response.expected_revision,
                            candidate,
                            false,
                        );
                    }
                    Ok(RelinkPreflight::NeedsLegacyConfirmation) => {
                        self.pending_legacy_relink = Some(PendingLegacyRelink {
                            session_id: response.session_id,
                            asset_id: response.asset_id,
                            expected_revision: response.expected_revision,
                            candidate,
                            asset_name: target.name,
                        });
                    }
                    // Appendix B row 86.
                    Err(rejection) => {
                        let revision = self.projects[project_index].revision;
                        self.note_observation(
                            rejection.incident_observation(response.asset_id, revision),
                        );
                    }
                }
            }
            // Appendix B row 87.
            Err(error) => self.note_label(
                LabelIncident::Relink,
                IncidentSubject::Asset(response.asset_id),
                format!("Could not read replacement for {}: {error}", target.name),
            ),
        }
    }

    pub(crate) fn poll_media_workflow(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        while let Ok(response) = self.media_status_rx.try_recv() {
            changed = true;
            self.handle_media_status_response(&response);
        }

        while let Ok(response) = self.relink_probe_rx.try_recv() {
            changed = true;
            self.handle_relink_probe_response(response);
        }

        while let Ok((family, result)) = self.cache_clear_rx.try_recv() {
            changed = true;
            self.media_cache_clear_pending = None;
            match result {
                Ok(result) => {
                    self.status = format!(
                        "Cleared {} ({} removed)",
                        cache_presentation(&MediaCacheFamilyStatus {
                            family: result.family,
                            supported: result.supported,
                            root: None,
                            file_count: result.removed_file_count,
                            bytes: result.removed_bytes,
                            may_repopulate: result.may_repopulate,
                            note: result.note.clone(),
                        })
                        .title,
                        format_bytes(result.removed_bytes)
                    );
                    self.media_cache_clear_result = Some(result);
                    self.refresh_cache_inventory(ctx);
                }
                // Appendix B row 88: the cache is the project's, not an
                // asset's.
                Err(error) => self.note_label(
                    LabelIncident::MediaCache,
                    IncidentSubject::Project,
                    format!("Could not clear {family:?} cache: {error}"),
                ),
            }
        }
        if changed {
            ctx.request_repaint();
        }
    }

    fn dispatch_relink(
        &mut self,
        project_index: usize,
        asset_id: AssetId,
        expected_revision: TimelineRevision,
        candidate: RelinkCandidate,
        allow_unverified_source: bool,
    ) {
        if self.projects[project_index].studio_host_managed() {
            self.status = "Relinking is unavailable in Studio until the replacement source can be admitted. Your current source is unchanged.".into();
            return;
        }
        if self.projects[project_index].ja1_read_only() {
            self.status = "Relinking is paused while the save or recovery is resolved.".into();
            return;
        }
        let project_name = self.projects[project_index].name.clone();
        if let Err(conflict) =
            validate_relink_revision(expected_revision, self.projects[project_index].revision)
        {
            // Appendix B row 89.
            self.note_observation(conflict.incident_observation(IncidentSubject::Asset(asset_id)));
            return;
        }
        let operation = Operation::RelinkAsset {
            asset: asset_id,
            candidate,
            allow_unverified_source,
        };
        if let Err(error) =
            self.projects[project_index].send_manual_command(Command::DoIfRevision {
                expected: expected_revision,
                operation,
                // `IN1b` §4 rule 3: this send does not correlate yet.
                token: None,
            })
        {
            // Appendix B row 90.
            self.note_manual_send_error(
                error,
                IncidentSubject::Asset(asset_id),
                &format!("Core actor stopped while relinking in {project_name}"),
            );
        } else {
            self.status = format!("Relinking asset {asset_id}…");
        }
    }

    pub(crate) fn show_legacy_relink_confirmation(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_legacy_relink.as_ref() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Confirm unverified relink")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(theme::caps_label(
                    "SOURCE IDENTITY UNKNOWN",
                    color::STATUS_WARNING,
                ));
                let estimated = session_index_by_id(pending.session_id, &self.projects)
                    .is_some_and(|index| self.projects[index].document.imported_from.iter()
                        .any(|record| record.estimated_asset(pending.asset_id)));
                ui.label(if estimated {
                    format!("{} was imported without checking its original file.", pending.asset_name)
                } else {
                    format!("{} is a legacy asset without a stored source fingerprint.", pending.asset_name)
                });
                ui.label("The replacement was probed successfully, but the original bytes cannot be verified.");
                ui.add_space(space::TWO);
                let path = pending.candidate.path.to_string_lossy();
                copyable_label(ui, display_text(&["Use ", &path, "?"], ROW_CHARS), &path)
                    .on_hover_ui(|ui| { ui.label(display_text(&[&path], DETAIL_CHARS)); });
                ui.add_space(space::TWO);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new("Relink without prior verification")
                                .fill(color::ACCENT_WASH)
                                .stroke(egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER)),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm && let Some(pending) = self.pending_legacy_relink.take() {
            if let Some(project_index) = session_index_by_id(pending.session_id, &self.projects) {
                if let Err(conflict) = validate_relink_revision(
                    pending.expected_revision,
                    self.projects[project_index].revision,
                ) {
                    // Appendix B row 91.
                    self.note_observation(
                        conflict.incident_observation(IncidentSubject::Asset(pending.asset_id)),
                    );
                    return;
                }
                let Some(target) = self.projects[project_index]
                    .document
                    .asset(pending.asset_id)
                    .cloned()
                else {
                    // Appendix B row 92.
                    self.note_label(
                        LabelIncident::Relink,
                        IncidentSubject::Asset(pending.asset_id),
                        "The selected asset no longer exists",
                    );
                    return;
                };
                match preflight_relink(&target, &pending.candidate) {
                    Ok(RelinkPreflight::NeedsLegacyConfirmation) => self.dispatch_relink(
                        project_index,
                        pending.asset_id,
                        pending.expected_revision,
                        pending.candidate,
                        true,
                    ),
                    Ok(RelinkPreflight::Ready) => self.dispatch_relink(
                        project_index,
                        pending.asset_id,
                        pending.expected_revision,
                        pending.candidate,
                        false,
                    ),
                    // Appendix B row 93.
                    Err(rejection) => {
                        let revision = self.projects[project_index].revision;
                        self.note_observation(
                            rejection.incident_observation(pending.asset_id, revision),
                        );
                    }
                }
            }
        } else if cancel {
            self.pending_legacy_relink = None;
            "Relink cancelled".clone_into(&mut self.status);
        }
    }

    pub(crate) fn open_media_cache_dialog(&mut self, ctx: &egui::Context) {
        self.media_cache_dialog_open = true;
        self.media_cache_inventory = None;
        self.refresh_cache_inventory(ctx);
        self.media_cache_clear_result = None;
    }

    /// The inventory is read off the UI thread (its request can wait behind
    /// a render); the dialog reads "Reading cache inventory…" until then.
    /// Re-review B D2: only the newest refresh's reply applies; an older
    /// one completing later is discarded.
    pub(crate) fn refresh_cache_inventory(&mut self, ctx: &egui::Context) {
        self.cache_inventory_generation += 1;
        let generation = self.cache_inventory_generation;
        let media = Arc::clone(&self.focused().analysis());
        self.off_ui(
            ctx,
            move || media.cache_inventory(),
            move |app, _, inventory| {
                if app.cache_inventory_generation == generation {
                    app.media_cache_inventory = Some(inventory);
                }
            },
        );
    }

    fn clear_media_cache(&mut self, family: MediaCacheFamily) {
        if self.media_cache_clear_pending.is_some() {
            return;
        }
        let media = Arc::clone(&self.focused().analysis());
        let result_tx = self.cache_clear_tx.clone();
        self.media_cache_clear_pending = Some(family);
        self.spawn_media_worker("kinewright-cache-clear", move || {
            let result = media.clear_cache(family);
            let _ = result_tx.send((family, result));
        })
        .expect("failed to spawn cache clear worker");
    }

    pub(crate) fn show_media_cache_dialog(&mut self, ctx: &egui::Context) {
        if !self.media_cache_dialog_open {
            return;
        }
        let mut open = self.media_cache_dialog_open;
        let inventory = self.media_cache_inventory.clone();
        let pending = self.media_cache_clear_pending;
        let clear_result = self.media_cache_clear_result.clone();
        let mut requested_clear = None;
        let mut refresh = false;
        egui::Window::new("Media cache")
            .open(&mut open)
            .default_width(560.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.label("Preview and derived-media storage");
                ui.colored_label(
                    color::TEXT_MUTED,
                    "These controls never change the project document or mark it dirty.",
                );
                ui.add_space(space::TWO);
                if let Some(inventory) = inventory {
                    for status in inventory.families {
                        let presentation = cache_presentation(&status);
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(presentation.title);
                                ui.colored_label(color::TEXT_MUTED, presentation.persistence);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if presentation.clearable {
                                            let disabled = pending.is_some();
                                            if ui
                                                .add_enabled(!disabled, egui::Button::new("Clear"))
                                                .clicked()
                                            {
                                                requested_clear = Some(status.family);
                                            }
                                        } else {
                                            ui.colored_label(color::TEXT_MUTED, "Unsupported");
                                        }
                                    },
                                );
                            });
                            ui.colored_label(color::TEXT_MUTED, presentation.description);
                            if status.supported {
                                ui.colored_label(
                                    color::TEXT_MUTED,
                                    format!(
                                        "{} · {}",
                                        status.file_count,
                                        format_bytes(status.bytes)
                                    ),
                                );
                            } else if let Some(note) = &status.note {
                                ui.colored_label(color::TEXT_MUTED, note);
                            }
                        });
                        ui.add_space(space::ONE);
                    }
                } else {
                    ui.colored_label(color::TEXT_MUTED, "Reading cache inventory…");
                }
                ui.horizontal(|ui| {
                    if ui.button("Refresh").clicked() {
                        refresh = true;
                    }
                    if let Some(result) = &clear_result {
                        ui.colored_label(
                            color::STATUS_SUCCESS,
                            format!(
                                "Removed {} files ({})",
                                result.removed_file_count,
                                format_bytes(result.removed_bytes)
                            ),
                        );
                    }
                });
            });
        self.media_cache_dialog_open = open;
        if let Some(family) = requested_clear {
            self.clear_media_cache(family);
        }
        if refresh {
            self.refresh_cache_inventory(ctx);
        }
    }

    pub(crate) fn playhead_media_state(&mut self) -> Option<(SourceDisplayState, String)> {
        let position = self.focused().position;
        let document = Arc::clone(self.focused().view());
        for track in &document.tracks {
            for clip in &track.clips {
                if !matches!(&clip.content, ClipContent::Media) {
                    continue;
                }
                let Ok(duration) = document.clip_duration(clip) else {
                    continue;
                };
                if position < clip.timeline_start
                    || position >= TimeCode(clip.timeline_start.0.saturating_add(duration.0))
                {
                    continue;
                }
                let Some(asset) = document.asset(clip.asset).cloned() else {
                    continue;
                };
                let status = self.media_status_for_asset(&asset);
                return Some((source_display_state(status.as_ref()), asset.name));
            }
        }
        None
    }

    pub(crate) fn playhead_media_asset_id(&self) -> Option<AssetId> {
        let position = self.focused().position;
        let document = self.focused().view();
        for track in &document.tracks {
            for clip in &track.clips {
                if !matches!(&clip.content, ClipContent::Media) {
                    continue;
                }
                let Ok(duration) = document.clip_duration(clip) else {
                    continue;
                };
                if position >= clip.timeline_start
                    && position < TimeCode(clip.timeline_start.0.saturating_add(duration.0))
                {
                    return Some(clip.asset);
                }
            }
        }
        None
    }
}

type LutImportResult = Result<(LutAssetImport, WorkingSpace), (PathBuf, MediaError)>;

/// One file or a group of dropped cubes, in the order the user chose them.
///
/// Parsing, hashing, and the store write are the same worker-thread shape M41
/// established for the relink probe: a 65³ `.cube` is about 7.5 MB of text and
/// hashing it on the UI thread would stutter (CC4 §13).
#[derive(Debug)]
pub(crate) struct LutImportResponse {
    context: LutEditContext,
    intent: LutImportIntent,
    /// Save As may have moved the project since the worker wrote these bytes.
    store: LutStore,
    results: Vec<LutImportResult>,
}

/// One finished `Locate file…` restore, delivered from the worker thread.
#[derive(Debug)]
pub(crate) struct LutRestoreResponse {
    pub(crate) session_id: u64,
    /// The look being restored, so Appendix B row 104's refusal can be stated
    /// against it rather than against the whole project (stage A addendum 2).
    pub(crate) lut_asset: LutAssetId,
    pub(crate) title: String,
    pub(crate) candidate: PathBuf,
    pub(crate) result: Result<PathBuf, MediaError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LutEditContext {
    session_id: u64,
    timeline: CompositeId,
    revision: TimelineRevision,
    selection: crate::selection::Selection,
    view: Arc<Document>,
}

impl LutEditContext {
    fn space(&self) -> WorkingSpace {
        self.view.color_context.management.working_reference.space
    }

    fn target(&self, id: ClipId) -> Option<(TrackId, &kinewright_core::Clip)> {
        self.view.tracks.iter().find_map(|track| {
            let clip = track.clips.iter().find(|clip| clip.id == id)?;
            Some((track.id, clip))
        })
    }

    fn accepts_import(&self, current: &Self, intent: &LutImportIntent) -> bool {
        if self.session_id != current.session_id
            || self.timeline != current.timeline
            || self.selection != current.selection
            || self.view.color_context.management.working_reference
                != current.view.color_context.management.working_reference
        {
            return false;
        }
        if self.revision == current.revision {
            return true;
        }

        // Sibling drops can publish media and place clips while the chooser is
        // open. Only a fresh insertion can be replanned on the newer document.
        let LutImportIntent::Apply { clip, .. } = intent else {
            return false;
        };
        let Some(id) = clip else {
            return true;
        };
        let Some((track, original)) = self.target(*id) else {
            return false;
        };
        let asset = original.asset;
        current.target(*id) == Some((track, original))
            && self.view.fps == current.view.fps
            && self.view.resolution == current.view.resolution
            && self.view.asset(asset) == current.view.asset(asset)
            && self.view.color_context.management.sources.get(&asset)
                == current.view.color_context.management.sources.get(&asset)
    }
}

impl KinewrightApp {
    pub(crate) fn lut_edit_context(&self) -> LutEditContext {
        let session = self.focused();
        LutEditContext {
            session_id: session.id,
            timeline: session.open_timeline(),
            revision: session.revision,
            selection: session.selection.clips_only(),
            view: Arc::clone(session.view()),
        }
    }
}

/// A static binding or the Hold key that supplies the displayed look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LutReplacement {
    clip: ClipId,
    effect: EffectId,
    at: Option<TimeCode>,
    pub(crate) asset: LutAssetId,
    key: Option<Keyframe>,
}

impl LutReplacement {
    pub(crate) fn base(clip: ClipId, effect: &Effect) -> Self {
        Self {
            clip,
            effect: effect.id,
            at: None,
            asset: LutNodeParams::from_effect(effect).lut_asset_id,
            key: None,
        }
    }

    fn matches(self, effect: &Effect) -> bool {
        let binding = match self.at {
            Some(at) => Self::sample(self.clip, effect, at),
            None => Self::base(self.clip, effect),
        };
        self == binding
    }

    pub(crate) fn sample(clip: ClipId, effect: &Effect, at: TimeCode) -> Self {
        // Hold curves extend the first key backwards and the last key forwards.
        let key = effect
            .keyframes
            .get(LUT_ASSET_ID_PARAMETER)
            .and_then(|curve| {
                let right = curve.keyframes.partition_point(|key| key.at <= at);
                curve.keyframes.get(right.saturating_sub(1)).copied()
            });
        let asset = key.map_or_else(
            || LutNodeParams::from_effect(effect).lut_asset_id,
            |key| LutAssetId(u64::try_from(key.value).unwrap_or_default()),
        );
        Self {
            clip,
            effect: effect.id,
            at: Some(at),
            asset,
            key,
        }
    }

    pub(crate) fn operation(self, id: LutAssetId) -> Operation {
        match self.key {
            Some(key) => Operation::UpsertEffectKeyframe {
                clip: self.clip,
                effect: self.effect,
                name: LUT_ASSET_ID_PARAMETER.into(),
                key: Keyframe {
                    value: crate::inspector_ui::lut_asset_parameter_value(id),
                    ..key
                },
            },
            None => crate::inspector_ui::lut_asset_param_operation(self.clip, self.effect, id),
        }
    }
}

/// Why an import was started, which decides the batch its success submits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LutImportIntent {
    /// Register the asset and, when a video clip is selected, bind a new node
    /// of `stage` to it at the computed index.
    Apply {
        clip: Option<ClipId>,
        stage: ColorStage,
    },
    /// Retarget one existing LUT node onto the imported asset (`Replace…`).
    Retarget {
        target: LutReplacement,
        expected: TimelineRevision,
    },
    /// Import the external `.cube` a legacy `cube_lut` names, then convert
    /// that node in the same undoable batch (CC4 §9).
    ConvertLegacy { clip: ClipId, effect: EffectId },
}

impl LutImportIntent {
    pub(crate) fn command(&self, operations: Vec<Operation>) -> Command {
        match self {
            Self::Retarget { expected, .. } => Command::DoBatchIfRevision {
                expected: *expected,
                operations,
            },
            _ => Command::DoBatch(operations),
        }
    }

    const fn clip(&self) -> Option<ClipId> {
        match self {
            Self::Apply { clip, .. } => *clip,
            Self::Retarget { target, .. } => Some(target.clip),
            Self::ConvertLegacy { clip, .. } => Some(*clip),
        }
    }
}

/// The `rfd` picker every look import goes through, matching `choose_media`
/// and `choose_relink_for_asset` (CC4 §7).
pub(crate) fn choose_lut_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("Cube LUT", &["cube"])
        .pick_file()
}

/// Whether a dropped path is a `.cube`, so the window drop target can route it
/// to the look import instead of the media probe (CC4 §7).
pub(crate) fn is_cube_lut_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cube"))
}

/// The human message for a project that cannot own LUT bytes yet (CC4 §2.2).
pub(crate) const PROJECT_NOT_SAVED_MESSAGE: &str = "project_not_saved: save the project first so its looks have a \
     <stem>.kinewright-assets store to live in.";

/// Turn one successful import into the operations it submits (CC4 §7).
///
/// `AddLutAsset` always leads; a selected video clip additionally gets one
/// `InsertEffect` bound to the new asset at the first index that satisfies the
/// stage order, so a human can never author a `ColorStageOrderViolation`.
/// Emitted as one batch, so the import is one undo step.
pub(crate) fn lut_import_operations(
    document: &Document,
    import: LutAssetImport,
    authored_space: WorkingSpace,
    intent: &LutImportIntent,
) -> Result<LutImportBatch, String> {
    let id = document
        .next_lut_asset_id()
        .map_err(|error| error.to_string())?;
    let mut asset = import.into_lut_asset(id);
    asset.authored_space = authored_space;
    if let LutImportIntent::Retarget { target, .. } = intent
        && let Some(previous) = document.lut_asset(target.asset)
    {
        asset.authored_space = previous.authored_space;
    }
    let mut batch = LutImportBatch {
        operations: vec![Operation::AddLutAsset {
            asset: asset.clone(),
        }],
        target_lost: None,
        asset,
    };
    match intent {
        LutImportIntent::Apply { clip: None, .. } => {}
        LutImportIntent::Apply {
            clip: Some(clip),
            stage,
        } => match document.clip(*clip) {
            Some(target) => batch
                .operations
                .push(crate::inspector_ui::insert_lut_node_operation(
                    target, *stage, id,
                )),
            None => batch.target_lost = Some(format!("clip {clip} no longer exists")),
        },
        LutImportIntent::Retarget { target, .. } => {
            let node = document
                .clip(target.clip)
                .and_then(|clip| clip.effects.iter().find(|node| node.id == target.effect));
            match node {
                Some(node)
                    if kinewright_core::is_lut_color_node(&node.name) && target.matches(node) =>
                {
                    batch.operations.push(target.operation(id));
                }
                Some(_) => return Err("The look changed. Choose Replace again.".into()),
                None => {
                    batch.target_lost = Some(format!(
                        "effect {} on clip {} no longer exists",
                        target.effect, target.clip
                    ));
                }
            }
        }
        LutImportIntent::ConvertLegacy { clip, effect } => {
            match document.clip(*clip).and_then(|target| {
                target
                    .effects
                    .iter()
                    .find(|node| node.id == *effect)
                    .map(|legacy| (target, legacy))
            }) {
                Some((target, legacy)) => {
                    batch
                        .operations
                        .extend(crate::inspector_ui::legacy_conversion_operations(
                            target, legacy, id,
                        ));
                }
                None => {
                    batch.target_lost =
                        Some(format!("effect {effect} on clip {clip} no longer exists"));
                }
            }
        }
    }
    Ok(batch)
}

fn plan_lut_imports(
    mut document: Arc<Document>,
    imports: Vec<(LutAssetImport, WorkingSpace)>,
    intent: &LutImportIntent,
) -> Result<Vec<LutImportBatch>, String> {
    let mut batches = Vec::with_capacity(imports.len());
    let mut imports = imports.into_iter();
    while let Some((import, space)) = imports.next() {
        let batch = lut_import_operations(&document, import, space, intent)?;
        // The next file must see the asset and effect IDs allocated by this one.
        if !imports.as_slice().is_empty() {
            for op in &batch.operations {
                op.apply_to_unpublished(Arc::make_mut(&mut document))
                    .map_err(|error| error.to_string())?;
            }
        }
        batches.push(batch);
    }
    Ok(batches)
}

/// What one successful import submits, and whether the node it was meant for
/// survived the round trip.
///
/// The bytes are already in the content-addressed store by the time the worker
/// answers, so a target that vanished mid-import degrades to registering the
/// asset alone rather than throwing the import away: the operator keeps the
/// look and binds it from the browser. The lost target is reported, never
/// silently substituted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LutImportBatch {
    pub(crate) operations: Vec<Operation>,
    pub(crate) target_lost: Option<String>,
    /// The record `AddLutAsset` registers, kept out of the operation list so
    /// the handler can reserve its id and place its bytes without pattern
    /// matching the batch back apart.
    pub(crate) asset: LutAsset,
}

/// The asset id one submitted import batch allocated, held until the document
/// records it (CC4 §7).
///
/// Two `.cube` files dropped together finish in the same frame. The batch is
/// built against the document the response lands on, and the second response
/// would otherwise be built against the same pre-import document as the first:
/// the same `next_lut_asset_id`, the same `next_effect_id`, and Core rejects
/// the second batch with `DuplicateLutAsset`, losing the import silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LutImportReservation {
    pub(crate) session_id: u64,
    pub(crate) asset: LutAssetId,
}

/// Whether the next queued import response may be built this frame.
///
/// `None` for the document means the reserved session is gone, which retires
/// the reservation: there is nothing left for the batch to collide with.
#[must_use]
pub(crate) fn lut_import_is_ready(
    reservation: Option<LutImportReservation>,
    document: Option<&Document>,
) -> bool {
    let Some(reservation) = reservation else {
        return true;
    };
    document.is_none_or(|document| document.lut_asset(reservation.asset).is_some())
}

/// Place freshly imported bytes in the store the session owns *now* (CC4 §2.2).
///
/// The worker captured its store when the import started; a Save As that
/// completed while it ran moved the root, so the bytes landed beside the old
/// project file and the new one would report the asset `missing`. Copying is
/// content-addressed and idempotent, and it is a no-op when the roots match.
///
/// # Errors
///
/// Returns the typed copy failure, so the import is refused loudly instead of
/// registering a record whose bytes are not where the project says they are.
pub(crate) fn realign_import_store(
    worker: &LutStore,
    current: &LutStore,
    asset: &LutAsset,
) -> Result<(), String> {
    if worker.root() == current.root() {
        return Ok(());
    }
    worker
        .copy_to(current, std::slice::from_ref(asset))
        .into_iter()
        .find_map(|(_, result)| result.err())
        .map_or(Ok(()), |error| Err(error.to_string()))
}

/// Why a finished import must be dropped instead of registered, or `None` when
/// its bytes are where the project now claims to own them (CC4 §2.2).
///
/// The `current` store being `None` is not "nothing to realign": it means a
/// Save As landed on a root this process refuses to use while the worker ran,
/// so the bytes are beside the *old* project file and the new root cannot
/// receive them. Registering the record anyway would publish an unreachable
/// asset under an "Imported look" status, which is exactly the silent
/// mis-report CC4 §2.3 exists to prevent.
#[must_use]
pub(crate) fn import_realignment_failure(
    title: &str,
    worker: &LutStore,
    current: Option<&LutStore>,
    store_unavailable: Option<&str>,
    asset: &LutAsset,
) -> Option<String> {
    let Some(current) = current else {
        return Some(format!(
            "Imported {title} into {}, but the project's look store is unavailable, so the bytes \
             could not be placed where the project owns them and the look was not registered: {}",
            worker.root().display(),
            store_unavailable.unwrap_or(PROJECT_NOT_SAVED_MESSAGE),
        ));
    };
    realign_import_store(worker, current, asset)
        .err()
        .map(|reason| {
            format!(
                "Imported {title} into {}, but the project was saved elsewhere while it \
                 imported and the bytes could not be moved to {}: {reason}",
                worker.root().display(),
                current.root().display()
            )
        })
}

/// The typed human message for one import or restore failure (CC4 §2.5, §7).
///
/// The store and parser errors already carry `code`, the offending 1-based
/// line, the observed fragment, and what was allowed; this only frames them
/// with the file they came from so the recovery action stays visible.
pub(crate) fn lut_failure_message(path: &Path, error: &MediaError) -> String {
    format!("{}: {error}", path.display())
}

impl KinewrightApp {
    /// `Replace…` on a missing or changed asset: import a different LUT and
    /// retarget the node that referenced the old one (CC4 §2.3).
    pub(crate) fn choose_lut_replacement(&mut self, target: LutReplacement) {
        let expected = self.focused().revision;
        let Some(path) = choose_lut_file() else {
            return;
        };
        self.start_lut_import(path, LutImportIntent::Retarget { target, expected });
    }

    /// Import the external `.cube` a legacy `cube_lut` names so the conversion
    /// batch has a registered asset to bind to (CC4 §9).
    pub(crate) fn start_legacy_cube_conversion(
        &mut self,
        clip: ClipId,
        effect: EffectId,
        path: PathBuf,
    ) {
        self.start_lut_import(path, LutImportIntent::ConvertLegacy { clip, effect });
    }

    /// Appendix B rows 99 and 104: a `look_unclassified` observation whose
    /// evidence keeps the typed [`MediaError`] the LUT store handed back.
    ///
    /// One incident carries one code (erratum `IN1b`-A-R1): the evidence's
    /// `code` is the incident's own, and the engine's rendered reason survives
    /// in `observed`. The day cut item 2 lands the per-variant
    /// `LutStoreErrorCode` codes, this is the one place the code changes.
    fn lut_media_observation(
        &self,
        subject: IncidentSubject,
        observed: String,
        error: &MediaError,
    ) -> IncidentObservation {
        let code = IncidentCode::Label(LabelIncident::Look);
        IncidentObservation {
            code,
            subject,
            observed,
            allowed: None,
            evidence: IncidentEvidence::MediaError {
                code: code.code().to_owned(),
                message: error.to_string(),
            },
            revision: self.focused().revision,
            name: None,
            transient: false,
        }
    }

    fn lut_import_store(&mut self) -> Option<LutStore> {
        if self.focused().studio_host_managed() {
            self.status =
                "Importing a look is unavailable in Studio until its bytes can be admitted.".into();
            return None;
        }
        if self.refuse_ja1_manual_edit() {
            return None;
        }
        let Some(store) = self.focused().lut_store.clone() else {
            let reason = self
                .focused()
                .lut_store_unavailable_reason()
                .unwrap_or_else(|| PROJECT_NOT_SAVED_MESSAGE.to_owned());
            self.note_label(LabelIncident::Look, IncidentSubject::Project, reason);
            return None;
        };
        Some(store)
    }

    pub(crate) fn start_lut_import_as(
        &mut self,
        path: PathBuf,
        authored_space: WorkingSpace,
        intent: LutImportIntent,
    ) {
        self.start_lut_import_batch(vec![(path, authored_space)], intent);
    }

    fn start_lut_import_batch(
        &mut self,
        files: Vec<(PathBuf, WorkingSpace)>,
        intent: LutImportIntent,
    ) {
        let Some(store) = self.lut_import_store() else {
            return;
        };
        let Some((path, _)) = files.first() else {
            return;
        };
        let context = self.lut_edit_context();
        let result_tx = self.lut_import_tx.clone();
        self.lut_worker_pending = self.lut_worker_pending.saturating_add(1);
        self.status = format!("Importing look {}…", path.display());
        let spawn = self.spawn_media_worker("kinewright-lut-import", move || {
            let results = files
                .into_iter()
                .map(|(path, space)| {
                    store
                        .import_lut_asset(&path)
                        .map(|import| (import, space))
                        .map_err(|error| (path, error))
                })
                .collect();
            let _ = result_tx.send(LutImportResponse {
                context,
                intent,
                store,
                results,
            });
        });
        if let Err(error) = spawn {
            self.lut_worker_pending = self.lut_worker_pending.saturating_sub(1);
            // Appendix B row 95.
            self.note_label(
                LabelIncident::Look,
                IncidentSubject::Project,
                format!("Could not start the look import: {error}"),
            );
        }
    }

    /// `Locate file…`: pick a candidate and hash-check it into the store.
    pub(crate) fn choose_lut_restore(&mut self, lut_asset: LutAssetId) {
        let Some(asset) = self.focused().document.lut_asset(lut_asset).cloned() else {
            // Appendix B row 96: one look that keeps refusing is one
            // problem, and `IncidentSubject::LutAsset` is the axis that says
            // so (stage A addendum 2; erratum `IN1b`-C-R42 is withdrawn).
            self.note_label(
                LabelIncident::Look,
                IncidentSubject::LutAsset(lut_asset),
                format!("LUT asset {lut_asset} no longer exists"),
            );
            return;
        };
        let Some(candidate) = choose_lut_file() else {
            return;
        };
        self.start_lut_restore(&asset, candidate);
    }

    /// Restore one asset's bytes from a candidate file (CC4 §2.3).
    ///
    /// A media repair action, not a Core operation: content addressing means
    /// the document stores no locator to change, so a restore changes no
    /// document state, does not dirty the project, and needs no revision gate.
    pub(crate) fn start_lut_restore(&mut self, asset: &LutAsset, candidate: PathBuf) {
        let Some(store) = self.focused().lut_store.clone() else {
            // Appendix B row 97.
            let reason = self
                .focused()
                .lut_store_unavailable_reason()
                .unwrap_or_else(|| PROJECT_NOT_SAVED_MESSAGE.to_owned());
            self.note_label(LabelIncident::Look, IncidentSubject::Project, reason);
            return;
        };
        let session_id = self.focused().id;
        let lut_asset = asset.id;
        let title = asset.title.clone();
        let asset = asset.clone();
        let result_tx = self.lut_restore_tx.clone();
        self.lut_worker_pending = self.lut_worker_pending.saturating_add(1);
        self.status = format!("Locating look {title}…");
        let spawn = self.spawn_media_worker("kinewright-lut-restore", move || {
            let result = store.restore(&asset, &candidate);
            let _ = result_tx.send(LutRestoreResponse {
                session_id,
                lut_asset,
                title,
                candidate,
                result,
            });
        });
        if let Err(error) = spawn {
            self.lut_worker_pending = self.lut_worker_pending.saturating_sub(1);
            // Appendix B row 98.
            self.note_label(
                LabelIncident::Look,
                IncidentSubject::Project,
                format!("Could not start the look restore: {error}"),
            );
        }
    }

    fn lut_import_project(&mut self, response: &LutImportResponse) -> Option<usize> {
        let project_index = session_index_by_id(response.context.session_id, &self.projects)?;
        let project = &self.projects[project_index];
        if project.studio_host_managed() {
            self.status = "Importing a look is unavailable in Studio until its bytes can be admitted. Your current looks are unchanged.".into();
            return None;
        }
        if project.ja1_read_only() {
            self.status = "Look import is paused while the save or recovery is resolved.".into();
            return None;
        }
        let reference = project.document.color_context.management.working_reference;
        if matches!(response.intent, LutImportIntent::Apply { .. })
            && (reference.space != response.context.space()
                || (reference.space == WorkingSpace::Hdr2020
                    && !response
                        .context
                        .accepts_import(&self.lut_edit_context(), &response.intent)))
        {
            self.status = "Look import cancelled. The project or selection changed.".into();
            return None;
        }
        if let LutImportIntent::Retarget { target, expected } = response.intent
            && project.revision != expected
        {
            self.note_observation(IncidentObservation::revision_conflict(
                IncidentSubject::LutAsset(target.asset),
                expected,
                project.revision,
            ));
            return None;
        }
        Some(project_index)
    }

    fn successful_lut_imports(
        &mut self,
        results: Vec<LutImportResult>,
    ) -> Vec<(LutAssetImport, WorkingSpace)> {
        let mut imports = Vec::with_capacity(results.len());
        for result in results {
            match result {
                Ok(import) => imports.push(import),
                Err((path, error)) => {
                    let observation = self.lut_media_observation(
                        IncidentSubject::Project,
                        lut_failure_message(&path, &error),
                        &error,
                    );
                    self.note_observation(observation);
                }
            }
        }
        imports
    }

    fn handle_lut_import_response(&mut self, response: LutImportResponse) {
        self.lut_worker_pending = self.lut_worker_pending.saturating_sub(1);
        let Some(project_index) = self.lut_import_project(&response) else {
            return;
        };
        let total = response.results.len();
        let imports = self.successful_lut_imports(response.results);
        let imported = imports.len();
        if imported == 0 {
            self.status = "Look import failed.".into();
            return;
        }
        // The clip's own timeline: the person may have stepped out of it.
        let project = &self.projects[project_index];
        let timeline = response
            .intent
            .clip()
            .and_then(|clip| project.timeline_with_clip(clip))
            .unwrap_or(kinewright_core::MAIN_TIMELINE);
        let document = project
            .timeline_view(timeline)
            .unwrap_or_else(|| Arc::clone(&project.document));
        let batches = match plan_lut_imports(document, imports, &response.intent) {
            Ok(batches) => batches,
            Err(error) => {
                self.note_label(LabelIncident::Look, IncidentSubject::Project, error);
                return;
            }
        };
        let store_unavailable = project.lut_store_unavailable_reason();
        for batch in &batches {
            if let Some(message) = import_realignment_failure(
                &batch.asset.title,
                &response.store,
                project.lut_store.as_ref(),
                store_unavailable.as_deref(),
                &batch.asset,
            ) {
                self.note_label(
                    LabelIncident::Look,
                    IncidentSubject::LutAsset(batch.asset.id),
                    message,
                );
                return;
            }
        }
        let Some(last) = batches.last() else {
            return;
        };
        let lut_asset = last.asset.id;
        let title = last.asset.title.clone();
        let target_lost = last.target_lost.clone();
        let operations = batches
            .into_iter()
            .flat_map(|batch| batch.operations)
            .collect();
        // An explicitly declared, unbound LUT can register alongside media
        // edits. A clip target or implicit SDR default needs the revision checked.
        let command = match &response.intent {
            LutImportIntent::Apply { clip, .. }
                if clip.is_some() || response.context.space() == WorkingSpace::Sdr709 =>
            {
                Command::DoBatchIfRevision {
                    expected: project.revision,
                    operations,
                }
            }
            intent => intent.command(operations),
        };
        if let Err(error) = self.projects[project_index].send_manual_to(timeline, command, None) {
            // Appendix B row 102.
            self.note_manual_send_error(
                error,
                IncidentSubject::LutAsset(lut_asset),
                "Core actor stopped while registering the look",
            );
            return;
        }
        self.lut_import_reservation = Some(LutImportReservation {
            session_id: response.context.session_id,
            asset: lut_asset,
        });
        if let Some(lost) = target_lost {
            // Appendix B row 103: `look_incomplete`, because the look **was**
            // registered and only its application is missing — a degraded
            // result, not a blocked one.
            self.note_label(
                LabelIncident::LookIncomplete,
                IncidentSubject::LutAsset(lut_asset),
                format!(
                    "Imported {title}, but {lost}, so it was registered without being applied. \
                     Apply it from the look browser."
                ),
            );
        }
        self.status = if imported < total {
            format!("{imported} imported · {} failed", total - imported)
        } else if imported > 1 {
            format!("Imported {imported} looks")
        } else {
            format!("Imported look {title}")
        };
    }

    fn handle_lut_restore_response(&mut self, response: LutRestoreResponse) {
        self.lut_worker_pending = self.lut_worker_pending.saturating_sub(1);
        let Some(project_index) = session_index_by_id(response.session_id, &self.projects) else {
            return;
        };
        match response.result {
            Ok(_) => {
                let library = self.projects[project_index].rebuild_lut_library();
                if project_index == self.focused_project {
                    self.lut_publisher.set_lut_library(&library);
                }
                self.status = format!("Restored look {}", response.title);
            }
            // Appendix B row 104.
            Err(error) => {
                let observation = self.lut_media_observation(
                    IncidentSubject::LutAsset(response.lut_asset),
                    format!(
                        "Could not restore {}: {}",
                        response.title,
                        lut_failure_message(&response.candidate, &error)
                    ),
                    &error,
                );
                self.note_observation(observation);
            }
        }
    }

    /// Drain the look worker channels once per frame.
    ///
    /// At most one *import* is taken per frame, and only once the previous
    /// import's asset id has landed in the document: an import batch is built
    /// against the document it will be applied to, so two of them built from
    /// the same document would allocate the same `next_lut_asset_id` and the
    /// second would be rejected `DuplicateLutAsset`. The rest stay in the
    /// channel with `lut_worker_pending` still counting them, which keeps the
    /// frame loop repainting until every one has landed (CC4 §7).
    pub(crate) fn poll_lut_workers(&mut self) -> bool {
        let mut changed = false;
        let reserved_document = self.lut_import_reservation.and_then(|reservation| {
            session_index_by_id(reservation.session_id, &self.projects)
                .map(|index| Arc::clone(&self.projects[index].document))
        });
        if lut_import_is_ready(self.lut_import_reservation, reserved_document.as_deref()) {
            self.lut_import_reservation = None;
            if !self
                .projects
                .iter()
                .any(crate::project::ProjectSession::media_placement_pending)
                && let Ok(response) = self.lut_import_rx.try_recv()
            {
                changed = true;
                self.handle_lut_import_response(response);
            }
        }
        while let Ok(response) = self.lut_restore_rx.try_recv() {
            changed = true;
            self.handle_lut_restore_response(response);
        }
        changed
    }
}

#[cfg(test)]
#[path = "media_workflow_parent_tests.rs"]
mod parent_tests;

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use kinewright_core::{ColorDescription, MediaKind, Rational, TimeCode};
    use kinewright_media::test_support::TempDirectory;

    use super::*;

    fn fingerprint(hash: &str, bytes: u64) -> MediaSourceFingerprint {
        MediaSourceFingerprint {
            content_sha256: Some(hash.to_owned()),
            byte_len: Some(bytes),
        }
    }

    fn asset(fingerprint: MediaSourceFingerprint) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(7),
            path: PathBuf::from("original.mov"),
            name: "original.mov".to_owned(),
            duration: TimeCode(120),
            fps: Rational::new(24, 1).expect("valid fps"),
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: fingerprint,
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    fn candidate(fingerprint: MediaSourceFingerprint) -> RelinkCandidate {
        RelinkCandidate {
            path: PathBuf::from("replacement.mov"),
            fingerprint,
            kind: MediaKind::Video,
            fps: Rational::new(24, 1).expect("valid fps"),
            duration: TimeCode(120),
            resolution: Some((1_920, 1_080)),
        }
    }

    fn status(kind: MediaAvailabilityKind) -> MediaAvailabilityStatus {
        MediaAvailabilityStatus {
            kind,
            observed_fingerprint: None,
            reason: None,
        }
    }

    fn pending_source_edit(request_id: u64) -> PendingSourceEdit {
        let source = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        PendingSourceEdit {
            timeline: kinewright_core::MAIN_TIMELINE,
            session_id: 3,
            request_id,
            asset_id: source.id,
            path: source.path,
            fingerprint: source.source_fingerprint,
            expected_revision: TimelineRevision(11),
            selected_asset: Some(source.id),
            source_position: TimeCode(7),
            timeline_in: TimeCode(19),
            source_in: TimeCode(4),
            source_out: TimeCode(12),
            video_target: Some(TrackId(1)),
            audio_target: Some(TrackId(2)),
            mode: ThreePointMode::Insert,
        }
    }

    fn edit_response(
        pending: &PendingSourceEdit,
        kind: MediaAvailabilityKind,
    ) -> MediaStatusResponse {
        MediaStatusResponse {
            session_id: pending.session_id,
            asset_id: pending.asset_id,
            request_id: pending.request_id,
            path: pending.path.clone(),
            fingerprint: pending.fingerprint.clone(),
            status: status(kind),
        }
    }

    fn edit_context(pending: &PendingSourceEdit) -> SourceEditContext {
        SourceEditContext {
            timeline: pending.timeline,
            session_id: pending.session_id,
            asset_id: pending.asset_id,
            path: pending.path.clone(),
            fingerprint: pending.fingerprint.clone(),
            revision: pending.expected_revision,
            selected_asset: pending.selected_asset,
            source_position: pending.source_position,
            timeline_in: pending.timeline_in,
            source_in: pending.source_in,
            source_out: pending.source_out,
            video_target: pending.video_target,
            audio_target: pending.audio_target,
        }
    }

    #[test]
    fn source_labels_keep_failure_states_visible() {
        assert_eq!(
            SourceDisplayState::OnlineVerified.label(),
            "ONLINE · VERIFIED"
        );
        assert_eq!(
            SourceDisplayState::OnlineUnverified.label(),
            "ONLINE · UNVERIFIED"
        );
        assert_eq!(SourceDisplayState::Offline.label(), "OFFLINE");
        assert_eq!(SourceDisplayState::Changed.label(), "CHANGED");
        assert_eq!(SourceDisplayState::Unreadable.label(), "UNREADABLE");
        assert!(SourceDisplayState::Offline.blocks_preview());
        assert!(SourceDisplayState::Changed.is_warning());
    }

    #[test]
    fn source_access_and_edit_eligibility_require_verified_live_status() {
        let unavailable = [
            SourceDisplayState::Checking,
            SourceDisplayState::OnlineUnverified,
            SourceDisplayState::Offline,
            SourceDisplayState::Changed,
            SourceDisplayState::Unreadable,
        ];
        assert_eq!(source_display_state(None), SourceDisplayState::Checking);
        for state in unavailable {
            assert!(!state.allows_verified_source_access(), "{state:?}");
            assert!(
                !source_edit_is_eligible(state, 120, 0, 24, true),
                "{state:?}"
            );
        }
        assert!(SourceDisplayState::OnlineVerified.allows_verified_source_access());
        assert!(source_edit_is_eligible(
            SourceDisplayState::OnlineVerified,
            120,
            0,
            24,
            true,
        ));
        assert!(!source_edit_is_eligible(
            SourceDisplayState::OnlineVerified,
            120,
            24,
            24,
            true,
        ));
        assert!(!source_edit_is_eligible(
            SourceDisplayState::OnlineVerified,
            120,
            0,
            24,
            false,
        ));
        assert!(source_access_is_allowed(
            SourceDisplayState::OnlineVerified,
            false,
        ));
        assert!(!source_access_is_allowed(
            SourceDisplayState::OnlineVerified,
            true,
        ));
        assert!(!source_edit_controls_are_enabled(
            SourceDisplayState::OnlineVerified,
            MediaKind::Video,
            120,
            0,
            24,
            true,
            true,
        ));
    }

    /// N5 K5: stills are never offered Source Insert/Overwrite — Core's R9
    /// refuses three-point edits on them, so the buttons stay off and the
    /// bin's add-to-timeline is the only placement.
    #[test]
    fn stills_are_never_offered_source_insert_or_overwrite() {
        assert!(!source_edit_controls_are_enabled(
            SourceDisplayState::OnlineVerified,
            MediaKind::Image,
            1,
            0,
            0,
            true,
            false,
        ));
        assert!(source_edit_controls_are_enabled(
            SourceDisplayState::OnlineVerified,
            MediaKind::Video,
            120,
            0,
            24,
            true,
            false,
        ));
    }

    #[test]
    fn source_texture_gate_never_reuses_pixels_without_verified_observation() {
        assert!(should_display_source_texture(
            SourceDisplayState::OnlineVerified,
            true,
        ));
        assert!(!should_display_source_texture(
            SourceDisplayState::OnlineVerified,
            false,
        ));
        for state in [
            SourceDisplayState::Checking,
            SourceDisplayState::OnlineUnverified,
            SourceDisplayState::Offline,
            SourceDisplayState::Changed,
            SourceDisplayState::Unreadable,
        ] {
            assert!(!should_display_source_texture(state, true), "{state:?}");
        }
    }

    #[test]
    fn verified_source_observation_expires_then_starts_only_one_recheck() {
        let mut store = MediaStatusStore::default();
        let source = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let request = store.begin(3, &source).expect("initial request starts");
        let observed_at = Instant::now();
        assert!(store.finish_at(
            3,
            source.id,
            request,
            source.path.clone(),
            source.source_fingerprint.clone(),
            status(MediaAvailabilityKind::OnlineVerified),
            observed_at,
        ));

        let fresh = store.source_status_at(
            3,
            &source,
            observed_at + Duration::from_secs(SOURCE_VERIFIED_FRESHNESS.as_secs() - 1),
        );
        assert_eq!(
            fresh.status.map(|status| status.kind),
            Some(MediaAvailabilityKind::OnlineVerified)
        );
        assert_eq!(fresh.refresh_after, Some(Duration::from_secs(1)));

        let expired = store.source_status_at(3, &source, observed_at + SOURCE_VERIFIED_FRESHNESS);
        assert!(expired.status.is_none());
        assert!(store.status(3, &source).is_none());
        let recheck = store.begin(3, &source).expect("expired status rechecks");
        assert_eq!(store.pending_request_id(3, &source), Some(recheck));
        assert!(store.begin(3, &source).is_none());
    }

    #[test]
    fn forced_source_revalidation_reuses_inflight_generation_and_drops_late_ones() {
        let mut store = MediaStatusStore::default();
        let source = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let first = store.begin(3, &source).expect("initial status starts");
        assert_eq!(store.begin_forced(3, &source), first);
        assert!(store.accepts_response(3, source.id, &source.path, first));
        assert!(store.finish(
            3,
            source.id,
            first,
            source.path.clone(),
            source.source_fingerprint.clone(),
            status(MediaAvailabilityKind::OnlineVerified),
        ));

        let second = store.begin_forced(3, &source);
        assert_ne!(second, first);
        assert!(!store.accepts_response(3, source.id, &source.path, first));
        assert!(store.accepts_response(3, source.id, &source.path, second));
    }

    #[test]
    fn source_edit_dispatch_requires_verified_response_and_current_context() {
        let pending = pending_source_edit(41);
        let verified = edit_response(&pending, MediaAvailabilityKind::OnlineVerified);
        let current = edit_context(&pending);
        assert!(source_edit_dispatch_intent(&pending, &verified, Some(&current)).is_ok());

        let changed = edit_response(&pending, MediaAvailabilityKind::Changed);
        assert_eq!(
            source_edit_dispatch_intent(&pending, &changed, Some(&current)),
            Err(SourceEditRejection::SourceNoLongerVerified)
        );

        let mut revision_drift = current.clone();
        revision_drift.revision = TimelineRevision(12);
        assert_eq!(
            source_edit_dispatch_intent(&pending, &verified, Some(&revision_drift)),
            Err(SourceEditRejection::RevisionChanged)
        );

        let mut marks_drift = current.clone();
        marks_drift.source_out = TimeCode(13);
        assert_eq!(
            source_edit_dispatch_intent(&pending, &verified, Some(&marks_drift)),
            Err(SourceEditRejection::SourceMarksChanged)
        );

        let mut routes_drift = current.clone();
        routes_drift.audio_target = None;
        assert_eq!(
            source_edit_dispatch_intent(&pending, &verified, Some(&routes_drift)),
            Err(SourceEditRejection::SourceRoutesChanged)
        );

        let mut selection_drift = current;
        selection_drift.selected_asset = Some(AssetId(99));
        assert_eq!(
            source_edit_dispatch_intent(&pending, &verified, Some(&selection_drift)),
            Err(SourceEditRejection::SourceSelectionChanged)
        );
    }

    #[test]
    fn late_generation_cannot_consume_a_newer_pending_source_edit() {
        let pending = pending_source_edit(52);
        let mut slot = Some(pending.clone());
        let mut late = edit_response(&pending, MediaAvailabilityKind::OnlineVerified);
        late.request_id = 51;
        assert_eq!(
            take_source_edit_dispatch_intent(&mut slot, &late, Some(&edit_context(&pending))),
            Ok(None)
        );
        assert_eq!(slot, Some(pending));
    }

    #[test]
    fn completed_source_edit_response_yields_exactly_one_dispatch_intent() {
        let pending = pending_source_edit(61);
        let response = edit_response(&pending, MediaAvailabilityKind::OnlineVerified);
        let current = edit_context(&pending);
        let mut slot = Some(pending);
        let first = take_source_edit_dispatch_intent(&mut slot, &response, Some(&current))
            .expect("verified response must be processable");
        let second = take_source_edit_dispatch_intent(&mut slot, &response, Some(&current))
            .expect("duplicate response must be harmless");
        assert!(first.is_some());
        assert!(second.is_none());
    }

    #[test]
    fn refresh_cancels_pending_source_edit_before_replacing_status_generation() {
        let source = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let mut statuses = MediaStatusStore::default();
        let first_request = statuses.begin(3, &source).expect("initial request starts");
        let pending = pending_source_edit(first_request);
        let mut pending_slot = Some(pending.clone());

        assert!(cancel_pending_source_edit_for_session(&mut pending_slot, 3));
        assert!(
            pending_slot.is_none(),
            "Refresh must unlock Source controls"
        );

        statuses.invalidate(3, source.id);
        let second_request = statuses
            .begin(3, &source)
            .expect("refresh requeues request");
        assert_ne!(second_request, first_request);
        assert!(!statuses.accepts_response(3, source.id, &source.path, first_request));
        assert!(statuses.accepts_response(3, source.id, &source.path, second_request));

        let old_response = edit_response(&pending, MediaAvailabilityKind::OnlineVerified);
        let mut new_response = old_response.clone();
        new_response.request_id = second_request;
        assert!(
            take_source_edit_dispatch_intent(&mut pending_slot, &old_response, None)
                .expect("late old response is harmless")
                .is_none()
        );
        assert!(
            take_source_edit_dispatch_intent(&mut pending_slot, &new_response, None)
                .expect("new response cannot resurrect a canceled edit")
                .is_none()
        );
    }

    #[test]
    fn candidate_uses_target_path_and_probe_metadata_without_probe_id() {
        let probed = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let candidate = build_relink_candidate(PathBuf::from("chosen.mov"), &probed);
        assert_eq!(candidate.path, PathBuf::from("chosen.mov"));
        assert_eq!(candidate.fingerprint, probed.source_fingerprint);
        assert_eq!(candidate.kind, probed.kind);
        assert_eq!(candidate.duration, probed.duration);
    }

    #[test]
    fn known_identity_mismatch_is_blocked_before_operation_dispatch() {
        let target = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let replacement = candidate(fingerprint(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            4,
        ));
        assert!(matches!(
            preflight_relink(&target, &replacement),
            Err(RelinkRejection::FingerprintMismatch { .. })
        ));
    }

    #[test]
    fn legacy_identity_requires_confirmation() {
        let target = asset(MediaSourceFingerprint::unknown());
        let replacement = candidate(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        assert_eq!(
            preflight_relink(&target, &replacement),
            Ok(RelinkPreflight::NeedsLegacyConfirmation)
        );
    }

    #[test]
    fn probe_response_preserves_the_revision_captured_before_async_work() {
        let expected_revision = TimelineRevision(17);
        let response = RelinkProbeResponse {
            session_id: 3,
            asset_id: AssetId(7),
            expected_revision,
            path: PathBuf::from("replacement.mov"),
            result: Ok(asset(MediaSourceFingerprint::unknown())),
        };

        assert_eq!(response.expected_revision, expected_revision);
        assert_eq!(response.session_id, 3);
    }

    #[test]
    fn pending_legacy_confirmation_preserves_probe_revision() {
        let expected_revision = TimelineRevision(23);
        let pending = PendingLegacyRelink {
            session_id: 3,
            asset_id: AssetId(7),
            expected_revision,
            candidate: candidate(fingerprint(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                4,
            )),
            asset_name: "original.mov".to_owned(),
        };

        assert_eq!(pending.expected_revision, expected_revision);
    }

    #[test]
    fn relink_revision_gate_rejects_stale_async_results() {
        assert_eq!(
            validate_relink_revision(TimelineRevision(8), TimelineRevision(8)),
            Ok(())
        );
        let conflict = validate_relink_revision(TimelineRevision(8), TimelineRevision(9))
            .expect_err("a changed project must reject the relink");
        assert_eq!(conflict.expected, TimelineRevision(8));
        assert_eq!(conflict.actual, TimelineRevision(9));
        // `IN1b` §5.1 step 3: the rendered "Relink cancelled in {project}…"
        // sentence is gone and the same two revisions reach the person through
        // the incident instead — `allowed` is the revision the send was
        // planned against and `observed` is the one the document is on, which
        // is the one they must make the edit against now.
        let observation = conflict.incident_observation(IncidentSubject::Asset(AssetId(4)));
        assert_eq!(observation.code, IncidentCode::EditRevisionConflict);
        assert_eq!(observation.code.code(), "edit_revision_conflict");
        assert_eq!(observation.subject, IncidentSubject::Asset(AssetId(4)));
        assert_eq!(observation.allowed.as_deref(), Some("8"));
        assert_eq!(observation.observed, "9");
        assert_eq!(observation.revision, TimelineRevision(9));
        assert_eq!(
            observation.evidence,
            IncidentEvidence::Revision {
                expected: TimelineRevision(8),
                actual: TimelineRevision(9),
            }
        );
    }

    #[test]
    fn only_changed_availability_invalidates_path_keyed_visuals() {
        assert!(availability_invalidates_visuals(&status(
            MediaAvailabilityKind::Changed
        )));
        assert!(!availability_invalidates_visuals(&status(
            MediaAvailabilityKind::OnlineVerified
        )));
        assert!(!availability_invalidates_visuals(&status(
            MediaAvailabilityKind::OfflineMissing
        )));
    }

    #[test]
    fn refreshed_status_request_rejects_an_older_async_response() {
        let mut store = MediaStatusStore::default();
        let source = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let first_request = store.begin(3, &source).expect("first request starts");
        store.invalidate(3, source.id);
        let refreshed_request = store
            .begin(3, &source)
            .expect("refresh starts a new request");

        assert_ne!(first_request, refreshed_request);
        assert!(!store.accepts_response(3, source.id, &source.path, first_request));
        assert!(store.accepts_response(3, source.id, &source.path, refreshed_request));
        assert!(!store.finish(
            3,
            source.id,
            first_request,
            source.path.clone(),
            source.source_fingerprint.clone(),
            status(MediaAvailabilityKind::OnlineVerified),
        ));
        assert!(store.status(3, &source).is_none());
        assert!(store.finish(
            3,
            source.id,
            refreshed_request,
            source.path.clone(),
            source.source_fingerprint.clone(),
            status(MediaAvailabilityKind::Changed),
        ));
        assert_eq!(
            store.status(3, &source).map(|status| status.kind),
            Some(MediaAvailabilityKind::Changed)
        );
        assert!(store.path_has_changed_observation(&source.path));
    }

    #[test]
    fn successful_same_identity_relink_still_refreshes_machine_local_media_state() {
        let current = asset(fingerprint(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            4,
        ));
        let mut relink_candidate = candidate(current.source_fingerprint.clone());
        relink_candidate.path.clone_from(&current.path);
        let operation = Operation::RelinkAsset {
            asset: current.id,
            candidate: relink_candidate,
            allow_unverified_source: false,
        };

        assert!(!media_asset_requires_refresh(
            Some(&current),
            &current,
            None
        ));
        assert!(media_asset_requires_refresh(
            Some(&current),
            &current,
            Some(&operation)
        ));
    }

    #[test]
    fn cache_presentation_distinguishes_memory_derived_and_unsupported() {
        let family = |family, supported| MediaCacheFamilyStatus {
            family,
            supported,
            root: None,
            file_count: 0,
            bytes: 0,
            may_repopulate: true,
            note: None,
        };
        let preview = cache_presentation(&family(MediaCacheFamily::PreviewMemory, true));
        assert!(preview.persistence.contains("Ephemeral"));
        assert!(preview.description.contains("no generated proxy file"));
        let derived = cache_presentation(&family(MediaCacheFamily::DerivedAnalysis, true));
        assert!(derived.persistence.contains("Persistent"));
        let proxy = cache_presentation(&family(MediaCacheFamily::GeneratedProxy, false));
        assert!(!proxy.clearable);
        assert!(proxy.persistence.contains("Unsupported"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one real host exercises deferred Source, relink, LUT, media placement and A/B restoration"
    )]
    fn s2h_real_media_dispatch_uses_manual_gate_or_refuses_before_side_effects() {
        use kinewright_project::{
            editing_session::Ja1EditingSession, owned_inputs::OwnedInputManifest,
            storage_budget::StorageLimits,
        };
        let root = kinewright_media::test_support::workspace_target_dir();
        let temp = TempDirectory::new_in(&root, "s2h-producers");
        let video = kinewright_media::test_support::GeneratedMedia::ffmpeg(
            "s2h-video",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=32x24:r=24:d=1",
                "-c:v",
                "libx264",
                "-qp",
                "0",
                "-preset",
                "ultrafast",
                "-x264-params",
                "colorprim=bt709:transfer=bt709:colormatrix=bt709",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
            ],
            "mkv",
        );
        let av_source = kinewright_media::test_support::GeneratedMedia::ffmpeg(
            "s2h-av",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x24:r=24:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=sample_rate=48000:duration=1",
                "-c:v",
                "libx264",
                "-qp",
                "0",
                "-preset",
                "ultrafast",
                "-x264-params",
                "colorprim=bt709:transfer=bt709:colormatrix=bt709",
                "-c:a",
                "pcm_s16le",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-shortest",
            ],
            "mkv",
        );
        let audio = temp.path("audio.wav");
        std::fs::write(
            &audio,
            kinewright_media::test_support::wav_f32(
                &vec![0.25; 48_000].into_boxed_slice(),
                48_000,
                1,
            ),
        )
        .unwrap();
        let sources = [video.path(), av_source.path(), audio.as_path()];
        let mut staging = kinewright_project::bundle_copy::SessionStore::create(
            temp.root(),
            StorageLimits::default(),
        )
        .unwrap();
        let mut assets = Vec::new();
        let mut staged_pins = Vec::new();
        for (id, path) in (7..=9).zip(sources) {
            let (asset, _, pins) = staging
                .store_mut()
                .import_media(
                    &mut std::fs::File::open(path).unwrap(),
                    std::fs::metadata(path).unwrap().len(),
                    AssetId(id),
                    path,
                    None,
                )
                .unwrap();
            assets.push(asset);
            staged_pins.extend(pins);
        }
        assert_eq!(assets[0].kind, MediaKind::Video);
        assert_eq!(assets[1].kind, MediaKind::AudioVideo);
        assert_eq!(assets[2].kind, MediaKind::Audio);
        let media = assets[0].clone();
        let solid = serde_json::from_value(serde_json::json!({
            "id":10000,"asset":0,"source_range":{"start":0,"end":90},
            "content":{"solid":{"r":20,"g":40,"b":60}},"timeline_start":0,
            "effects":[{"id":1,"name":"color_wheels","enabled":true,"enabled_curve":null,"parameters":{"bypass":1},"keyframes":{}}],"transition_in":null
        })).unwrap();
        let document = Document {
            duration: TimeCode(90),
            media_pool: assets.clone(),
            tracks: vec![
                kinewright_core::Track {
                    id: TrackId(1),
                    kind: kinewright_core::TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![solid],
                },
                kinewright_core::Track {
                    id: TrackId(2),
                    kind: kinewright_core::TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![],
                },
            ],
            ..Document::default()
        };
        let (mut app, engine) = crate::app::in1_tests::in1_harness(document);
        app.projects[0].recovery.stop_for_studio();
        let core = app.projects[0].core.clone();
        let mut owner =
            Ja1EditingSession::new(temp.root(), &core, StorageLimits::default()).unwrap();
        let mut entries = Vec::new();
        let mut pins = Vec::new();
        for (asset, path) in assets.iter().zip(sources) {
            let (imported, entry, held) = owner
                .source_mut()
                .unwrap()
                .store_mut()
                .import_media(
                    &mut std::fs::File::open(path).unwrap(),
                    std::fs::metadata(path).unwrap().len(),
                    asset.id,
                    path,
                    None,
                )
                .unwrap();
            assert_eq!(&imported, asset);
            entries.push(entry);
            pins.extend(held);
        }
        let source = owner.source_mut().unwrap();
        let inputs = source
            .admit_inputs(&OwnedInputManifest {
                project_id: None,
                session_id: Some(source.session_id().clone()),
                owner_epoch: source.store().owner_epoch(),
                entries,
            })
            .unwrap();
        owner.set_unsaved_inputs(inputs.reference.clone()).unwrap();
        let path = temp.path("a.kinewright");
        owner.first_save(&path, StorageLimits::default()).unwrap();
        drop(inputs);
        drop(pins);
        drop(staged_pins);
        drop(staging);
        let mut attachment = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
        attachment
            .launch_host(
                "s2h-producers".into(),
                kinewright_agent::writer_host::SessionRoots {
                    read: vec![temp.root().into()],
                    write: vec![temp.root().into()],
                },
            )
            .unwrap();
        app.projects[0].ja1 = Some(attachment);
        app.projects[0].install_ja1_view();
        app.projects[0].cue_source_asset(media.id);
        app.projects[0].source_in = TimeCode(4);
        app.projects[0].source_out = TimeCode(12);
        let project = &app.projects[0];
        let pending = PendingSourceEdit {
            timeline: kinewright_core::MAIN_TIMELINE,
            session_id: project.id,
            request_id: 41,
            asset_id: media.id,
            path: media.path.clone(),
            fingerprint: media.source_fingerprint.clone(),
            expected_revision: project.revision,
            selected_asset: project.selected_asset,
            source_position: project.source_position,
            timeline_in: project.position,
            source_in: project.source_in,
            source_out: project.source_out,
            video_target: project.source_video_target,
            audio_target: project.source_audio_target,
            mode: ThreePointMode::Insert,
        };
        let response = edit_response(&pending, MediaAvailabilityKind::OnlineVerified);
        app.pending_source_edit = Some(pending);
        app.complete_pending_source_edit_revalidation(&response);
        app.projects[0]
            .ja1
            .as_mut()
            .unwrap()
            .settle_manual_for_test();
        let after = core.export_history().unwrap();
        assert_eq!(
            after
                .history()
                .undo
                .iter()
                .map(|step| step.commands().len())
                .sum::<usize>(),
            1,
            "verified Source patch must pass the real manual permit"
        );
        assert_eq!(
            app.projects[0]
                .ja1
                .as_ref()
                .unwrap()
                .manual_pending_for_test()
                .unwrap()
                .len(),
            1
        );
        app.dispatch_relink(
            0,
            media.id,
            app.projects[0].revision,
            candidate(media.source_fingerprint.clone()),
            false,
        );
        assert!(app.status.contains("Relinking is unavailable"));
        assert_eq!(core.export_history().unwrap(), after);
        app.start_relink_probe(media.id, temp.path("replacement.mov"));
        assert_eq!(app.relink_probe_pending, 0);
        let store = LutStore::for_project(&path).unwrap();
        let cube = temp.path("look.cube");
        std::fs::write(&cube, "TITLE \"Review look\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
        let imported = store.import_lut_asset(&cube).unwrap();
        app.projects[0].lut_store = Some(store.clone());
        app.handle_lut_import_response(LutImportResponse {
            context: app.lut_edit_context(),
            intent: LutImportIntent::Apply {
                clip: None,
                stage: ColorStage::Look,
            },
            store,
            results: vec![Ok((imported, WorkingSpace::Sdr709))],
        });
        assert!(app.status.contains("Importing a look is unavailable"));
        assert!(app.lut_import_reservation.is_none());
        assert_eq!(core.export_history().unwrap(), after);
        app.start_lut_import(
            temp.path("look.cube"),
            LutImportIntent::Apply {
                clip: None,
                stage: ColorStage::Look,
            },
        );
        assert_eq!(app.lut_worker_pending, 0);
        let producer_events = core.subscribe().unwrap();
        for (offset, id) in [7, 8, 9].into_iter().enumerate() {
            crate::app::in1_tests::in1_drain_core(&mut app, 0);
            app.add_asset_to_timeline_for(0, AssetId(id));
            app.projects[0]
                .ja1
                .as_mut()
                .unwrap()
                .settle_manual_for_test();
            assert_eq!(
                core.export_history()
                    .unwrap()
                    .history()
                    .undo
                    .iter()
                    .map(|step| step.commands().len())
                    .sum::<usize>(),
                offset + 2,
                "media placement must use its manual permit: {} {:?}",
                app.status,
                producer_events.try_iter().collect::<Vec<_>>()
            );
        }
        app.look_ab_hold = Some(crate::inspector_ui::MirroredAbHold {
            session: app.projects[0].id,
            record: crate::inspector_ui::AbHoldRecord {
                clip: ClipId(10000),
                effect: EffectId(1),
                restore: 0,
            },
        });
        app.recover_stranded_ab_hold(&egui::Context::default());
        app.projects[0]
            .ja1
            .as_mut()
            .unwrap()
            .settle_manual_for_test();
        assert_eq!(
            core.export_history()
                .unwrap()
                .history()
                .undo
                .iter()
                .map(|step| step.commands().len())
                .sum::<usize>(),
            5,
            "stranded A/B restoration must use its manual permit"
        );
        assert_eq!(
            core.export_history()
                .unwrap()
                .history()
                .document
                .clip(ClipId(10000))
                .unwrap()
                .effects[0]
                .parameters["bypass"],
            kinewright_core::ParamValue::Integer(0)
        );
        app.projects[0].ja1.as_mut().unwrap().close();
        crate::app::in1_tests::in2_cleanup(&mut app);
        drop(app);
        drop(engine);
    }
    mod lut_routes;

    fn sample_import() -> LutAssetImport {
        LutAssetImport {
            sha256: "a".repeat(64),
            title: "Fixture look".to_owned(),
            kind: kinewright_core::LutAssetKind::Cube3d,
            size: 2,
            byte_len: 256,
            domain_min_millionths: [0, 0, 0],
            domain_max_millionths: [1_000_000, 1_000_000, 1_000_000],
            source_path: "/looks/fixture.cube".to_owned(),
        }
    }

    fn import_document(effects: Vec<kinewright_core::Effect>) -> Document {
        let fps = Rational::new(24, 1).expect("valid fps");
        Document {
            tracks: vec![kinewright_core::Track {
                id: TrackId(1),
                kind: kinewright_core::TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![kinewright_core::Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: kinewright_core::ClipId(10),
                    asset: AssetId(1),
                    timeline_start: TimeCode::ZERO,
                    source_range: TimeCode::ZERO..TimeCode(24),
                    content: ClipContent::Media,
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
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("shot.mov"),
                name: "Shot".to_owned(),
                duration: TimeCode(24),
                fps,
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: MediaSourceFingerprint::unknown(),
                color_description: ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            fps,
            resolution: (1920, 1080),
            duration: TimeCode(24),
            ..Document::default()
        }
    }

    fn effect(id: u64, name: &str) -> kinewright_core::Effect {
        kinewright_core::Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: name.to_owned(),
            parameters: std::collections::BTreeMap::new(),
            keyframes: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn only_a_cube_extension_routes_a_drop_to_the_look_import() {
        assert!(is_cube_lut_path(Path::new("/looks/k2383.cube")));
        // Case-insensitive, because a vendor export is often `.CUBE`.
        assert!(is_cube_lut_path(Path::new("/looks/K2383.CUBE")));
        assert!(!is_cube_lut_path(Path::new("/media/shot.mov")));
        assert!(!is_cube_lut_path(Path::new("/looks/cube")));
    }

    #[test]
    fn an_import_with_a_selected_clip_registers_and_inserts_as_one_batch() {
        let document = import_document(vec![effect(1, "primary_correction")]);
        let batch = lut_import_operations(
            &document,
            sample_import(),
            WorkingSpace::Sdr709,
            &LutImportIntent::Apply {
                clip: Some(ClipId(10)),
                stage: ColorStage::Look,
            },
        )
        .expect("the batch builds");

        assert_eq!(batch.operations.len(), 2);
        assert!(batch.target_lost.is_none());
        let Operation::AddLutAsset { asset } = &batch.operations[0] else {
            panic!("an import always leads with AddLutAsset");
        };
        assert_eq!(asset.id, LutAssetId(1));
        assert_eq!(asset.title, "Fixture look");
        assert!(matches!(
            asset.source,
            kinewright_core::LutAssetSource::Imported { .. }
        ));
        assert!(matches!(
            batch.operations[1],
            Operation::InsertEffect { index: 1, .. }
        ));
    }

    #[test]
    fn an_import_with_no_clip_registers_the_asset_alone() {
        let document = import_document(Vec::new());
        let batch = lut_import_operations(
            &document,
            sample_import(),
            WorkingSpace::Sdr709,
            &LutImportIntent::Apply {
                clip: None,
                stage: ColorStage::Look,
            },
        )
        .expect("the batch builds");
        assert_eq!(batch.operations.len(), 1);
        assert!(matches!(batch.operations[0], Operation::AddLutAsset { .. }));
        assert!(batch.target_lost.is_none());
    }

    #[test]
    fn a_replace_registers_the_new_asset_and_retargets_the_node() {
        let mut node = effect(4, "creative_look");
        node.parameters.insert(
            LUT_ASSET_ID_PARAMETER.into(),
            kinewright_core::ParamValue::Integer(1),
        );
        let mut document = import_document(vec![node]);
        document
            .lut_assets
            .push(sample_import().into_lut_asset(LutAssetId(1)));
        let batch = lut_import_operations(
            &document,
            sample_import(),
            WorkingSpace::Sdr709,
            &LutImportIntent::Retarget {
                target: LutReplacement::sample(
                    ClipId(10),
                    &document.tracks[0].clips[0].effects[0],
                    TimeCode::ZERO,
                ),
                expected: TimelineRevision(0),
            },
        )
        .expect("the batch builds");
        assert_eq!(batch.operations.len(), 2);
        assert!(matches!(batch.operations[0], Operation::AddLutAsset { .. }));
        assert_eq!(
            batch.operations[1],
            Operation::SetEffectParam {
                clip: ClipId(10),
                effect: EffectId(4),
                name: kinewright_core::LUT_ASSET_ID_PARAMETER.to_owned(),
                value: kinewright_core::ParamValue::Integer(2),
            }
        );
    }

    #[test]
    fn ix1_relink_confirmation_bounds_the_candidate_path_before_layout() {
        use crate::app::in1_tests::{in1_harness, in1_shutdown};
        use crate::ix1_tests::{
            RecordingMedia, assert_locator_layout, assert_locator_tooltip, hostile_locator,
            layout_text_position,
        };

        let locator = hostile_locator();
        let path = PathBuf::from(&locator);
        let probed = RecordingMedia::default()
            .probe(Path::new("candidate.mov"))
            .unwrap();
        let (mut app, _engine) = in1_harness(Document::default());
        app.pending_legacy_relink = Some(PendingLegacyRelink {
            session_id: app.focused().id,
            asset_id: AssetId(1),
            expected_revision: TimelineRevision(0),
            candidate: build_relink_candidate(path.clone(), &probed),
            asset_name: "Source".to_owned(),
        });
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut draw = |ui: &mut egui::Ui| app.show_legacy_relink_confirmation(ui.ctx());
        let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
        let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
        assert_locator_layout(&output, 160);
        let at = layout_text_position(&output, |text| text.contains(r"\u{202e}tail"));
        assert_locator_tooltip(&ctx, at, draw);
        assert_eq!(
            app.pending_legacy_relink.as_ref().unwrap().candidate.path,
            path
        );
        in1_shutdown(&mut app);
    }

    #[test]
    fn a_legacy_cube_conversion_registers_then_converts() {
        let mut legacy = effect(4, "cube_lut");
        legacy.parameters.insert(
            "intensity_percent".to_owned(),
            kinewright_core::ParamValue::Integer(40),
        );
        let document = import_document(vec![legacy]);
        let batch = lut_import_operations(
            &document,
            sample_import(),
            WorkingSpace::Sdr709,
            &LutImportIntent::ConvertLegacy {
                clip: ClipId(10),
                effect: EffectId(4),
            },
        )
        .expect("the batch builds");
        assert_eq!(batch.operations.len(), 2);
        assert!(matches!(batch.operations[0], Operation::AddLutAsset { .. }));
        assert_eq!(
            batch.operations[1],
            Operation::ConvertLegacyLook {
                clip: ClipId(10),
                effect: EffectId(4),
                lut_asset: LutAssetId(1),
                mix_basis_points: 4_000,
            }
        );
    }

    /// The import worker's conversion path shares the inspector's ordering
    /// rule, so a legacy stage before a managed correction is moved rather
    /// than rejected (CC4 §3.2, §9).
    #[test]
    fn a_legacy_cube_conversion_before_a_correction_reorders_it() {
        let document =
            import_document(vec![effect(4, "cube_lut"), effect(1, "primary_correction")]);
        let batch = lut_import_operations(
            &document,
            sample_import(),
            WorkingSpace::Sdr709,
            &LutImportIntent::ConvertLegacy {
                clip: ClipId(10),
                effect: EffectId(4),
            },
        )
        .expect("the batch builds");
        assert_eq!(batch.operations.len(), 3);
        assert!(matches!(
            batch.operations[1],
            Operation::RemoveEffect {
                effect: EffectId(4),
                ..
            }
        ));
        assert!(matches!(
            batch.operations[2],
            Operation::InsertEffect { index: 1, .. }
        ));
    }

    #[test]
    fn a_target_that_vanished_mid_import_still_registers_the_bytes() {
        let document = import_document(Vec::new());
        for intent in [
            LutImportIntent::Apply {
                clip: Some(ClipId(99)),
                stage: ColorStage::Look,
            },
            LutImportIntent::Retarget {
                target: LutReplacement::sample(
                    ClipId(10),
                    &effect(99, "creative_look"),
                    TimeCode::ZERO,
                ),
                expected: TimelineRevision(0),
            },
            LutImportIntent::ConvertLegacy {
                clip: ClipId(10),
                effect: EffectId(99),
            },
        ] {
            let batch =
                lut_import_operations(&document, sample_import(), WorkingSpace::Sdr709, &intent)
                    .unwrap_or_else(|error| panic!("{intent:?} did not build: {error}"));
            assert_eq!(batch.operations.len(), 1, "{intent:?}");
            assert!(matches!(batch.operations[0], Operation::AddLutAsset { .. }));
            assert!(batch.target_lost.is_some(), "{intent:?}");
        }
    }

    /// CC4 §7: two `.cube` files dropped together finish in the same frame.
    /// Both must register, under distinct ids. Draining the channel in one
    /// pass builds the second batch against the same pre-import document as
    /// the first, which Core rejects — the operator's second look vanishes
    /// with only an error-log line.
    #[test]
    fn two_imports_finishing_together_register_under_distinct_ids() {
        let mut document = import_document(Vec::new());
        let intent = LutImportIntent::Apply {
            clip: None,
            stage: ColorStage::Look,
        };

        // Frame 1: the first response is taken and submitted.
        let first =
            lut_import_operations(&document, sample_import(), WorkingSpace::Sdr709, &intent)
                .expect("builds");
        let reservation = Some(LutImportReservation {
            session_id: 1,
            asset: first.asset.id,
        });

        assert!(!lut_import_is_ready(reservation, Some(&document)));
        // Building it anyway is exactly the bug: a duplicate id.
        let collided =
            lut_import_operations(&document, sample_import(), WorkingSpace::Sdr709, &intent)
                .expect("builds");
        assert_eq!(collided.asset.id, first.asset.id);

        // Frame 2: the first batch has landed.
        kinewright_core::apply_batch(&mut document, &first.operations).expect("first accepted");
        assert!(lut_import_is_ready(reservation, Some(&document)));

        let second =
            lut_import_operations(&document, sample_import(), WorkingSpace::Sdr709, &intent)
                .expect("builds");
        assert_ne!(second.asset.id, first.asset.id);
        kinewright_core::apply_batch(&mut document, &second.operations).expect("second accepted");

        assert_eq!(document.lut_assets.len(), 2);
        assert_eq!(
            document
                .lut_assets
                .iter()
                .map(|asset| asset.id)
                .collect::<Vec<_>>(),
            vec![first.asset.id, second.asset.id]
        );
        document.validate().expect("both records are valid");
    }

    /// A reservation whose session is gone retires immediately: there is no
    /// document left for a later batch to collide with, and holding it would
    /// stall every import in every other project.
    #[test]
    fn a_reservation_for_a_closed_session_never_stalls_the_queue() {
        let reservation = Some(LutImportReservation {
            session_id: 7,
            asset: LutAssetId(3),
        });
        assert!(lut_import_is_ready(reservation, None));
        assert!(lut_import_is_ready(None, None));
    }

    /// CC4 §2.2: a Save As that completes while the import worker runs moves
    /// the store root, so the bytes land beside the *old* project file. They
    /// are placed in the root the project now claims before the record that
    /// resolves against it is written.
    #[test]
    fn an_import_that_raced_a_save_as_is_placed_in_the_current_store() {
        let origin = TempDirectory::new("cc4-import-race-origin");
        let destination = TempDirectory::new("cc4-import-race-destination");
        let worker = LutStore::for_project(&origin.path("edit.kinewright")).expect("origin root");
        let current =
            LutStore::for_project(&destination.path("edit.kinewright")).expect("new root");

        let source = origin.path("look.cube");
        std::fs::write(
            &source,
            "LUT_3D_SIZE 2\n             0.0 0.0 0.0\n1.0 0.0 0.0\n0.0 1.0 0.0\n1.0 1.0 0.0\n             0.0 0.0 1.0\n1.0 0.0 1.0\n0.0 1.0 1.0\n1.0 1.0 1.0\n",
        )
        .expect("the fixture .cube writes");
        let import = worker
            .import_lut_asset(&source)
            .expect("the worker imports");
        let asset = import.into_lut_asset(LutAssetId(1));

        // Before the copy the new root resolves nothing.
        assert_eq!(
            current.availability(&asset).kind,
            kinewright_core::LutAvailabilityKind::Missing
        );

        realign_import_store(&worker, &current, &asset).expect("the bytes move");

        assert_eq!(
            current.availability(&asset).kind,
            kinewright_core::LutAvailabilityKind::Verified
        );
        // Idempotent, and a no-op when the root never moved.
        realign_import_store(&worker, &current, &asset).expect("a second call is harmless");
        realign_import_store(&worker, &worker, &asset).expect("the same root copies nothing");
    }

    /// CC4 §2.2: a Save As onto a *refused* root while the import worker runs
    /// leaves the session with no store at all. That is a failure, not an
    /// exemption from realignment: the bytes are still beside the old project
    /// file, so the batch is dropped with the store's own reason instead of
    /// registering an unreachable asset as an imported look.
    #[test]
    fn an_import_that_raced_a_save_as_onto_a_refused_root_is_dropped_with_the_reason() {
        let origin = TempDirectory::new("cc4-import-race-refused");
        let worker = LutStore::for_project(&origin.path("edit.kinewright")).expect("origin root");
        let source = origin.path("look.cube");
        std::fs::write(
            &source,
            "LUT_3D_SIZE 2\n0.0 0.0 0.0\n1.0 0.0 0.0\n0.0 1.0 0.0\n1.0 1.0 0.0\n0.0 0.0 1.0\n1.0 0.0 1.0\n0.0 1.0 1.0\n1.0 1.0 1.0\n",
        )
        .expect("the fixture .cube writes");
        let asset = worker
            .import_lut_asset(&source)
            .expect("the worker imports")
            .into_lut_asset(LutAssetId(1));

        let refusal = "lut_store_root_invalid: the derived store root is not a directory";
        let message = import_realignment_failure("Gate look", &worker, None, Some(refusal), &asset)
            .expect("a session with no store cannot receive the bytes");
        assert!(message.contains("Gate look"), "{message}");
        assert!(message.contains(refusal), "{message}");
        assert!(
            message.contains("was not registered"),
            "the operator must be told the look did not land: {message}"
        );
        assert!(
            !message.contains("project_not_saved"),
            "a refused root is not the save recovery: {message}"
        );

        // With no typed refusal the honest reason is the save recovery.
        let unsaved = import_realignment_failure("Gate look", &worker, None, None, &asset)
            .expect("an unsaved project cannot receive the bytes either");
        assert!(unsaved.contains(PROJECT_NOT_SAVED_MESSAGE), "{unsaved}");

        // A usable store that already owns the bytes is not a failure.
        assert_eq!(
            import_realignment_failure("Gate look", &worker, Some(&worker), None, &asset),
            None
        );
    }

    #[test]
    fn the_project_not_saved_message_names_the_store_and_the_recovery() {
        assert!(PROJECT_NOT_SAVED_MESSAGE.contains("project_not_saved"));
        assert!(PROJECT_NOT_SAVED_MESSAGE.contains("save the project first"));
        assert!(PROJECT_NOT_SAVED_MESSAGE.contains("kinewright-assets"));
    }

    #[test]
    fn a_failure_message_carries_the_file_and_the_typed_code() {
        let error =
            MediaError::Backend("lut_size_out_of_range observed=66 allowed=2..=65".to_owned());
        let message = lut_failure_message(Path::new("/looks/huge.cube"), &error);
        assert!(message.contains("/looks/huge.cube"));
        assert!(message.contains("lut_size_out_of_range"));
        assert!(message.contains("observed=66"));
        assert!(message.contains("allowed=2..=65"));
    }
}
