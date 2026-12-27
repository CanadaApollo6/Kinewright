use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use eframe::egui;
use kinewright_core::{
    CaptionCue, DeliveryAspect, DeliveryAudioVerification, DeliveryBudgets,
    DeliveryConformanceReport, DeliveryEncodeDepth, DeliveryProfile, DeliveryVariant,
    DeliveryVariantError, DeliveryVerification, DeliveryVerificationRequest, Document,
    ExportAudioReport, ExportCancellation, ExportLutPreflightReport, ExportMediaPreflightReport,
    ExportProgress, ExportReport, ExportSettings, IncidentObservation, IncidentSubject,
    LabelIncident, LoudnessTarget, LutAsset, LutAssetSource, LutAvailabilityKind,
    LutAvailabilityStatus, MediaError, Operation, QaIssue, QaSeverity, Rational, TimeCode,
    TimelineRevision, delivery_conformance_for_settings, document_for_delivery_profile,
    document_for_delivery_variant, export_lut_preflight_with, export_media_preflight, srt, vtt,
};
use kinewright_media::{BuiltinLook, LutStore, LutStoreError, LutStoreErrorCode};

use crate::{
    app::KinewrightApp,
    color_ui::{color_pipeline_summary, managed_sdr_reset_needed},
    error_ui::{WorkerError, worker_error_observation},
    icons::Icon,
    mixer_ui::record_strip_rect,
    theme::{self, color, size, space},
};

mod delivery;
use delivery::{DeliveryPreview, MovieDelivery, MovieReview};

/// Advisory findings shown before the list is summarized.
///
/// The window is fixed-size; beyond roughly this many lines the export controls
/// stop being reachable without scrolling past the reason to read them.
const MAX_ADVISORY_LINES: usize = 6;

/// Height budget for the scrollable dialog body.
const EXPORT_DIALOG_MAX_BODY_HEIGHT: f32 = 420.0;

/// The muted line under the `Loudness` row (AU3 §6.5, F21).
///
/// Two facts the operator needs before they tick the box: the export writes a
/// normalized file without touching the project, and the mix they have been
/// listening to is not what changes.
pub(crate) const EXPORT_LOUDNESS_NOTE: &str = "a job parameter, not a document edit · monitoring \
     is not delivery: playback stays as mixed";

pub(crate) struct ExportDialog {
    pub(crate) open: bool,
    pub(crate) output: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps_numerator: u32,
    pub(crate) fps_denominator: u32,
    /// The project's size and rate when the ones above were taken from it.
    pub(crate) project_format: ((u32, u32), Rational),
    pub(crate) delivery_aspect: Option<DeliveryAspect>,
    pub(crate) focus_x_percent: u8,
    pub(crate) focus_y_percent: u8,
    /// The focused project's delivery selection and its last conformance check.
    pub(crate) conformance_cache: Option<DeliveryPreview>,
    /// The depth preference for plain SDR projects.
    pub(crate) delivery_bit_depth: DeliveryEncodeDepth,
    /// Whether the next export brings the finished master to the delivery
    /// profile's loudness target before encoding (AU3 §6.5).
    ///
    /// A **job** parameter, not a document edit, exactly as
    /// `delivery_bit_depth` is: the mix the operator hears is untouched, and
    /// only `ExportSettings.loudness_normalization` moves. Off by default,
    /// because normalizing a master nobody asked to normalize is a change to
    /// the delivered file.
    pub(crate) normalize_loudness: bool,
    /// The running job's settings and the finished file's review.
    pub(crate) verification: Option<MovieReview>,
    /// The last finished export's decoded audio verification (AU3 §6.6).
    ///
    /// Measured on the written file, with the same target the job ran under,
    /// so a `None` target reads as a measurement rather than a claim.
    pub(crate) audio_verification: Option<ExportAudioVerification>,
    /// What the last export's normalization step did (AU3 §6.6).
    ///
    /// `None` when the job did not ask for normalization at all, which is a
    /// different statement from a step that ran and was skipped.
    pub(crate) audio_report: Option<ExportAudioReport>,
}

/// The outcome of the post-export verification pass (CC6 §6.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportVerification {
    /// The file was decoded, re-probed, and compared.
    Measured(Box<DeliveryVerification>),
    /// Verification could not run at all, with the reason. It never invents a
    /// pass and never attributes the fact to a later measurement.
    Unavailable(WorkerError),
}

/// The outcome of the post-export decoded audio measurement (AU3 §6.6).
///
/// [`ExportVerification`]'s shape for the audio half, and for the same reason:
/// "nobody measured" is a third state that must never be rendered as a pass or
/// as a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportAudioVerification {
    /// The written file's audio was decoded at 48 kHz stereo and measured.
    Measured(Box<DeliveryAudioVerification>),
    /// The measurement could not run at all, with the reason.
    Unavailable(WorkerError),
}

/// Everything `export_conformance` reads, plus the raster the gate is claiming
/// to have validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConformanceKey {
    project: u64,
    revision: u64,
    aspect: Option<DeliveryAspect>,
    focus_x_percent: u8,
    focus_y_percent: u8,
    width: u32,
    height: u32,
    delivery: MovieDelivery,
    fps: (u32, u32),
    normalize: bool,
}

/// One finished export: where it went, whether it encoded and what the encode
/// reported about itself, and — only when it encoded — what decoding it back
/// said about the picture and about the audio.
///
/// A struct rather than CC6's tuple since AU3 §6.6: four members, two of them
/// `Option`s of different verification types, is past what a positional
/// destructuring can be read at a glance.
pub(crate) struct ExportOutcome {
    pub(crate) path: PathBuf,
    /// The encode, carrying [`ExportReport`] — the normalization step's report
    /// when the job asked for one (AU3 §5.2).
    pub(crate) result: Result<ExportReport, MediaError>,
    pub(crate) verification: Option<ExportVerification>,
    pub(crate) audio_verification: Option<ExportAudioVerification>,
    /// What an export of one clip with its transparency wrote.
    pub(crate) transparent: Option<kinewright_core::TransparentExportReport>,
}

/// Why an export button is off while the other kind of export runs.
pub(crate) const ANOTHER_EXPORT: &str = "Another export is running.";

pub(crate) struct ExportJob {
    pub(crate) destination: PathBuf,
    pub(crate) project: u64,
    pub(crate) cancellation: ExportCancellation,
    pub(crate) progress_rx: crossbeam_channel::Receiver<ExportProgress>,
    pub(crate) result_rx: mpsc::Receiver<ExportOutcome>,
    pub(crate) progress: ExportProgress,
    pub(crate) worker: crate::joined_thread::JoinedThread<()>,
    /// One clip with its transparency, which has a dialog of its own.
    pub(crate) transparent: bool,
}

impl ExportJob {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn held_for_test(
        project: u64,
        cancellation: ExportCancellation,
        worker: std::thread::JoinHandle<()>,
    ) -> Self {
        let (_, result_rx) = mpsc::channel();
        Self {
            project,
            destination: PathBuf::new(),
            cancellation,
            worker: crate::joined_thread::JoinedThread::new(worker),
            transparent: false,
            progress_rx: crossbeam_channel::never(),
            result_rx,
            progress: ExportProgress {
                completed_frames: 0,
                total_frames: 0,
            },
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
}

#[derive(Clone, Copy)]
enum CaptionFormat {
    Srt,
    Vtt,
}

impl CaptionFormat {
    const fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Vtt => "vtt",
        }
    }

    const fn filter_name(self) -> &'static str {
        match self {
            Self::Srt => "SubRip captions",
            Self::Vtt => "WebVTT captions",
        }
    }
}

/// The stable delivery profile the human export dialog's aspect choice maps to.
///
/// The dialog offers a master export plus the three CC/delivery aspects; the
/// agent export queue already gates on the matching profile, so the human path
/// runs the same conformance contract.
///
/// `pub(crate)` since AU3 §4.4: the Mixer's `LOUDNESS` section reads this
/// profile's `loudness_target()` so its bars and the export agree on the
/// target without a second aspect-to-profile table.
pub(crate) const fn export_delivery_profile(aspect: Option<DeliveryAspect>) -> DeliveryProfile {
    match aspect {
        None => DeliveryProfile::SourceMaster,
        Some(DeliveryAspect::Widescreen) => DeliveryProfile::Youtube1080p,
        Some(DeliveryAspect::Vertical) => DeliveryProfile::VerticalShort,
        Some(DeliveryAspect::Square) => DeliveryProfile::SquareSocial,
    }
}

/// The raster the encoder must render for the dialog's current settings.
///
/// A delivery aspect owns its raster: `delivery_conformance` validates
/// `DeliveryProfile::resolution`, which is exactly `aspect.resolution()`. If
/// the dialog's editable frame size were also allowed to apply, the gate would
/// validate one raster while the encoder rendered another. Master export has no
/// profile raster to conflict with, so it stays editable.
const fn export_frame_size(aspect: Option<DeliveryAspect>, width: u32, height: u32) -> (u32, u32) {
    match aspect {
        Some(aspect) => aspect.resolution(),
        None => (width, height),
    }
}

/// Delivery-conformance findings split into what refuses an export and what is
/// only advisory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ExportConformance {
    pub(crate) blocking: Vec<QaIssue>,
    pub(crate) advisory: Vec<QaIssue>,
}

impl ExportConformance {
    /// Split a conformance report into what the export dialog must show.
    ///
    /// `QaSeverity::Info` findings are deliberately dropped. They are
    /// descriptive rather than actionable — `abrupt_cut` alone emits one line
    /// per hard cut in the timeline — so including them buries the warnings a
    /// person actually has to read before delivering. The full report is still
    /// available from `delivery_conformance` and from the agent export queue.
    fn from_report(report: &DeliveryConformanceReport) -> Self {
        let (blocking, advisory) = report
            .issues
            .iter()
            .filter(|issue| matches!(issue.severity, QaSeverity::Error | QaSeverity::Warning))
            .cloned()
            .partition(|issue| issue.severity == QaSeverity::Error);
        Self { blocking, advisory }
    }

    #[must_use]
    pub(crate) fn export_ready(&self) -> bool {
        self.blocking.is_empty()
    }

    /// One line per blocking issue, keeping the machine-readable code with the
    /// human sentence so a recorded error stays diagnosable.
    #[must_use]
    pub(crate) fn summary(&self) -> String {
        if self.export_ready() {
            return "Delivery conformance passed".to_owned();
        }
        let detail = self
            .blocking
            .iter()
            .map(|issue| format!("[{}] {}", issue.code, issue.message))
            .collect::<Vec<_>>()
            .join(" · ");
        format!("Delivery conformance refused this export: {detail}")
    }
}

/// Serve a conformance report from the cache, or compute and store one.
///
/// Split out of `cached_export_conformance` so the cache's identity rule is
/// provable without a `KinewrightApp`: CC6 §11.2.20 requires that a cached
/// 8-bit report is never served for a 10-bit key, and the only thing that
/// guarantees that is `ConformanceKey`'s equality.
/// Which job verification stored the error: sites 8–9 share
/// [`export_panel_observation`], but the card names its panel, so the
/// tag differs per site (`IN2B` §7 rule 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportVerificationKind {
    Verification,
    AudioVerification,
}

impl ExportVerificationKind {
    const fn tag(self) -> &'static str {
        match self {
            Self::Verification => "Export verification: ",
            Self::AudioVerification => "Export audio verification: ",
        }
    }
}

/// Sites 8–9's note (`IN2B` §7 rule 1): the job verification's
/// `WorkerError` over the export attempt. Pure: the store calls it once
/// per `Unavailable`, never for `Measured`, never from a render body.
pub(crate) fn export_panel_observation(
    error: &WorkerError,
    kind: ExportVerificationKind,
    revision: TimelineRevision,
) -> Option<IncidentObservation> {
    worker_error_observation(error, IncidentSubject::ExportJob, kind.tag(), revision)
}

/// Site 7's note (`IN2B` §7 rule 1): the conformance refusal over the
/// export attempt — untagged, deduping with `note_delivery_variant_refusal`
/// ("one export attempt is one problem"). Always `Some`: the cache-miss
/// compute is the novelty, this fn only shapes. Pure.
pub(crate) fn conformance_panel_observation(
    error: &DeliveryVariantError,
    revision: TimelineRevision,
) -> IncidentObservation {
    let mut observation = error.incident_observation(IncidentSubject::ExportJob, revision);
    observation.transient = true;
    observation
}

fn cached_conformance(
    cache: &mut Option<(
        ConformanceKey,
        Result<ExportConformance, DeliveryVariantError>,
    )>,
    key: ConformanceKey,
    compute: impl FnOnce(ConformanceKey) -> Result<ExportConformance, DeliveryVariantError>,
) -> Result<ExportConformance, DeliveryVariantError> {
    if let Some((cached_key, cached)) = cache.as_ref()
        && *cached_key == key
    {
        return cached.clone();
    }
    let conformance = compute(key);
    *cache = Some((key, conformance.clone()));
    conformance
}

impl ConformanceKey {
    fn settings(
        self,
        document: &Document,
        fps: Rational,
        cancellation: ExportCancellation,
    ) -> ExportSettings {
        let mut settings =
            self.delivery
                .settings(export_delivery_profile(self.aspect), document, cancellation);
        settings.fps = fps;
        settings.resolution = export_frame_size(self.aspect, self.width, self.height);
        settings.loudness_normalization = export_loudness_target(self.normalize, self.aspect);
        settings
    }
}

/// Check the materialized picture and the exact grid that will sample it.
fn export_conformance(
    document: &Document,
    key: ConformanceKey,
) -> Result<ExportConformance, DeliveryVariantError> {
    let fps = Rational::new(key.fps.0, key.fps.1)
        .map_err(|_| kinewright_core::OpError::InvalidProjectRate)?;
    let settings = key.settings(document, fps, ExportCancellation::default());
    let report =
        delivery_conformance_for_settings(document, export_delivery_profile(key.aspect), &settings);
    Ok(ExportConformance::from_report(&report))
}

fn worker_conformance(
    document: &Document,
    profile: DeliveryProfile,
    settings: &ExportSettings,
) -> Result<ExportConformance, MediaError> {
    if settings.cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    settings.managed_lane(document)?;
    let report = delivery_conformance_for_settings(document, profile, settings);
    if settings.cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    Ok(ExportConformance::from_report(&report))
}

/// Re-check every fail-closed gate on the worker, against the exact documents
/// and sources the encoder is about to read.
fn run_export_after_preflight<T>(
    conformance: &ExportConformance,
    media: &ExportMediaPreflightReport,
    looks: &ExportLutPreflightReport,
    export: impl FnOnce() -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    if !conformance.export_ready() {
        return Err(MediaError::Backend(conformance.summary()));
    }
    if !media.export_ready() {
        return Err(MediaError::Backend(media.summary()));
    }
    if !looks.export_ready() {
        return Err(MediaError::Backend(looks.summary()));
    }
    export()
}

/// The message a project with LUT nodes but no store root reports (CC4 §2.2).
pub(crate) const EXPORT_PROJECT_NOT_SAVED: &str = concat!(
    "project_not_saved: this timeline applies looks, but the project has never been saved, ",
    "so its <stem>.kinewright-assets store does not exist. Save the project, then export."
);

/// The recovery a refused store root reports at the export gate (CC4 §2.2).
///
/// A refused root is never `project_not_saved`: the project *was* saved, so
/// telling the operator to save it again is a loop that cannot terminate. The
/// only thing that clears the refusal is moving the project or clearing
/// whatever occupies the derived root.
pub(crate) const EXPORT_LUT_STORE_ROOT_RECOVERY: &str = concat!(
    "Move the project to a directory where its <stem>.kinewright-assets store can be created, ",
    "or remove the file or symlink occupying that path, then export."
);

/// Frame a session's typed store refusal as the export gate's blocking reason.
#[must_use]
pub(crate) fn export_store_refusal_reason(store_error: &str) -> String {
    format!("{store_error}; {EXPORT_LUT_STORE_ROOT_RECOVERY}")
}

/// Run the CC4 §2.3 LUT preflight against the store that owns the bytes.
///
/// Mirrors `export_media_preflight`: Core supplies the document half — which
/// assets a frame could actually need — and the store injects the observation,
/// because availability is machine-local runtime state and can change while a
/// project is open. A project with no store resolves every imported asset as
/// `missing`, which is exactly the blocking behaviour `project_not_saved`
/// describes.
///
/// `store_error` is the session's typed `lut_store_root_invalid` refusal, and
/// it is what separates the two ways `store` can be `None`. A project that has
/// never been saved has no root to check and is told to save; a project whose
/// derived root this process refuses to use was already saved, so it is told
/// what the root refused with and how to clear it (CC4 §2.2).
#[must_use]
pub(crate) fn export_lut_preflight(
    document: &Document,
    store: Option<&LutStore>,
    store_error: Option<&str>,
) -> ExportLutPreflightReport {
    if let Some(store) = store {
        return export_lut_preflight_with(document, &store.availability_resolver());
    }
    let imported_reason = store_error.map_or_else(
        || EXPORT_PROJECT_NOT_SAVED.to_owned(),
        export_store_refusal_reason,
    );
    export_lut_preflight_with(document, &|asset: &LutAsset| {
        storeless_availability(asset, &imported_reason)
    })
}

/// Availability for a project that has no usable store root.
///
/// A built-in is generated in the binary and is never written to a store, so
/// it stays `verified` here — a project that has only ever applied a built-in
/// look exports fine before its first save. Only an imported asset, whose
/// bytes the project claims to own, reports `imported_reason`.
fn storeless_availability(asset: &LutAsset, imported_reason: &str) -> LutAvailabilityStatus {
    if let LutAssetSource::Builtin { name } = &asset.source {
        return match BuiltinLook::from_name(name) {
            Some(builtin) if builtin.sha256() == asset.sha256 => LutAvailabilityStatus {
                kind: LutAvailabilityKind::Verified,
                observed_sha256: Some(asset.sha256.clone()),
                reason: None,
                path: None,
            },
            Some(builtin) => LutAvailabilityStatus {
                kind: LutAvailabilityKind::Changed,
                observed_sha256: Some(builtin.sha256().to_owned()),
                reason: Some(
                    LutStoreError {
                        code: LutStoreErrorCode::ChangedLutAsset,
                        detail: format!(
                            "this build's {name} bake differs from the recorded content"
                        ),
                        observed: Some(builtin.sha256().to_owned()),
                        allowed: Some(asset.sha256.clone()),
                    }
                    .to_string(),
                ),
                path: None,
            },
            None => LutAvailabilityStatus {
                kind: LutAvailabilityKind::Missing,
                observed_sha256: None,
                reason: Some(
                    LutStoreError {
                        code: LutStoreErrorCode::UnknownBuiltinLook,
                        detail: "this build has no bake for the recorded built-in look".to_owned(),
                        observed: Some(name.clone()),
                        allowed: None,
                    }
                    .to_string(),
                ),
                path: None,
            },
        };
    }
    LutAvailabilityStatus {
        kind: LutAvailabilityKind::Missing,
        observed_sha256: None,
        reason: Some(imported_reason.to_owned()),
        path: None,
    }
}

/// The one-word verdict of a verification.
///
/// Four labels, three styles: an over-budget difference and a mis-tagged file
/// are both `Error`-severity findings (CC6 §3.8), so they share `STATUS_DANGER`
/// and are told apart by their words. `NOT VERIFIED` is a warning, not a
/// failure: it means nobody measured, which is never the same as failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VerificationStatus {
    pub(crate) label: &'static str,
    pub(crate) color: egui::Color32,
}

/// The status one verification reports.
///
/// Precedence: nothing measured, then a tag mismatch, then a budget overrun.
/// A mis-tagged file is put first because it is never a creative choice and
/// every downstream tool will misread it, whereas a difference budget is a
/// codec measurement of a file that is still a valid deliverable.
#[must_use]
pub(crate) fn verification_status(verification: Option<&ExportVerification>) -> VerificationStatus {
    let Some(ExportVerification::Measured(verification)) = verification else {
        return VerificationStatus {
            label: "NOT VERIFIED",
            color: color::STATUS_WARNING,
        };
    };
    if !verification.tags.conforming {
        return VerificationStatus {
            label: "TAG MISMATCH",
            color: color::STATUS_DANGER,
        };
    }
    if !verification.comparison.within_budgets || !verification.technical_pass {
        return VerificationStatus {
            label: "OVER BUDGET",
            color: color::STATUS_DANGER,
        };
    }
    VerificationStatus {
        label: "VERIFIED",
        color: color::STATUS_SUCCESS,
    }
}

/// One rendered line of the verification block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerificationLine {
    pub(crate) text: String,
    pub(crate) color: egui::Color32,
}

impl VerificationLine {
    fn muted(text: String) -> Self {
        Self {
            text,
            color: color::TEXT_MUTED,
        }
    }
}

/// Hundredths of a decibel as a signed decimal, without inventing a float.
///
/// The sign is taken from the whole value rather than from its integer part:
/// `-50` hundredths is `-0.50 dB`, and `hundredths / 100` is `0` there, so
/// composing the string from the quotient's sign silently drops the minus for
/// every value in `(-1, 0)`.
#[must_use]
fn decibels(hundredths: i32) -> String {
    let sign = if hundredths < 0 { "-" } else { "" };
    let magnitude = hundredths.unsigned_abs();
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

/// A measurement against its budget, with the budget shown next to it.
fn budget_line(label: &str, measured: i64, budget: i64, units: &str) -> VerificationLine {
    let within = measured <= budget;
    VerificationLine {
        text: format!(
            "{label} {measured} {units} · budget {budget} · {}",
            if within { "within" } else { "OVER" }
        ),
        color: if within {
            color::TEXT_SECONDARY
        } else {
            color::STATUS_DANGER
        },
    }
}

/// Every line the verification block renders, in order.
///
/// A pure function of the outcome so the block is provable in a headless
/// test rather than only observable by eye. `MAX_ADVISORY_LINES` deliberately
/// does **not** apply: it governs preflight advisories, and a truncated
/// verification result would be worse than none.
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn verification_lines(
    verification: Option<&ExportVerification>,
) -> Vec<VerificationLine> {
    let status = verification_status(verification);
    let mut lines = vec![VerificationLine {
        text: status.label.to_owned(),
        color: status.color,
    }];
    let verification = match verification {
        None => {
            lines.push(VerificationLine::muted(
                "No export has been verified in this session.".to_owned(),
            ));
            return lines;
        }
        Some(ExportVerification::Unavailable(reason)) => {
            // Never a pass, and never attributed to a later measurement.
            lines.push(VerificationLine::muted(format!(
                "The encode succeeded and the file is untouched; verification could not run: \
                 {reason}"
            )));
            return lines;
        }
        Some(ExportVerification::Measured(verification)) => verification,
    };
    lines.push(VerificationLine::muted(format!(
        "{} · {} lane · decoded {}",
        verification.output_path.display(),
        match verification.delivery_bit_depth {
            DeliveryEncodeDepth::Eight => "8-bit",
            DeliveryEncodeDepth::Ten => "10-bit",
        },
        verification.decoded_pixel_format,
    )));

    lines.push(VerificationLine::muted(format!(
        "PROBED TAGS · source {}",
        verification.tags.tag_source
    )));
    for (field, expected, probed) in crate::color_qc_ui::tag_field_rows(&verification.tags) {
        lines.push(VerificationLine {
            text: format!("{field} · expected {expected} · probed {probed}"),
            color: crate::color_qc_ui::tag_field_color(&verification.tags, field),
        });
    }
    if verification.tags.conforming {
        lines.push(VerificationLine {
            text: "every probed delivery tag matches the export settings".to_owned(),
            color: color::STATUS_SUCCESS,
        });
    }
    for mismatch in &verification.tags.mismatches {
        lines.push(VerificationLine {
            text: format!(
                "MISMATCH · {} · probed {} · expected {}",
                mismatch.field, mismatch.observed, mismatch.allowed
            ),
            color: color::STATUS_DANGER,
        });
    }
    for entry in &verification.tags.not_representable {
        lines.push(VerificationLine::muted(format!(
            "NOT REPRESENTABLE · {} · expected {} · {}",
            entry.field, entry.expected, entry.reason
        )));
    }

    let comparison = &verification.comparison;
    let budgets: DeliveryBudgets = comparison.budgets;
    lines.push(VerificationLine::muted(format!(
        "DECODED vs REFERENCE · frames {}",
        comparison
            .frames
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )));
    lines.push(budget_line(
        "luma max",
        i64::from(comparison.luma.maximum_code_diff),
        i64::from(budgets.luma_max_code),
        "code",
    ));
    lines.push(budget_line(
        "luma P99",
        comparison.luma.p99_code_diff_millionths,
        budgets.luma_p99_code_millionths,
        "µcode",
    ));
    lines.push(budget_line(
        "luma mean",
        comparison.luma.mean_code_diff_millionths,
        budgets.luma_mean_code_millionths,
        "µcode",
    ));
    lines.push(budget_line(
        "RGB mean",
        comparison.combined.mean_code_diff_millionths,
        budgets.rgb_mean_code_millionths,
        "µcode (8-bit equivalent)",
    ));
    lines.push(match comparison.psnr_db_hundredths {
        Some(psnr) => VerificationLine {
            text: format!(
                "PSNR {} dB · floor {} dB · {}",
                decibels(psnr),
                decibels(budgets.psnr_floor_db_hundredths),
                if psnr >= budgets.psnr_floor_db_hundredths {
                    "within"
                } else {
                    "OVER"
                }
            ),
            color: if psnr >= budgets.psnr_floor_db_hundredths {
                color::TEXT_SECONDARY
            } else {
                color::STATUS_DANGER
            },
        },
        // `None` is the degenerate zero-MSE case, not a missing measurement.
        None => VerificationLine {
            text: "PSNR — · the 8-bit-equivalent MSE was exactly zero".to_owned(),
            color: color::STATUS_SUCCESS,
        },
    });
    for (label, channel) in [
        ("R", &comparison.red),
        ("G", &comparison.green),
        ("B", &comparison.blue),
    ] {
        lines.push(VerificationLine::muted(format!(
            "{label} max {} · P99 {} µcode · mean {} µcode (not gated)",
            channel.maximum_code_diff,
            channel.p99_code_diff_millionths,
            channel.mean_code_diff_millionths
        )));
    }
    lines.push(VerificationLine::muted(
        comparison.rgb_extremes_note.clone(),
    ));

    let ycbcr = &comparison.decoded_ycbcr;
    lines.push(VerificationLine::muted(format!(
        "DECODED Y′CbCr · {}-bit native planes",
        ycbcr.bit_depth
    )));
    for (label, plane) in [("Y′", &ycbcr.luma), ("Cb", &ycbcr.cb), ("Cr", &ycbcr.cr)] {
        lines.push(VerificationLine::muted(format!(
            "{label} below {} px ({} bp) · above {} px ({} bp)",
            plane.below_count,
            plane.below_basis_points,
            plane.above_count,
            plane.above_basis_points
        )));
    }
    for exception in &verification.exceptions {
        lines.push(VerificationLine {
            text: format!(
                "{:?} · {} · {}",
                exception.severity, exception.code, exception.message
            ),
            color: crate::color_qc_ui::severity_color(exception.severity),
        });
    }
    lines
}

/// The loudness target one export job runs under (AU3 §6.5).
///
/// `None` — the default — leaves `ExportSettings.loudness_normalization`
/// unset, and the export encodes the master exactly as it is mixed. `Some` is
/// always the delivery profile's own published target, from the one
/// aspect-to-profile table the Mixer's bars read, so the figure the operator
/// monitored against is the figure the file is brought to.
#[must_use]
pub(crate) fn export_loudness_target(
    normalize: bool,
    aspect: Option<DeliveryAspect>,
) -> Option<LoudnessTarget> {
    normalize.then(|| export_delivery_profile(aspect).loudness_target())
}

/// The `ExportSettings` the dialog will encode.
///
/// Bitrates, codecs, and `delivery_color` come from the profile's
/// [`DeliveryProfile::export_settings`]. Frame size, FPS, and the loudness
/// job-parameter stay the dialog's overlay so those controls keep writing
/// what they claim.
#[must_use]
fn dialog_export_settings(
    document: &Document,
    dialog: &ExportDialog,
    fps: Rational,
    cancellation: ExportCancellation,
) -> ExportSettings {
    dialog
        .conformance_key(0, 0)
        .settings(document, fps, cancellation)
}

/// The `Loudness` checkbox's label for one delivery profile (AU3 §6.5).
///
/// The target is named in the sentence rather than left to a tooltip: ticking
/// a box called "normalize" without seeing the number it normalizes to is the
/// operator agreeing to something they cannot read.
#[must_use]
pub(crate) fn export_loudness_label(profile: DeliveryProfile) -> String {
    let target = profile.loudness_target();
    format!(
        "Normalize to {} target ({} LUFS, {} dBTP)",
        profile.as_str(),
        decibels(target.integrated_lufs_hundredths),
        decibels(target.true_peak_ceiling_dbtp_hundredths)
    )
}

/// The dialog's `Loudness` row: the checkbox and the muted line under it.
///
/// Free rather than inline, like [`export_job_body`], so a headless test can
/// measure, paint, and click the row the operator sees without a
/// `KinewrightApp`. Returns the checkbox's response for the same reason.
fn loudness_row(
    ui: &mut egui::Ui,
    normalize: &mut bool,
    profile: DeliveryProfile,
) -> egui::Response {
    let response = ui
        .horizontal_wrapped(|ui| {
            ui.label("Loudness");
            ui.checkbox(normalize, export_loudness_label(profile))
        })
        .inner;
    ui.add(
        egui::Label::new(egui::RichText::new(EXPORT_LOUDNESS_NOTE).color(color::TEXT_MUTED)).wrap(),
    );
    response
}

/// Hundredths of a decibel with an explicit sign, for a **change** rather than
/// a level: `+6.40 dB` of applied gain reads as a direction, `6.40` does not.
#[must_use]
fn signed_decibels(hundredths: i32) -> String {
    if hundredths < 0 {
        decibels(hundredths)
    } else {
        format!("+{}", decibels(hundredths))
    }
}

/// A measured figure in hundredths, or the dash the Mixer's readouts use for a
/// value the meter never produced (AU3 §4.4, E10).
#[must_use]
fn optional_decibels(hundredths: Option<i32>) -> String {
    hundredths.map_or_else(|| crate::mixer_pane_ui::LOUDNESS_NONE.to_owned(), decibels)
}

/// The one-word verdict of the decoded audio measurement (AU3 §6.6).
///
/// Five labels, four styles, and its **own** line: the picture verdict's four
/// labels (CC6 §8.4) describe a comparison against difference budgets, and
/// folding a loudness reading into them would make one word answer two
/// unrelated questions. `AUDIO MEASURED` is the no-target case: without a
/// target there is nothing to conform to, so the block reports a measurement
/// and claims nothing (AU3 §5.3 F8).
#[must_use]
pub(crate) fn audio_verification_status(
    verification: Option<&ExportAudioVerification>,
) -> VerificationStatus {
    let Some(ExportAudioVerification::Measured(verification)) = verification else {
        return VerificationStatus {
            label: "AUDIO NOT VERIFIED",
            color: color::STATUS_WARNING,
        };
    };
    if verification
        .exceptions
        .iter()
        .any(|exception| exception.severity == QaSeverity::Error)
    {
        return VerificationStatus {
            label: "AUDIO OVER CEILING",
            color: color::STATUS_DANGER,
        };
    }
    if !verification.exceptions.is_empty() {
        return VerificationStatus {
            label: "AUDIO OFF TARGET",
            color: color::STATUS_WARNING,
        };
    }
    if verification.target.is_none() {
        return VerificationStatus {
            label: "AUDIO MEASURED",
            color: color::TEXT_SECONDARY,
        };
    }
    VerificationStatus {
        label: "AUDIO VERIFIED",
        color: color::STATUS_SUCCESS,
    }
}

/// The two readings a verification with a target reports: how far the decoded
/// file landed from it, and whether it stayed under its ceiling.
fn target_readings(
    measured: &kinewright_core::AudioLoudness,
    target: LoudnessTarget,
) -> Vec<VerificationLine> {
    let integrated = measured.integrated_lufs_hundredths;
    let within = integrated.is_some_and(|value| {
        (value - target.integrated_lufs_hundredths).abs() <= target.tolerance_lu_hundredths
    });
    let peak = measured.true_peak_dbtp_hundredths;
    // Digital silence has no true peak, which is under every ceiling.
    let under_ceiling = peak.is_none_or(|value| value <= target.true_peak_ceiling_dbtp_hundredths);
    vec![
        VerificationLine {
            text: format!(
                "integrated {} LUFS · target {} ±{} · {}",
                optional_decibels(integrated),
                decibels(target.integrated_lufs_hundredths),
                decibels(target.tolerance_lu_hundredths),
                if within { "within" } else { "OFF" }
            ),
            color: if within {
                color::TEXT_SECONDARY
            } else {
                color::STATUS_WARNING
            },
        },
        VerificationLine {
            text: format!(
                "true peak {} dBTP · ceiling {} · {}",
                optional_decibels(peak),
                decibels(target.true_peak_ceiling_dbtp_hundredths),
                if under_ceiling { "within" } else { "OVER" }
            ),
            color: if under_ceiling {
                color::TEXT_SECONDARY
            } else {
                color::STATUS_DANGER
            },
        },
    ]
}

/// The same two readings when nothing was asked for: the profile's target is
/// printed beside them as a reference, and neither line carries a verdict.
fn reference_readings(
    measured: &kinewright_core::AudioLoudness,
    profile: DeliveryProfile,
) -> Vec<VerificationLine> {
    let reference = profile.loudness_target();
    vec![
        VerificationLine::muted(format!(
            "integrated {} LUFS · reference {} ±{} ({}) · not normalized",
            optional_decibels(measured.integrated_lufs_hundredths),
            decibels(reference.integrated_lufs_hundredths),
            decibels(reference.tolerance_lu_hundredths),
            profile.as_str()
        )),
        VerificationLine::muted(format!(
            "true peak {} dBTP · reference {}",
            optional_decibels(measured.true_peak_dbtp_hundredths),
            decibels(reference.true_peak_ceiling_dbtp_hundredths)
        )),
    ]
}

/// Every line the `AUDIO` sub-block renders, in order (AU3 §6.6).
///
/// Pure, like [`verification_lines`], and uncapped for the same reason.
/// `profile` is the dialog's current delivery profile: with no target its
/// published loudness target is printed as a **reference** the operator can
/// read the file against, never as a budget the file was held to.
#[must_use]
pub(crate) fn audio_verification_lines(
    verification: Option<&ExportAudioVerification>,
    report: Option<&ExportAudioReport>,
    profile: DeliveryProfile,
) -> Vec<VerificationLine> {
    let status = audio_verification_status(verification);
    let mut lines = vec![VerificationLine {
        text: status.label.to_owned(),
        color: status.color,
    }];
    let verification = match verification {
        None => {
            lines.push(VerificationLine::muted(
                "No export has had its audio verified in this session.".to_owned(),
            ));
            return lines;
        }
        Some(ExportAudioVerification::Unavailable(reason)) => {
            // The encode is not in question here: only the measurement is.
            lines.push(VerificationLine::muted(format!(
                "The encode succeeded and the file is untouched; audio verification could not \
                 run: {reason}"
            )));
            return lines;
        }
        Some(ExportAudioVerification::Measured(verification)) => verification,
    };
    let measured = &verification.measured;
    lines.extend(verification.target.map_or_else(
        || reference_readings(measured, profile),
        |target| target_readings(measured, target),
    ));
    lines.push(VerificationLine::muted(format!(
        "loudness range {} LU",
        optional_decibels(measured.loudness_range_lu_hundredths)
    )));
    lines.push(VerificationLine::muted(match report {
        None => "normalization off".to_owned(),
        Some(report) => match &report.skipped_reason {
            Some(reason) => format!("normalization skipped: {reason}"),
            None => format!(
                "normalization gain {} dB · limiter passes {} · reduction {} dB · {}",
                signed_decibels(report.applied_gain_hundredths),
                report.limiter_passes,
                decibels(report.peak_reduction_hundredths),
                if report.on_target {
                    "on target"
                } else {
                    "off target"
                }
            ),
        },
    }));
    for exception in &verification.exceptions {
        lines.push(VerificationLine {
            text: format!(
                "{:?} · {} · {}",
                exception.severity, exception.code, exception.message
            ),
            color: crate::color_qc_ui::severity_color(exception.severity),
        });
    }
    lines
}

/// The reason a cancelled export reports no verification (CC6 §6.5).
pub(crate) const EXPORT_CANCELLED_BEFORE_VERIFICATION: &str = "cancelled before verification";

/// The reason a finished encode the operator cancelled reports no
/// verification, if they cancelled it.
///
/// `Some` means the operator pressed Cancel while the encode was finishing, so
/// no verification was started: the file is written and untouched, and the
/// dialog says `NOT VERIFIED` with the reason rather than a pass, a failure,
/// or a frozen progress bar. Cancellation cannot un-write a finished file, and
/// this never tries to.
#[must_use]
fn cancelled_before_verification(cancellation: &ExportCancellation) -> Option<&'static str> {
    cancellation
        .is_cancelled()
        .then_some(EXPORT_CANCELLED_BEFORE_VERIFICATION)
}

/// What the export worker reports about the file it just wrote (CC6 §6.5).
///
/// `None` when there is nothing to describe: the encode did not succeed, so no
/// file exists to measure.
///
/// **A verification never fails an export, and it never takes the worker down
/// with it.** The measurement decodes a file with a third-party backend, and a
/// backend that unwinds must not lose an encode that already succeeded, so the
/// call is contained exactly as `export_queue::verify_output` contains the
/// agent's: a panic becomes `Unavailable`, the dialog says `NOT VERIFIED`, and
/// the finished file is reported at the path the operator chose. The file is
/// never moved, renamed, or altered here for any outcome.
///
/// Cancellation is checked before the measurement rather than inside it:
/// cancelling is the operator saying "stop working", the encode has already
/// succeeded, and skipping the verification is the only thing left that
/// cancellation can honour.
fn worker_verification<T>(
    encode: &Result<T, MediaError>,
    cancellation: &ExportCancellation,
    measure: impl FnOnce() -> Result<DeliveryVerification, MediaError>,
) -> Option<ExportVerification> {
    Some(
        match contained_measurement(encode, cancellation, "delivery verification", measure)? {
            Ok(verification) => ExportVerification::Measured(Box::new(verification)),
            Err(error) => ExportVerification::Unavailable(error),
        },
    )
}

/// What the export worker reports about the written file's audio (AU3 §6.5).
///
/// [`worker_verification`]'s twin, under the same rules and through the same
/// containment: a decoded audio measurement never fails an export, never moves
/// or alters the file, and never crosses the worker as a panic. It runs
/// whether or not normalization was asked for, with exactly the target the job
/// ran under, so `None` produces a measurement rather than a conformance
/// claim.
fn worker_audio_verification<T>(
    encode: &Result<T, MediaError>,
    cancellation: &ExportCancellation,
    measure: impl FnOnce() -> Result<DeliveryAudioVerification, MediaError>,
) -> Option<ExportAudioVerification> {
    Some(
        match contained_measurement(encode, cancellation, "delivery audio verification", measure)? {
            Ok(verification) => ExportAudioVerification::Measured(Box::new(verification)),
            Err(error) => ExportAudioVerification::Unavailable(error),
        },
    )
}

/// One contained post-export measurement: `None` when the encode wrote no file
/// to measure, `Err(reason)` when the measurement could not run, `Ok` when it
/// did.
///
/// Both verification halves share this so a panicking backend, a refusal, and
/// a cancellation are contained identically on each, and neither can grow its
/// own rule for the same three outcomes.
fn contained_measurement<T, V>(
    encode: &Result<T, MediaError>,
    cancellation: &ExportCancellation,
    what: &str,
    measure: impl FnOnce() -> Result<V, MediaError>,
) -> Option<Result<V, WorkerError>> {
    if encode.is_err() {
        return None;
    }
    if cancelled_before_verification(cancellation).is_some() {
        // The cancellation collapse travels typed (§7 rule 7): a cancelled
        // verification notes nothing, and only the `Cancelled` value — never
        // a string — can carry that.
        return Some(Err(WorkerError::Media(MediaError::Cancelled)));
    }
    Some(
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(measure)) {
            Ok(Ok(measured)) => Ok(measured),
            Ok(Err(error)) => Err(WorkerError::Media(error)),
            Err(payload) => Err(WorkerError::Untyped(format!(
                "{what} panicked: {}",
                panic_message(payload.as_ref())
            ))),
        },
    )
}

/// The message a panic payload carries, when it carries one at all.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string))
        .unwrap_or_else(|| "unknown panic payload".to_owned())
}

/// Which half of the export job the dialog is showing.
///
/// A verification decodes the finished file and re-renders a bounded frame
/// sample, which sends no `ExportProgress` at all. Left as a progress bar, that
/// reads as a hung encode at 100 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportStage {
    Encoding,
    Verifying,
}

/// The stage one progress report describes.
///
/// `total_frames == 0` is the pre-roll before the encoder has counted the
/// document, not a finished encode, so it stays `Encoding`.
#[must_use]
pub(crate) const fn export_stage(progress: &ExportProgress) -> ExportStage {
    if progress.total_frames > 0 && progress.completed_frames >= progress.total_frames {
        ExportStage::Verifying
    } else {
        ExportStage::Encoding
    }
}

/// What the dialog says while the finished file is being measured (CC6 §8.4).
pub(crate) const VERIFYING_STAGE_NOTE: &str = "Verifying export… the file is written and is never \
     moved, renamed, or altered by this measurement.";

/// What Cancel means once the encode has finished (CC6 §6.5).
pub(crate) const CANCEL_DURING_VERIFICATION_HINT: &str = "Cancelling during verification skips the measurement; a file that has already been written \
     stays exactly where it is.";

/// The running job's half of the dialog: which wait this is, and Cancel.
///
/// Returns whether Cancel was pressed, so the caller keeps the borrow of `self`
/// the window closure cannot have.
///
/// Free rather than a method so a headless test can paint it: this is the one
/// part of the body whose text is prose, and a sentence assembled from
/// implicitly concatenated literals silently keeps the indentation between
/// them, which reaches the operator as a run of spaces mid-sentence.
fn export_job_body(ui: &mut egui::Ui, progress: &ExportProgress) -> bool {
    match export_stage(progress) {
        ExportStage::Encoding => {
            #[allow(clippy::cast_precision_loss)]
            let fraction = if progress.total_frames == 0 {
                0.0
            } else {
                progress.completed_frames as f32 / progress.total_frames as f32
            };
            ui.add(
                egui::ProgressBar::new(fraction)
                    .show_percentage()
                    .text(format!(
                        "{} / {} frames",
                        progress.completed_frames, progress.total_frames
                    )),
            );
            ui.colored_label(color::TEXT_SECONDARY, "Encoding on background worker");
        }
        ExportStage::Verifying => {
            ui.colored_label(color::TEXT_SECONDARY, VERIFYING_STAGE_NOTE);
        }
    }
    ui.add(egui::Button::image_and_text(
        Icon::Stop.image(size::ICON_MD),
        "Cancel export",
    ))
    .on_hover_text(CANCEL_DURING_VERIFICATION_HINT)
    .clicked()
}

/// The line under the verification block that reaches the Colour QC window.
///
/// A **button**, not a label: it names another surface by its menu path, and a
/// sentence that tells the operator where to click is a control that has
/// forgotten it is one. Returned rather than acted on so the caller keeps the
/// borrow of `self` the window closure cannot have.
pub(crate) fn color_qc_link(ui: &mut egui::Ui) -> egui::Response {
    ui.add(egui::Button::new(
        "Per-pixel range, gamut, skin, and per-node detail…",
    ))
    .on_hover_text(crate::color_qc_ui::COLOR_QC_BANNER)
}

/// Draw the verification block. Every line, uncapped, in the order
/// [`verification_lines`] produced them, then the `AUDIO` sub-block in the
/// order [`audio_verification_lines`] produced its own (AU3 §6.6).
pub(crate) fn verification_block(
    ui: &mut egui::Ui,
    verification: Option<&ExportVerification>,
    audio: Option<&ExportAudioVerification>,
    report: Option<&ExportAudioReport>,
    profile: DeliveryProfile,
) {
    ui.label(theme::caps_label(
        "DELIVERY VERIFICATION",
        color::TEXT_MUTED,
    ));
    for line in verification_lines(verification) {
        ui.add(egui::Label::new(egui::RichText::new(line.text).color(line.color)).wrap());
    }
    ui.label(theme::caps_label("AUDIO", color::TEXT_MUTED));
    for line in audio_verification_lines(audio, report, profile) {
        ui.add(egui::Label::new(egui::RichText::new(line.text).color(line.color)).wrap());
    }
}

/// Everything the export dialog's body paints that [`ExportDialog`] does not
/// itself carry, gathered once so the body can be a free function.
struct ExportDialogBodyContext<'a> {
    project_color_pipeline: &'a [String],
    color_pipeline_reset_needed: bool,
    conformance: &'a Result<ExportConformance, DeliveryVariantError>,
    export_blocked: bool,
    caption_cues: &'a Result<Vec<CaptionCue>, String>,
    /// The running movie export's latest progress, when one is running.
    job_progress: Option<&'a ExportProgress>,
    /// An export of another kind is running.
    other_export: bool,
    project: u64,
    revision: u64,
}

/// One thing the body's widgets asked for on this frame.
///
/// Collected rather than acted on inside the window, because every one of them
/// needs the `&mut KinewrightApp` the window body has borrowed away.
#[derive(Clone, Copy)]
enum ExportDialogRequest {
    Browse,
    Start,
    Cancel,
    ResetColorPipeline,
    OpenColorQc,
    SaveCaptions(CaptionFormat),
}

/// The scrolling body of the export dialog (CC6 §8.4, AU3 §6.5-§6.7).
///
/// A free function over `&mut ExportDialog` rather than a `KinewrightApp`
/// method: `KinewrightApp::new` needs a live GPU media engine, so this is the
/// only shape in which a headless test can paint the whole body at a chosen
/// width and measure what it costs.
#[allow(clippy::too_many_lines)]
fn export_dialog_body(
    ui: &mut egui::Ui,
    dialog: &mut ExportDialog,
    cx: &ExportDialogBodyContext<'_>,
) -> Vec<ExportDialogRequest> {
    let &ExportDialogBodyContext {
        project_color_pipeline,
        color_pipeline_reset_needed,
        conformance,
        export_blocked,
        caption_cues,
        job_progress,
        other_export,
        project,
        revision,
    } = cx;
    let (project_size, _) = dialog.project_format;
    let mut requests = Vec::new();
    ui.label(theme::caps_label("DELIVERABLE", color::TEXT_MUTED));
    ui.label(
        egui::RichText::new("H.264 video · AAC audio · MP4 container").color(color::TEXT_SECONDARY),
    );
    ui.add_space(space::TWO);
    if let Some(delivery) = dialog.hdr_delivery() {
        delivery.show(ui, job_progress.is_some());
    }
    ui.label(theme::caps_label("COLOR PIPELINE", color::TEXT_MUTED));
    for stage in project_color_pipeline {
        ui.add(egui::Label::new(egui::RichText::new(stage).color(color::TEXT_SECONDARY)).wrap());
    }
    if color_pipeline_reset_needed {
        ui.colored_label(
            color::STATUS_DANGER,
            "BLOCKED · Managed SDR export requires a compatible project colour pipeline.",
        );
        if ui
            .add(
                egui::Button::new("Reset to Managed SDR")
                    .fill(color::ACCENT_WASH)
                    .stroke(egui::Stroke::new(1.0, color::STATUS_DANGER)),
            )
            .clicked()
        {
            requests.push(ExportDialogRequest::ResetColorPipeline);
        }
    }
    match conformance {
        Ok(conformance) => {
            for issue in &conformance.blocking {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!(
                            "BLOCKED · {} ({})",
                            issue.message, issue.code
                        ))
                        .color(color::STATUS_DANGER),
                    )
                    .wrap(),
                );
            }
            for issue in conformance.advisory.iter().take(MAX_ADVISORY_LINES) {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("REVIEW · {} ({})", issue.message, issue.code))
                            .color(color::STATUS_WARNING),
                    )
                    .wrap(),
                );
            }
            if let Some(hidden) = conformance
                .advisory
                .len()
                .checked_sub(MAX_ADVISORY_LINES)
                .filter(|hidden| *hidden > 0)
            {
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!("… and {hidden} more advisory finding(s)"),
                );
            }
        }
        Err(error) => {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!(
                        "BLOCKED · delivery conformance could not run: {error}"
                    ))
                    .color(color::STATUS_DANGER),
                )
                .wrap(),
            );
        }
    }
    ui.add_space(space::TWO);
    let before_aspect = dialog.delivery_aspect;
    ui.horizontal(|ui| {
        ui.label("Delivery");
        let delivery = egui::ComboBox::from_id_salt("export-delivery-aspect")
            .selected_text(
                dialog
                    .delivery_aspect
                    .map_or("Master", DeliveryAspect::as_str),
            )
            .show_ui(ui, |ui| {
                let master = ui.selectable_value(&mut dialog.delivery_aspect, None, "Master");
                record_strip_rect("export_delivery_master", master.rect);
                for aspect in DeliveryAspect::ALL {
                    ui.selectable_value(&mut dialog.delivery_aspect, Some(aspect), aspect.as_str());
                }
            });
        record_strip_rect("export_delivery", delivery.response.rect);
        if (dialog.delivery_aspect).is_some_and(|aspect| !aspect.has_shape_of(project_size)) {
            ui.label("Focal point");
            ui.add(
                egui::DragValue::new(&mut dialog.focus_x_percent)
                    .range(0..=100)
                    .suffix("% x"),
            );
            ui.add(
                egui::DragValue::new(&mut dialog.focus_y_percent)
                    .range(0..=100)
                    .suffix("% y"),
            );
        }
    });
    if dialog.delivery_aspect != before_aspect {
        (dialog.width, dialog.height) =
            (dialog.delivery_aspect).map_or(project_size, DeliveryAspect::resolution);
    }
    if dialog.hdr_delivery().is_none() {
        ui.horizontal_wrapped(|ui| {
            ui.label("Delivery depth");
            for depth in DeliveryEncodeDepth::ALL {
                ui.radio_value(
                    &mut dialog.delivery_bit_depth,
                    depth,
                    match depth {
                        DeliveryEncodeDepth::Eight => "8-bit H.264",
                        DeliveryEncodeDepth::Ten => "10-bit H.264",
                    },
                );
            }
            ui.colored_label(color::TEXT_MUTED, "a job parameter, not a document edit");
        });
    }
    let loudness_profile = export_delivery_profile(dialog.delivery_aspect);
    loudness_row(ui, &mut dialog.normalize_loudness, loudness_profile);
    ui.add_space(space::TWO);
    egui::Grid::new("export-settings")
        .num_columns(2)
        .spacing(egui::vec2(space::THREE, space::TWO))
        .show(ui, |ui| {
            ui.label("Output");
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    theme::apply_input_visuals(ui);
                    ui.add(egui::TextEdit::singleline(&mut dialog.output).desired_width(320.0));
                });
                if ui
                    .add(
                        egui::Button::image_and_text(Icon::Folder.image(size::ICON_MD), "Browse…")
                            .fill(color::SURFACE_RAISED),
                    )
                    .clicked()
                {
                    requests.push(ExportDialogRequest::Browse);
                }
            });
            ui.end_row();
            ui.label("Frame size");
            ui.horizontal(|ui| {
                if let Some(aspect) = dialog.delivery_aspect {
                    let (width, height) = aspect.resolution();
                    ui.colored_label(color::TEXT_SECONDARY, format!("{width} × {height}"));
                    ui.colored_label(
                        color::TEXT_MUTED,
                        format!("locked by the {} delivery profile", aspect.as_str()),
                    );
                } else {
                    ui.add(egui::DragValue::new(&mut dialog.width).range(2..=16_384));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut dialog.height).range(2..=16_384));
                }
            });
            ui.end_row();
            ui.label("FPS");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut dialog.fps_numerator).range(1..=120_000));
                ui.label("/");
                ui.add(egui::DragValue::new(&mut dialog.fps_denominator).range(1..=10_000));
            });
            ui.end_row();
            ui.label("Captions");
            ui.horizontal(|ui| {
                let enabled = caption_cues.is_ok();
                let disabled_reason = caption_cues.as_ref().err().map_or("", String::as_str);
                if ui
                    .add_enabled(enabled, egui::Button::new("Save .srt"))
                    .on_disabled_hover_text(disabled_reason)
                    .clicked()
                {
                    requests.push(ExportDialogRequest::SaveCaptions(CaptionFormat::Srt));
                }
                if ui
                    .add_enabled(enabled, egui::Button::new("Save .vtt"))
                    .on_disabled_hover_text(disabled_reason)
                    .clicked()
                {
                    requests.push(ExportDialogRequest::SaveCaptions(CaptionFormat::Vtt));
                }
            });
            ui.end_row();
        });
    ui.separator();
    if let Some(progress) = job_progress {
        if export_job_body(ui, progress) {
            requests.push(ExportDialogRequest::Cancel);
        }
    } else {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let export = ui.add_enabled(
                !export_blocked && !other_export,
                egui::Button::image_and_text(Icon::Export.image(size::ICON_MD), "Export MP4")
                    .fill(color::ACCENT_WASH)
                    .stroke(egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER)),
            );
            crate::mixer_ui::record_strip_rect("export_movie_start", export.rect);
            if export
                .on_disabled_hover_text(if color_pipeline_reset_needed {
                    "Reset the project colour pipeline before exporting."
                } else if other_export {
                    ANOTHER_EXPORT
                } else {
                    "Resolve every blocking delivery-conformance issue before exporting."
                })
                .clicked()
            {
                requests.push(ExportDialogRequest::Start);
            }
        });
    }
    if !export_blocked && let Some(review) = dialog.current_review(project, revision) {
        ui.separator();
        if let Some(text) = review.light_label() {
            ui.colored_label(color::TEXT_SECONDARY, text);
        }
        verification_block(
            ui,
            review.picture.as_ref(),
            dialog.audio_verification.as_ref(),
            dialog.audio_report.as_ref(),
            loudness_profile,
        );
        if color_qc_link(ui).clicked() {
            requests.push(ExportDialogRequest::OpenColorQc);
        }
    }
    requests
}

impl ExportDialog {
    fn take_size(&mut self, size: (u32, u32)) {
        self.project_format.0 = size;
        (self.width, self.height) = self
            .delivery_aspect
            .map_or(size, DeliveryAspect::resolution);
    }

    fn take_rate(&mut self, rate: Rational) {
        self.project_format.1 = rate;
        (self.fps_numerator, self.fps_denominator) = (rate.numerator(), rate.denominator());
    }

    /// Take what changed in the project since, and keep what was typed for the
    /// rest.
    fn follow(&mut self, document: &Document) {
        let (size, rate) = self.project_format;
        if size != document.resolution {
            self.take_size(document.resolution);
        }
        if rate != document.fps {
            self.take_rate(document.fps);
        }
    }
}

impl KinewrightApp {
    pub(crate) fn open_export_dialog(&mut self) {
        let document = Arc::clone(&self.focused().document);
        self.export_dialog.take_size(document.resolution);
        self.export_dialog.take_rate(document.fps);
        if let Some(project_path) = &self.focused().project_path {
            self.export_dialog.output = project_path.with_extension("mp4").display().to_string();
        }
        self.export_dialog.open = true;
    }

    pub(crate) fn choose_export_output(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("MPEG-4 video", &["mp4"])
            .set_file_name("export.mp4")
            .save_file()
        else {
            return;
        };
        self.export_dialog.output = path.display().to_string();
    }

    /// Materialize the exact document the export will render and run both
    /// fail-closed gates before any encoder work starts: the delivery
    /// colour/structural conformance contract, then source media availability.
    ///
    /// Returns `None` after recording the human-readable refusal.
    fn export_delivery_document(&mut self) -> Option<Arc<Document>> {
        let document = if let Some(aspect) = self.export_dialog.delivery_aspect {
            let variant = match DeliveryVariant::new(
                aspect,
                self.export_dialog.focus_x_percent,
                self.export_dialog.focus_y_percent,
            ) {
                Ok(variant) => variant,
                // Appendix B row 49.
                Err(error) => {
                    self.note_delivery_variant_refusal(&error);
                    return None;
                }
            };
            match document_for_delivery_variant(&self.focused().document, variant) {
                Ok(document) => Arc::new(document),
                // Appendix B row 50.
                Err(error) => {
                    self.note_delivery_variant_refusal(&error);
                    return None;
                }
            }
        } else {
            Arc::clone(&self.focused().document)
        };
        let key = self
            .export_dialog
            .conformance_key(self.focused().id, self.focused().revision.0);
        let conformance = match document
            .validate()
            .map_err(DeliveryVariantError::from)
            .and_then(|()| export_conformance(&document, key))
        {
            Ok(conformance) => conformance,
            // Appendix B row 51.
            Err(error) => {
                self.note_delivery_variant_refusal(&error);
                return None;
            }
        };
        if !conformance.export_ready() {
            // Appendix B row 52.
            self.note_export_refusal(conformance.summary());
            return None;
        }
        let media_preflight = export_media_preflight(&document, self.focused().analysis().as_ref());
        if !media_preflight.export_ready() {
            // Appendix B row 53.
            self.note_export_refusal(media_preflight.summary());
            return None;
        }
        let lut_preflight = export_lut_preflight(
            &document,
            self.focused().lut_store.as_ref(),
            self.focused().lut_store_error.as_deref(),
        );
        if !lut_preflight.export_ready() {
            // Appendix B row 54.
            self.note_export_refusal(lut_preflight.summary());
            return None;
        }
        Some(document)
    }

    /// Appendix B rows 52-59: an `export_unclassified` refusal.
    ///
    /// The subject is `ExportJob` and carries no id: the app runs one export at
    /// a time, and eleven of the thirteen `Export` rows fire from
    /// `export_delivery_document()` and the preflight **before** `export_job`
    /// is assigned, so there is no job in existence to name (`IN1b` §3.3
    /// rule 18). One export attempt is one problem, not one per check it runs.
    fn note_export_refusal(&mut self, observed: impl Into<String>) {
        self.note_label(LabelIncident::Export, IncidentSubject::ExportJob, observed);
    }

    /// Appendix B rows 49-51: a [`DeliveryVariantError`], whose code and
    /// evidence core resolves together (`IN1b` §3.4 rule 24) —
    /// `InvalidDocument` delegates to the inner rejection's own family and the
    /// other two answer `delivery_variant_rejected`.
    fn note_delivery_variant_refusal(&mut self, error: &DeliveryVariantError) {
        let revision = self.focused().revision;
        self.note_observation(error.incident_observation(IncidentSubject::ExportJob, revision));
    }

    /// Keep the dialog's frame size equal to the raster the delivery gate
    /// validates. A no-op for a Master export, whose frame size is the
    /// operator's to choose.
    fn lock_frame_size_to_delivery_aspect(&mut self) {
        (self.export_dialog.width, self.export_dialog.height) = export_frame_size(
            self.export_dialog.delivery_aspect,
            self.export_dialog.width,
            self.export_dialog.height,
        );
    }

    /// The conformance report for the dialog's current settings, recomputed
    /// only when one of its inputs actually changes.
    ///
    /// Conformance clones the document, materializes the delivery
    /// reframe, and touches the filesystem once per source asset. An open
    /// dialog repaints continuously, so running it unconditionally put all of
    /// that on the UI thread every frame. `start_export` re-validates
    /// independently, so a stale cache can never admit an export.
    ///
    /// The error stays typed (`IN2B` §6 seam 8): `DeliveryVariantError` is
    /// `Clone`, so the cache keeps the refusal `export_conformance` already
    /// returns, and the render interpolates its `Display` — the same text
    /// the label shows today.
    fn cached_export_conformance(&mut self) -> Result<ExportConformance, DeliveryVariantError> {
        let key = self
            .export_dialog
            .conformance_key(self.focused().id, self.focused().revision.0);
        // Site 7's edge (`IN2B` §7 rule 3): a cache hit re-serves
        // silently — same key, same episode. Only a miss computes, and
        // only a failed compute notes.
        let document = Arc::clone(&self.focused().document);
        let cache = &mut self
            .export_dialog
            .conformance_cache
            .as_mut()
            .expect("the dialog follows the focused project before preflight")
            .checked;
        if let Some((cached_key, cached)) = cache.as_ref()
            && *cached_key == key
        {
            return cached.clone();
        }
        let result = cached_conformance(cache, key, |key| {
            let delivery = document_for_delivery_profile(
                &document,
                export_delivery_profile(key.aspect),
                key.focus_x_percent,
                key.focus_y_percent,
            )?;
            export_conformance(&delivery, key)
        });
        if let Err(error) = &result {
            let revision = self.focused().revision;
            self.note_observation(conformance_panel_observation(error, revision));
        }
        result
    }

    fn export_edit_pending(&self) -> bool {
        let session = self.focused();
        session.history_pending()
            || session
                .ja1
                .as_ref()
                .is_some_and(crate::ja1_attachment::Ja1Attachment::manual_edits_pending)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn start_export(&mut self) {
        if self.export_job.is_some() || self.export_edit_pending() {
            return;
        }
        // A retry can fail preflight before it has a worker or a new review.
        self.export_dialog.verification = None;
        self.export_dialog.audio_report = None;
        self.export_dialog.audio_verification = None;
        self.lock_frame_size_to_delivery_aspect();
        if self.focused().document.duration <= TimeCode::ZERO {
            self.note_export_refusal("Add a clip to the timeline before exporting");
            return;
        }
        if !self.export_dialog.width.is_multiple_of(2)
            || !self.export_dialog.height.is_multiple_of(2)
        {
            self.note_export_refusal("H.264 export width and height must be even");
            return;
        }
        let fps = match Rational::new(
            self.export_dialog.fps_numerator,
            self.export_dialog.fps_denominator,
        ) {
            Ok(fps) => fps,
            Err(error) => {
                self.note_export_refusal(format!("Invalid export frame rate: {error}"));
                return;
            }
        };
        let mut output = PathBuf::from(self.export_dialog.output.trim());
        if output.as_os_str().is_empty() {
            self.note_export_refusal("Choose an export output path");
            return;
        }
        if output.extension().is_none() {
            output.set_extension("mp4");
            self.export_dialog.output = output.display().to_string();
        }
        let cancellation = ExportCancellation::default();
        let Some(document) = self.export_delivery_document() else {
            return;
        };
        let depth = self.export_dialog.delivery().depth();
        let profile = export_delivery_profile(self.export_dialog.delivery_aspect);
        let settings =
            dialog_export_settings(&document, &self.export_dialog, fps, cancellation.clone());
        let (progress_tx, progress_rx) = crossbeam_channel::unbounded();
        let (result_tx, result_rx) = mpsc::channel();
        let media = self.focused().media().exporter;
        let worker_analysis = Arc::clone(&self.focused().analysis());
        let worker_store = self.focused().lut_store.clone();
        let worker_store_error = self.focused().lut_store_error.clone();
        let worker_document = document;
        let worker_output = output.clone();
        let spawn = thread::Builder::new()
            .name("kinewright-export".to_owned())
            .spawn(move || {
                let media_preflight =
                    export_media_preflight(&worker_document, worker_analysis.as_ref());
                let lut_preflight = export_lut_preflight(
                    &worker_document,
                    worker_store.as_ref(),
                    worker_store_error.as_deref(),
                );
                let verify_document = Arc::clone(&worker_document);
                let verify_settings = settings.clone();
                let result = worker_conformance(&worker_document, profile, &settings).and_then(
                    |conformance| {
                        run_export_after_preflight(
                            &conformance,
                            &media_preflight,
                            &lut_preflight,
                            || {
                                media.export_document_reporting(
                                    worker_document,
                                    &worker_output,
                                    settings,
                                    progress_tx,
                                )
                            },
                        )
                    },
                );
                let request =
                    DeliveryVerificationRequest::new(depth, verify_settings.delivery_color.clone());
                let verification =
                    worker_verification(&result, &verify_settings.cancellation, || {
                        worker_analysis.verify_delivery_output(
                            verify_document,
                            &worker_output,
                            &verify_settings,
                            request,
                        )
                    });
                let audio_verification =
                    worker_audio_verification(&result, &verify_settings.cancellation, || {
                        worker_analysis.verify_delivery_audio(
                            &worker_output,
                            verify_settings.loudness_normalization,
                        )
                    });
                let _ = result_tx.send(ExportOutcome {
                    path: worker_output,
                    result,
                    verification,
                    audio_verification,
                    transparent: None,
                });
            });
        let worker = match spawn {
            Ok(worker) => crate::joined_thread::JoinedThread::new(worker),
            Err(error) => {
                self.note_export_refusal(format!("Could not start export: {error}"));
                return;
            }
        };
        self.status = format!("Exporting {}…", output.display());
        self.export_dialog
            .begin_review(self.focused().id, self.focused().revision.0);
        self.export_job = Some(ExportJob {
            destination: output,
            project: self.focused().id,
            worker,
            cancellation,
            progress_rx,
            result_rx,
            progress: ExportProgress {
                completed_frames: 0,
                total_frames: 0,
            },
            transparent: false,
        });
    }

    fn save_caption_sidecar(&mut self, format: CaptionFormat, cues: &[CaptionCue]) {
        let extension = format.extension();
        let default_name = self.caption_default_file_name(extension);
        let Some(mut path) = rfd::FileDialog::new()
            .add_filter(format.filter_name(), &[extension])
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(extension);
        }
        let contents = match format {
            CaptionFormat::Srt => srt(cues, self.focused().document.fps),
            CaptionFormat::Vtt => vtt(cues, self.focused().document.fps),
        };
        match std::fs::write(&path, contents) {
            Ok(()) => self.status = format!("Saved captions to {}", path.display()),
            // Appendix B row 60: a `std::fs::write` of a caption sidecar, not
            // an export job.
            Err(error) => self.note_label(
                LabelIncident::Captions,
                IncidentSubject::Project,
                format!("Could not save {}: {error}", path.display()),
            ),
        }
    }

    fn caption_default_file_name(&self, extension: &str) -> String {
        let output = PathBuf::from(self.export_dialog.output.trim());
        let stem = output
            .file_stem()
            .filter(|stem| !stem.is_empty())
            .map(|stem| stem.to_string_lossy().into_owned())
            .or_else(|| {
                self.focused().document.media_pool.first().map(|asset| {
                    std::path::Path::new(&asset.name)
                        .file_stem()
                        .unwrap_or(asset.name.as_ref())
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .unwrap_or_else(|| "captions".to_owned());
        format!("{stem}.{extension}")
    }

    pub(crate) fn poll_export(&mut self, ctx: &egui::Context) {
        let mut completed = None;
        if let Some(job) = &mut self.export_job {
            while let Ok(progress) = job.progress_rx.try_recv() {
                job.progress = progress;
            }
            match job.result_rx.try_recv() {
                Ok(result) => completed = Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    completed = Some(ExportOutcome {
                        path: job.destination.clone(),
                        result: Err(MediaError::Backend("export worker stopped".to_owned())),
                        verification: None,
                        audio_verification: None,
                        transparent: None,
                    });
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            }
        }
        // One with transparency ends in a window of its own, and one of a closed
        // project has nobody left to tell.
        if let Some(job) = &self.export_job
            && (job.transparent || self.projects.iter().all(|open| open.id != job.project))
            && let Some(outcome) = completed.take()
        {
            let (project, transparent) = (job.project, job.transparent);
            if let Some(job) = self.export_job.take() {
                self.retirement.export(job);
            }
            if transparent {
                self.finish_transparent_export(project, outcome);
            }
        }
        if let Some(ExportOutcome {
            path,
            result,
            verification,
            audio_verification,
            ..
        }) = completed
        {
            if let Some(job) = self.export_job.take() {
                self.retirement.export(job);
            }
            match result {
                Ok(report) => {
                    self.export_dialog.audio_verification = audio_verification;
                    // Sites 8–9 (`IN2B` §7 rule 3): the job landed once,
                    // so a stored `Unavailable` notes once — `Measured`
                    // notes never, `Cancelled` notes nothing (rule 7).
                    let revision = self.focused().revision;
                    if let Some(ExportVerification::Unavailable(error)) = verification.as_ref()
                        && let Some(observation) = export_panel_observation(
                            error,
                            ExportVerificationKind::Verification,
                            revision,
                        )
                    {
                        self.note_observation(observation);
                    }
                    if let Some(ExportAudioVerification::Unavailable(error)) =
                        self.export_dialog.audio_verification.as_ref()
                        && let Some(observation) = export_panel_observation(
                            error,
                            ExportVerificationKind::AudioVerification,
                            revision,
                        )
                    {
                        self.note_observation(observation);
                    }
                    self.export_dialog.audio_report = report.audio;
                    self.status = format!(
                        "Exported {} · {} · {}",
                        path.display(),
                        verification_status(verification.as_ref()).label,
                        audio_verification_status(self.export_dialog.audio_verification.as_ref())
                            .label
                    );
                    if let Some(review) = self.export_dialog.verification.as_mut() {
                        review.picture = verification;
                        review.light = report.programme_light;
                    }
                }
                Err(MediaError::Cancelled) => {
                    "Export cancelled".clone_into(&mut self.status);
                }
                // Appendix B row 61: the code comes from
                // `MediaError::recovery_code()` at run time (`IN1b` §3.2
                // rule 14), and the evidence follows it.
                Err(error) => {
                    let revision = self.focused().revision;
                    self.note_observation(IncidentObservation::from_media_error(
                        &error,
                        IncidentSubject::ExportJob,
                        revision,
                    ));
                }
            }
        }
    }

    // Export settings, validation, progress, and cancellation share one immediate-mode dialog.
    pub(crate) fn show_export_dialog(&mut self, ctx: &egui::Context) {
        if !self.export_dialog.open {
            return;
        }
        let mut open = self.export_dialog.open;
        let caption_cues = self.timeline_caption_cues();
        let project_color_pipeline = color_pipeline_summary(&self.focused().document.color_context);
        let color_pipeline_reset_needed =
            managed_sdr_reset_needed(&self.focused().document.color_context);
        let document = Arc::clone(&self.focused().document);
        self.export_dialog.follow(&document);
        self.export_dialog
            .follow_delivery(self.focused().id, &document);
        self.lock_frame_size_to_delivery_aspect();
        let conformance = self.cached_export_conformance();
        let conformance_ready = conformance
            .as_ref()
            .is_ok_and(ExportConformance::export_ready);
        let export_blocked =
            color_pipeline_reset_needed || !conformance_ready || self.export_edit_pending();
        let job = self.export_job.as_ref();
        let job_progress = job.filter(|job| !job.transparent).map(|job| &job.progress);
        let body = ExportDialogBodyContext {
            project_color_pipeline: &project_color_pipeline,
            color_pipeline_reset_needed,
            conformance: &conformance,
            export_blocked,
            caption_cues: &caption_cues,
            job_progress,
            other_export: job.is_some_and(|job| job.transparent),
            project: self.focused().id,
            revision: self.focused().revision.0,
        };
        let mut requests = Vec::new();
        egui::Window::new("Export")
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(EXPORT_DIALOG_MAX_BODY_HEIGHT)
                    .show(ui, |ui| {
                        requests = export_dialog_body(ui, &mut self.export_dialog, &body);
                    });
            });
        let mut browse = false;
        let mut start = false;
        let mut cancel = false;
        let mut reset_color_pipeline = false;
        let mut open_color_qc = false;
        let mut caption_format = None;
        for request in requests {
            match request {
                ExportDialogRequest::Browse => browse = true,
                ExportDialogRequest::Start => start = true,
                ExportDialogRequest::Cancel => cancel = true,
                ExportDialogRequest::ResetColorPipeline => reset_color_pipeline = true,
                ExportDialogRequest::OpenColorQc => open_color_qc = true,
                ExportDialogRequest::SaveCaptions(format) => caption_format = Some(format),
            }
        }
        self.export_dialog.open = open;
        if open_color_qc {
            self.color_qc.open = true;
        }
        if browse {
            self.choose_export_output();
        }
        if reset_color_pipeline {
            self.send_operation(Operation::SetColorContext {
                color_context: kinewright_core::ColorContext::sdr_rec709(),
            });
        }
        if start {
            self.start_export();
        }
        if let (Some(format), Ok(cues)) = (caption_format, caption_cues) {
            self.save_caption_sidecar(format, &cues);
        }
        if cancel && let Some(job) = self.export_job.as_ref().filter(|job| !job.transparent) {
            job.cancellation.cancel();
            "Cancelling export…".clone_into(&mut self.status);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use std::collections::BTreeMap;

    use kinewright_core::delivery_color_for_depth;
    use kinewright_core::{
        AssetId, Clip, ClipContent, ClipId, ColorContext, ColorDescription, ColorPrimaries,
        ColorProvenance, ColorTransfer, Effect, EffectId, ExportMediaPreflightIssue,
        LUT_ASSET_ID_PARAMETER, LutAssetId, MediaAsset, MediaAvailabilityKind,
        MediaAvailabilityStatus, MediaKind, ParamValue, Track, TrackId, TrackKind,
    };
    use kinewright_media::test_support::TempDirectory;

    use super::*;

    /// A LUT preflight with nothing to block on.
    fn ready_lut_preflight() -> ExportLutPreflightReport {
        ExportLutPreflightReport {
            checked_lut_assets: Vec::new(),
            issues: Vec::new(),
        }
    }

    fn ready_conformance() -> ExportConformance {
        ExportConformance::default()
    }

    /// One BT.2020/PQ source on the timeline. Its file exists so the only
    /// blocking finding is the source colour contract.
    fn document_with_hdr_source() -> Document {
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            name: "hdr-master.mov".to_owned(),
            duration: TimeCode(30),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: ColorDescription {
                primaries: ColorPrimaries::Bt2020,
                transfer: ColorTransfer::Smpte2084,
                matrix: kinewright_core::ColorMatrix::Bt2020Ncl,
                bit_depth: kinewright_core::ColorBitDepth::Ten,
                provenance: ColorProvenance::UserOverride,
                ..ColorContext::sdr_rec709().delivery
            },
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: asset.id,
                    source_range: TimeCode(0)..TimeCode(30),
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
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                }],
            }],
            media_pool: vec![asset],
            color_context: ColorContext::sdr_rec709(),
            duration: TimeCode(30),
            ..Document::default()
        }
    }

    #[test]
    fn unsupported_source_colour_refuses_the_export_with_its_code_and_field() {
        let mut document = document_with_hdr_source();
        let check = |document: &Document| {
            export_conformance(
                document,
                master_key(document, MovieDelivery::Sdr(DeliveryEncodeDepth::Eight)),
            )
            .expect("source colour findings are reported, not returned as an error")
        };

        assert!(check(&document).export_ready(), "valid PQ can feed SDR");
        document.media_pool[0].color_description.primaries = ColorPrimaries::DisplayP3;
        let conformance = check(&document);
        assert!(!conformance.export_ready());
        let issue = conformance
            .blocking
            .iter()
            .find(|issue| issue.code == "unsupported_source_color")
            .expect("Display P3/PQ source must block the export");
        assert_eq!(issue.asset, Some(AssetId(1)));
        assert!(issue.message.contains("hdr-master.mov"));
        assert!(issue.message.contains("code=unsupported_source_primaries"));
        assert!(issue.message.contains("field=primaries"));
        assert!(issue.message.contains("observed=DisplayP3"));
        assert!(issue.message.contains("allowed="));
        assert!(
            issue
                .message
                .contains("Apply an explicit supported source-colour override")
        );

        let summary = conformance.summary();
        assert!(summary.contains("unsupported_source_color"));
        assert!(summary.contains("field=primaries"));

        // The encoder is never reached for a refused document.
        let export_called = Cell::new(false);
        let result = run_export_after_preflight(
            &conformance,
            &ExportMediaPreflightReport {
                checked_assets: vec![AssetId(1)],
                issues: Vec::new(),
            },
            &ready_lut_preflight(),
            || {
                export_called.set(true);
                Ok(())
            },
        );
        assert!(!export_called.get());
        assert!(matches!(
            result,
            Err(MediaError::Backend(message)) if message.contains("unsupported_source_color")
        ));
    }

    #[test]
    fn a_conformant_managed_sdr_document_stays_exportable_and_keeps_advisories_visible() {
        let mut document = document_with_hdr_source();
        document.media_pool[0].color_description = ColorContext::sdr_rec709().delivery;
        document.tracks[0].clips[0]
            .effects
            .push(kinewright_core::Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(1),
                name: "brightness".to_owned(),
                parameters: std::collections::BTreeMap::new(),
                keyframes: std::collections::BTreeMap::new(),
            });

        let conformance = export_conformance(
            &document,
            master_key(&document, MovieDelivery::Sdr(DeliveryEncodeDepth::Eight)),
        )
        .expect("conformance must run");

        assert!(conformance.export_ready());
        assert!(
            conformance
                .advisory
                .iter()
                .any(|issue| issue.code == "legacy_colour_semantics"),
            "legacy colour semantics stay visible without blocking the export"
        );
    }

    #[test]
    fn every_dialog_aspect_maps_to_the_delivery_profile_the_agent_queue_gates_on() {
        assert_eq!(export_delivery_profile(None), DeliveryProfile::SourceMaster);
        for aspect in DeliveryAspect::ALL {
            let profile = export_delivery_profile(Some(aspect));
            assert_eq!(profile.aspect(), Some(aspect));
        }
    }

    /// The gate validates the delivery profile's raster while the encoder
    /// renders the dialog's frame size. Under a delivery aspect those must be
    /// the same number, so the frame size is locked to the profile.
    #[test]
    fn a_delivery_aspect_locks_the_frame_size_to_the_raster_the_gate_validates() {
        let source = (3_840, 2_160);
        for aspect in DeliveryAspect::ALL {
            let locked = export_frame_size(Some(aspect), 1_234, 5_678);
            assert_eq!(
                locked,
                aspect.resolution(),
                "an edited frame size cannot override a delivery aspect"
            );
            assert_eq!(
                locked,
                export_delivery_profile(Some(aspect)).resolution(source),
                "the locked raster is exactly the one delivery_conformance checks"
            );
        }

        // Master export has no profile raster to conflict with.
        assert_eq!(export_frame_size(None, 1_234, 5_678), (1_234, 5_678));
        assert_eq!(
            DeliveryProfile::SourceMaster.resolution(source),
            source,
            "a master export renders the project raster, whatever the dialog holds"
        );
    }

    /// `Info` findings are descriptive and emitted once per cut. Showing them
    /// beside real warnings in a fixed-size window buries what has to be read.
    #[test]
    fn informational_findings_are_dropped_and_warnings_are_kept() {
        let report = DeliveryConformanceReport {
            issues: vec![
                qa_issue(QaSeverity::Error, "unsupported_delivery_color"),
                qa_issue(QaSeverity::Warning, "legacy_colour_semantics"),
                qa_issue(QaSeverity::Info, "abrupt_cut"),
                qa_issue(QaSeverity::Info, "abrupt_cut"),
            ],
            ..conformance_report_shell()
        };

        let conformance = ExportConformance::from_report(&report);
        assert_eq!(conformance.blocking.len(), 1);
        assert_eq!(
            conformance.advisory.len(),
            1,
            "only actionable warnings reach the dialog: {:?}",
            conformance.advisory
        );
        assert_eq!(conformance.advisory[0].code, "legacy_colour_semantics");
        assert!(!conformance.export_ready());
    }

    /// The advisory list is capped, and the remainder is counted rather than
    /// silently dropped.
    #[test]
    fn the_advisory_list_is_capped_and_reports_the_remainder() {
        let report = DeliveryConformanceReport {
            issues: (0..MAX_ADVISORY_LINES + 3)
                .map(|_| qa_issue(QaSeverity::Warning, "retimed_audio_muted"))
                .collect(),
            ..conformance_report_shell()
        };

        let conformance = ExportConformance::from_report(&report);
        assert!(conformance.export_ready());
        assert_eq!(conformance.advisory.len(), MAX_ADVISORY_LINES + 3);
        assert_eq!(
            conformance
                .advisory
                .len()
                .checked_sub(MAX_ADVISORY_LINES)
                .unwrap(),
            3,
            "the dialog shows the cap and says how many it withheld"
        );
    }

    fn qa_issue(severity: QaSeverity, code: &str) -> QaIssue {
        QaIssue {
            severity,
            code: code.to_owned(),
            message: format!("{code} finding"),
            asset: None,
            track: None,
            clip: None,
            range: None,
        }
    }

    /// A conformance report carrying no issues, for tests that only care about
    /// how the dialog partitions them.
    fn conformance_report_shell() -> DeliveryConformanceReport {
        let mut document = document_with_hdr_source();
        document.media_pool[0].color_description = ColorContext::sdr_rec709().delivery;
        kinewright_core::delivery_conformance(
            &document,
            DeliveryProfile::SourceMaster,
            DeliveryEncodeDepth::Eight,
            50,
            50,
        )
        .expect("the fixture conforms")
    }

    #[test]
    fn worker_preflight_failure_reaches_the_result_and_skips_export() {
        let export_called = Cell::new(false);
        let blocked = ExportMediaPreflightReport {
            checked_assets: vec![AssetId(7)],
            issues: vec![ExportMediaPreflightIssue {
                asset: AssetId(7),
                asset_name: "changed-source".to_owned(),
                availability: MediaAvailabilityStatus {
                    kind: MediaAvailabilityKind::Changed,
                    observed_fingerprint: None,
                    reason: Some("source changed after the export was queued".to_owned()),
                },
            }],
        };

        let result = run_export_after_preflight(
            &ready_conformance(),
            &blocked,
            &ready_lut_preflight(),
            || {
                export_called.set(true);
                Ok(())
            },
        );

        assert!(!export_called.get());
        assert!(matches!(
            result,
            Err(MediaError::Backend(message))
                if message.contains("changed-source") && message.contains("Changed")
        ));
    }

    const SAMPLE_CUBE: &str = "TITLE \"Gate look\"\n\
         LUT_3D_SIZE 2\n\
         DOMAIN_MIN 0.000000 0.000000 0.000000\n\
         DOMAIN_MAX 1.000000 1.000000 1.000000\n\
         0.000000 0.000000 0.000000\n\
         0.500000 0.000000 0.000000\n\
         0.000000 0.500000 0.000000\n\
         0.500000 0.500000 0.000000\n\
         0.000000 0.000000 0.500000\n\
         0.500000 0.000000 0.500000\n\
         0.000000 0.500000 0.500000\n\
         1.000000 1.000000 1.000000\n";

    /// A one-clip document whose clip carries a `creative_look` bound to the
    /// supplied asset.
    fn look_gate_document(asset: kinewright_core::LutAsset) -> Document {
        let mut document = Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId(1),
                    timeline_start: TimeCode::ZERO,
                    source_range: TimeCode::ZERO..TimeCode(24),
                    content: ClipContent::Media,
                    effects: vec![Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(1),
                        name: "creative_look".to_owned(),
                        parameters: BTreeMap::from([(
                            LUT_ASSET_ID_PARAMETER.to_owned(),
                            ParamValue::Integer(1),
                        )]),
                        keyframes: BTreeMap::new(),
                    }],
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
                fps: Rational::new(24, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            fps: Rational::new(24, 1).expect("valid fps"),
            resolution: (1920, 1080),
            lut_assets: vec![asset],
            duration: TimeCode(24),
            ..Document::default()
        };
        document.color_context = ColorContext::default();
        document.validate().expect("the gate fixture is valid");
        document
    }

    #[test]
    fn the_export_gate_blocks_on_a_missing_store_file_and_names_the_recovery() {
        let temporary = TempDirectory::new("cc4-export-gate");
        let project = temporary.path("edit.kinewright");
        let store = LutStore::for_project(&project).expect("store root");
        let source = temporary.path("look.cube");
        std::fs::write(&source, SAMPLE_CUBE).expect("fixture .cube writes");
        let import = store.import_lut_asset(&source).expect("import");
        let sha256 = import.sha256.clone();
        let document = look_gate_document(import.into_lut_asset(LutAssetId(1)));

        // A present, correctly hashed store file passes the gate.
        let ready = export_lut_preflight(&document, Some(&store), None);
        assert!(ready.export_ready(), "{}", ready.summary());
        assert_eq!(ready.checked_lut_assets, vec![LutAssetId(1)]);

        std::fs::remove_file(store.luts_dir().join(format!("{sha256}.cube")))
            .expect("the store file is removable");
        let blocked = export_lut_preflight(&document, Some(&store), None);
        assert!(!blocked.export_ready());
        assert_eq!(blocked.issues.len(), 1);
        assert_eq!(blocked.issues[0].lut_asset, LutAssetId(1));
        assert_eq!(blocked.issues[0].sha256, sha256);
        assert_eq!(blocked.issues[0].kind, LutAvailabilityKind::Missing);
        assert_eq!(
            blocked.issues[0].path.as_deref(),
            Some(store.luts_dir().join(format!("{sha256}.cube")).as_path())
        );
        assert_eq!(
            blocked.issues[0].referenced_by,
            vec![(ClipId(1), EffectId(1))]
        );

        // And the worker gate refuses to reach the encoder.
        let export_called = Cell::new(false);
        let result = run_export_after_preflight(
            &ready_conformance(),
            &ExportMediaPreflightReport {
                checked_assets: Vec::new(),
                issues: Vec::new(),
            },
            &blocked,
            || {
                export_called.set(true);
                Ok(())
            },
        );
        assert!(!export_called.get());
        assert!(matches!(
            result,
            Err(MediaError::Backend(message))
                if message.contains("Export blocked") && message.contains("Gate look")
        ));
    }

    #[test]
    fn a_project_with_looks_and_no_store_reports_project_not_saved() {
        let temporary = TempDirectory::new("cc4-export-unsaved");
        let store = LutStore::for_project(&temporary.path("edit.kinewright")).expect("store root");
        let source = temporary.path("look.cube");
        std::fs::write(&source, SAMPLE_CUBE).expect("fixture .cube writes");
        let import = store.import_lut_asset(&source).expect("import");
        let document = look_gate_document(import.into_lut_asset(LutAssetId(1)));

        let report = export_lut_preflight(&document, None, None);

        assert!(!report.export_ready());
        assert_eq!(report.issues.len(), 1);
        assert!(
            report.issues[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("project_not_saved")),
            "{:?}",
            report.issues[0].reason
        );
    }

    /// CC4 §2.2: a *saved* project whose derived store root this process
    /// refuses to use is not `project_not_saved`. The export gate reports the
    /// typed `lut_store_root_invalid` refusal and the recovery that can
    /// actually clear it — telling the operator to save a project they already
    /// saved is a loop that cannot terminate.
    #[test]
    fn a_refused_store_root_blocks_the_export_gate_with_its_reason_not_the_save_recovery() {
        let temporary = TempDirectory::new("cc4-export-refused-root");
        let project = temporary.path("edit.kinewright");
        let store = LutStore::for_project(&temporary.path("staging.kinewright"))
            .expect("the staging root is usable");
        let source = temporary.path("look.cube");
        std::fs::write(&source, SAMPLE_CUBE).expect("fixture .cube writes");
        let import = store.import_lut_asset(&source).expect("import");
        let document = look_gate_document(import.into_lut_asset(LutAssetId(1)));

        std::fs::write(temporary.path("edit.kinewright-assets"), b"not a directory")
            .expect("the blocking file writes");
        let refusal = kinewright_project::derive_lut_store(Some(&project))
            .expect_err("a file is not a store root");
        assert!(refusal.contains("lut_store_root_invalid: "), "{refusal}");

        let report = export_lut_preflight(&document, None, Some(&refusal));

        assert!(!report.export_ready());
        assert_eq!(report.issues.len(), 1);
        let reason = report.issues[0]
            .reason
            .as_deref()
            .expect("a blocked asset explains itself");
        assert!(reason.contains("lut_store_root_invalid: "), "{reason}");
        assert!(reason.contains(EXPORT_LUT_STORE_ROOT_RECOVERY), "{reason}");
        assert!(
            !reason.contains("project_not_saved"),
            "a saved project must never be told to save itself: {reason}"
        );
        assert!(
            !report.summary().contains("project_not_saved"),
            "{}",
            report.summary()
        );
    }

    /// CC4 §2.3: a built-in never lives in a store, so whether the project has
    /// been saved cannot decide its availability. A recorded hash that matches
    /// no bake in this binary is `changed`, naming both hashes — reporting it
    /// as `missing` with `project_not_saved` would send the operator off to
    /// save a project that would still refuse to export.
    #[test]
    fn an_unsaved_projects_built_in_is_typed_by_its_bake_not_by_the_save_state() {
        let verified = BuiltinLook::Warm.to_lut_asset(LutAssetId(1));
        let status = storeless_availability(&verified, EXPORT_PROJECT_NOT_SAVED);
        assert_eq!(status.kind, LutAvailabilityKind::Verified);
        assert_eq!(
            status.observed_sha256.as_deref(),
            Some(BuiltinLook::Warm.sha256())
        );
        assert!(status.reason.is_none());

        let mut stale = verified.clone();
        stale.sha256 = "0".repeat(64);
        let status = storeless_availability(&stale, EXPORT_PROJECT_NOT_SAVED);
        assert_eq!(status.kind, LutAvailabilityKind::Changed);
        assert_eq!(
            status.observed_sha256.as_deref(),
            Some(BuiltinLook::Warm.sha256()),
            "the observation is this build's bake"
        );
        let reason = status.reason.expect("a changed built-in explains itself");
        assert!(reason.starts_with("changed_lut_asset: "), "{reason}");
        assert!(reason.contains(BuiltinLook::Warm.sha256()), "{reason}");
        assert!(reason.contains(&stale.sha256), "{reason}");
        assert!(
            !reason.contains("project_not_saved"),
            "a built-in never depends on the store: {reason}"
        );

        let mut unknown = verified;
        unknown.source = LutAssetSource::Builtin {
            name: "sepia".to_owned(),
        };
        let status = storeless_availability(&unknown, EXPORT_PROJECT_NOT_SAVED);
        assert_eq!(status.kind, LutAvailabilityKind::Missing);
        let reason = status.reason.expect("an unknown built-in explains itself");
        assert!(reason.starts_with("unknown_builtin_look: "), "{reason}");
        assert!(reason.contains("sepia"), "{reason}");

        let mut imported = BuiltinLook::Warm.to_lut_asset(LutAssetId(2));
        imported.source = LutAssetSource::Imported {
            source_path: "/looks/fixture.cube".to_owned(),
        };
        let status = storeless_availability(&imported, EXPORT_PROJECT_NOT_SAVED);
        assert_eq!(status.kind, LutAvailabilityKind::Missing);
        assert_eq!(status.reason.as_deref(), Some(EXPORT_PROJECT_NOT_SAVED));
    }

    #[test]
    fn a_bypassed_look_never_blocks_a_delivery() {
        let temporary = TempDirectory::new("cc4-export-bypassed");
        let project = temporary.path("edit.kinewright");
        let store = LutStore::for_project(&project).expect("store root");
        let source = temporary.path("look.cube");
        std::fs::write(&source, SAMPLE_CUBE).expect("fixture .cube writes");
        let import = store.import_lut_asset(&source).expect("import");
        let sha256 = import.sha256.clone();
        let mut document = look_gate_document(import.into_lut_asset(LutAssetId(1)));
        document.tracks[0].clips[0].effects[0]
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        std::fs::remove_file(store.luts_dir().join(format!("{sha256}.cube")))
            .expect("the store file is removable");

        let report = export_lut_preflight(&document, Some(&store), None);
        assert!(report.export_ready(), "{}", report.summary());
        assert!(report.checked_lut_assets.is_empty());
    }

    /// A plane with no excursion at all.
    fn clean_plane() -> kinewright_core::PlaneLegalExcursion {
        kinewright_core::PlaneLegalExcursion {
            below_count: 0,
            above_count: 0,
            below_basis_points: 0,
            above_basis_points: 0,
            minimum_code_hundredths: 1_600,
            maximum_code_hundredths: 23_500,
        }
    }

    fn difference(max: u32, p99: i64, mean: i64) -> kinewright_core::DeliveryChannelDifference {
        kinewright_core::DeliveryChannelDifference {
            maximum_code_diff: max,
            p99_code_diff_millionths: p99,
            mean_code_diff_millionths: mean,
        }
    }

    /// A managed 8-bit delivery description as the export settings materialise
    /// it, and the same description as an H.264 probe would report it back.
    fn probed_description() -> ColorDescription {
        ColorDescription {
            provenance: kinewright_core::ColorProvenance::StreamMetadata,
            white_point: kinewright_core::ColorWhitePoint::Unknown,
            ..ColorContext::sdr_rec709().delivery
        }
    }

    /// One verification, built with the requested outcome.
    fn verification(tags_conform: bool, within_budgets: bool) -> ExportVerification {
        let expected = ColorContext::sdr_rec709().delivery;
        let observed = if tags_conform {
            probed_description()
        } else {
            ColorDescription {
                primaries: ColorPrimaries::Bt2020,
                ..probed_description()
            }
        };
        let tags = kinewright_core::delivery_tag_check(
            &expected,
            &observed,
            kinewright_core::DeliveryTagSource::ProbedOutputFile,
        );
        assert_eq!(
            tags.conforming, tags_conform,
            "the fixture's tag check has the direction it claims"
        );
        let budgets = DeliveryBudgets::for_depth(DeliveryEncodeDepth::Eight);
        let luma = if within_budgets {
            difference(
                budgets.luma_max_code / 2,
                budgets.luma_p99_code_millionths / 2,
                budgets.luma_mean_code_millionths / 2,
            )
        } else {
            // Comfortably past every luma budget, in the same proportions.
            difference(
                budgets.luma_max_code.saturating_mul(8),
                budgets.luma_p99_code_millionths.saturating_mul(20),
                budgets.luma_mean_code_millionths.saturating_mul(30),
            )
        };
        let comparison = kinewright_core::DeliveryComparison {
            frames: vec![0, 14, 29, 44, 59],
            luma,
            red: difference(133, 2_000_000, 400_000),
            green: difference(120, 2_000_000, 380_000),
            blue: difference(134, 2_000_000, 420_000),
            combined: difference(134, 2_000_000, budgets.rgb_mean_code_millionths / 3),
            psnr_db_hundredths: Some(if within_budgets {
                budgets.psnr_floor_db_hundredths + 2_048
            } else {
                budgets.psnr_floor_db_hundredths - 1_900
            }),
            decoded_ycbcr: kinewright_core::YCbCrLegalReport {
                bit_depth: 8,
                luma: clean_plane(),
                cb: clean_plane(),
                cr: clean_plane(),
                source: kinewright_core::YCbCrLegalSource::DecodedNativePlanes,
            },
            rgb_extremes_note: kinewright_core::DELIVERY_RGB_EXTREMES_NOTE.to_owned(),
            budgets,
            within_budgets,
        };
        ExportVerification::Measured(Box::new(DeliveryVerification {
            output_path: PathBuf::from("/tmp/export.mp4"),
            delivery_bit_depth: DeliveryEncodeDepth::Eight,
            probed: observed,
            tags,
            decoded_pixel_format: "yuv420p".to_owned(),
            comparison,
            exceptions: Vec::new(),
            technical_pass: tags_conform && within_budgets,
        }))
    }

    /// Every gated line the passing fixture must print, formatted from the
    /// lane's own budgets.
    ///
    /// The fixture measures a fixed fraction of each budget, so the expected
    /// text is derived the same way rather than transcribed: a re-baselined
    /// constant then moves the measurement and its expectation together.
    fn within_budget_lines(budgets: DeliveryBudgets) -> [String; 5] {
        [
            format!(
                "luma max {} code · budget {} · within",
                budgets.luma_max_code / 2,
                budgets.luma_max_code
            ),
            format!(
                "luma P99 {} µcode · budget {} · within",
                budgets.luma_p99_code_millionths / 2,
                budgets.luma_p99_code_millionths
            ),
            format!(
                "luma mean {} µcode · budget {} · within",
                budgets.luma_mean_code_millionths / 2,
                budgets.luma_mean_code_millionths
            ),
            format!(
                "RGB mean {} µcode (8-bit equivalent) · budget {} · within",
                budgets.rgb_mean_code_millionths / 3,
                budgets.rgb_mean_code_millionths
            ),
            format!(
                "PSNR {} dB · floor {} dB · within",
                decibels(budgets.psnr_floor_db_hundredths + 2_048),
                decibels(budgets.psnr_floor_db_hundredths)
            ),
        ]
    }

    /// CC6 §8.4 and §11.2.21: the dialog reports what decoding the file back
    /// said, with one unambiguous verdict per outcome.
    #[test]
    fn cc6_export_dialog_reports_the_verification_result() {
        let passing = verification(true, true);
        let over_budget = verification(true, false);
        let tag_mismatch = verification(false, true);
        let unavailable = ExportVerification::Unavailable(WorkerError::Untyped(
            "no GPU adapter for the reference render".to_owned(),
        ));

        let statuses = [
            Some(&passing),
            Some(&over_budget),
            Some(&tag_mismatch),
            Some(&unavailable),
        ]
        .map(|verification| verification_status(verification).label);
        assert_eq!(
            statuses,
            ["VERIFIED", "OVER BUDGET", "TAG MISMATCH", "NOT VERIFIED"],
            "each outcome gets its own word"
        );
        let distinct: std::collections::HashSet<_> = statuses.iter().collect();
        assert_eq!(distinct.len(), 4, "four outcomes, four distinct statuses");
        assert_eq!(
            verification_status(None).label,
            "NOT VERIFIED",
            "no measurement is never a pass"
        );

        let lines = verification_lines(Some(&passing));
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lines.len() > MAX_ADVISORY_LINES,
            "the verification block is uncapped: {} lines",
            lines.len()
        );
        let budgets = DeliveryBudgets::for_depth(DeliveryEncodeDepth::Eight);
        for expected in within_budget_lines(budgets) {
            assert!(text.contains(&expected), "missing {expected:?} in:\n{text}");
        }
        assert!(
            text.contains("R max 133"),
            "the ungated RGB extremes are reported"
        );
        assert!(
            text.contains(kinewright_core::DELIVERY_RGB_EXTREMES_NOTE),
            "with the note that says why they are not a gate"
        );
        assert!(
            text.contains("Y′ below 0 px"),
            "the decoded native-plane excursions are shown"
        );
        // A field H.264 has no syntax for reads differently from a mismatch.
        let not_representable = lines
            .iter()
            .find(|line| line.text.starts_with("NOT REPRESENTABLE"))
            .expect("white_point is reported as not representable");
        assert_eq!(not_representable.color, color::TEXT_MUTED);
        assert!(
            !lines.iter().any(|line| line.text.starts_with("MISMATCH")),
            "and it is not counted as one"
        );

        let mismatch_lines = verification_lines(Some(&tag_mismatch));
        let mismatch = mismatch_lines
            .iter()
            .find(|line| line.text.starts_with("MISMATCH"))
            .expect("a mis-tagged file reports its field");
        assert_eq!(mismatch.color, color::STATUS_DANGER);
        assert_ne!(
            mismatch.color, not_representable.color,
            "a mismatch and a not-representable row are visually distinct"
        );

        let over_budget_lines = verification_lines(Some(&over_budget));
        let overrun = format!(
            "luma max {} code · budget {} · OVER",
            budgets.luma_max_code.saturating_mul(8),
            budgets.luma_max_code
        );
        assert!(
            over_budget_lines
                .iter()
                .any(|line| line.text.contains(&overrun) && line.color == color::STATUS_DANGER),
            "an overrun names the measurement, the budget, and the direction"
        );

        assert!(
            !statuses.contains(&audio_verification_status(None).label),
            "the audio verdict is its own word, never one of the picture's"
        );

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        for case in [
            Some(&passing),
            Some(&over_budget),
            Some(&tag_mismatch),
            Some(&unavailable),
            None,
        ] {
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                verification_block(ui, case, None, None, DeliveryProfile::SourceMaster);
            });
        }
    }

    /// CC6 §3.6/§8.4: the verification block reports the probed tags **per
    /// field**, not only as a verdict and a list of complaints.
    ///
    /// The rows come from the Colour QC window's own two functions, so one
    /// `DeliveryTagCheck` cannot be described differently by the two surfaces,
    /// and a field the container has no syntax for keeps its own muted tone.
    #[test]
    fn cc6_verification_block_reports_every_probed_tag_field() {
        let ExportVerification::Measured(measured) = verification(false, true) else {
            panic!("the fixture measures");
        };
        let lines = verification_lines(Some(&ExportVerification::Measured(measured.clone())));
        let text = |field: &str| {
            lines
                .iter()
                .find(|line| line.text.starts_with(&format!("{field} · ")))
                .unwrap_or_else(|| panic!("{field} has no row in the verification block"))
        };

        for (field, expected, probed) in crate::color_qc_ui::tag_field_rows(&measured.tags) {
            let line = text(field);
            assert_eq!(
                line.text,
                format!("{field} · expected {expected} · probed {probed}"),
                "the row names the field, what was asked for, and what the file carries"
            );
            assert_eq!(
                line.color,
                crate::color_qc_ui::tag_field_color(&measured.tags, field),
                "the two surfaces colour one tag check the same way"
            );
        }

        assert_eq!(text("primaries").color, color::STATUS_DANGER);
        assert_eq!(text("white_point").color, color::TEXT_MUTED);
        assert_eq!(text("transfer").color, color::TEXT_SECONDARY);
        assert_ne!(text("primaries").color, text("white_point").color);

        let conforming = verification(true, true);
        let rows = verification_lines(Some(&conforming));
        for field in [
            "primaries",
            "transfer",
            "matrix",
            "range",
            "white_point",
            "bit_depth",
            "provenance",
            "confidence_basis_points",
        ] {
            assert!(
                rows.iter()
                    .any(|line| line.text.starts_with(&format!("{field} · "))),
                "{field} is missing from a conforming file's block"
            );
            assert_ne!(
                rows.iter()
                    .find(|line| line.text.starts_with(&format!("{field} · ")))
                    .expect("the row exists")
                    .color,
                color::STATUS_DANGER,
                "{field} agrees and must not be drawn as a mismatch"
            );
        }
    }

    /// CC6 §6.5 and §8.4: Cancel is answerable during verification. The encode
    /// already succeeded, so cancelling skips the measurement and says so —
    /// never a pass, never a failure, and never a frozen progress bar.
    #[test]
    fn cc6_cancelling_before_verification_reports_not_verified_with_the_reason() {
        let cancellation = ExportCancellation::default();
        assert_eq!(
            cancelled_before_verification(&cancellation),
            None,
            "an uncancelled export verifies"
        );

        cancellation.cancel();
        let reason =
            cancelled_before_verification(&cancellation).expect("a cancelled export skips it");
        assert_eq!(reason, EXPORT_CANCELLED_BEFORE_VERIFICATION);
        let verification = ExportVerification::Unavailable(WorkerError::Untyped(reason.to_owned()));
        assert_eq!(
            verification_status(Some(&verification)).label,
            "NOT VERIFIED",
            "nobody measured, which is never the same as failing"
        );
        assert_eq!(
            verification_status(Some(&verification)).color,
            color::STATUS_WARNING
        );
        let text = verification_lines(Some(&verification))
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(EXPORT_CANCELLED_BEFORE_VERIFICATION),
            "the reason is stated: {text}"
        );
        assert!(
            text.contains("the file is untouched"),
            "and so is the fact that the encode succeeded: {text}"
        );
    }

    /// CC6 §6.5: the app's twin of the queue's
    /// `cc6_a_panicking_verification_is_contained_and_leaves_the_output_alone`.
    ///
    /// A verification decodes a finished file with a third-party backend. When
    /// that backend unwinds, the panic must not cross the export worker and
    /// take the finished encode with it: the file is written, the encode is
    /// still reported as a success, and the dialog says `NOT VERIFIED` with
    /// the reason instead of inventing a pass or losing the export.
    #[test]
    fn cc6_a_panicking_verification_is_contained_and_the_encode_is_still_reported() {
        let cancellation = ExportCancellation::default();
        let encode: Result<(), MediaError> = Ok(());
        let contained = worker_verification(&encode, &cancellation, || {
            panic!("the delivery verifier fell over")
        })
        .expect("a finished encode reports something about itself");
        let ExportVerification::Unavailable(reason) = &contained else {
            panic!("a panic invents no measurement: {contained:?}");
        };
        assert!(
            matches!(reason, WorkerError::Untyped(message)
                if message.contains("delivery verification panicked")
                    && message.contains("the delivery verifier fell over")),
            "the reason names what happened, with the backend's own words: {reason}"
        );
        assert_eq!(
            verification_status(Some(&contained)).label,
            "NOT VERIFIED",
            "nobody measured, which is never a pass and never a failure"
        );
        assert_eq!(
            verification_status(Some(&contained)).color,
            color::STATUS_WARNING
        );
        assert!(
            encode.is_ok(),
            "a panicking measurement must not fail a finished encode"
        );

        // The other three outcomes go through the same seam unchanged.
        let ExportVerification::Measured(measured) = verification(true, true) else {
            panic!("the fixture measures");
        };
        let expected = (*measured).clone();
        assert_eq!(
            worker_verification(&Ok(()), &cancellation, || Ok(expected.clone())),
            Some(ExportVerification::Measured(measured)),
            "a measurement that returns is published as it stands"
        );
        assert_eq!(
            worker_verification(&Ok(()), &cancellation, || Err(MediaError::NotImplemented)),
            Some(ExportVerification::Unavailable(WorkerError::Media(
                MediaError::NotImplemented
            ))),
            "and a refusal is reported as its own typed reason"
        );
        assert_eq!(
            worker_verification(
                &Err::<ExportReport, _>(MediaError::Cancelled),
                &cancellation,
                || panic!("no file exists, so nothing may be measured")
            ),
            None,
            "an encode that did not finish wrote no file to verify"
        );

        let cancelled = ExportCancellation::default();
        cancelled.cancel();
        assert_eq!(
            worker_verification(&Ok(()), &cancelled, || panic!(
                "a cancelled export starts no verification"
            )),
            Some(ExportVerification::Unavailable(WorkerError::Media(
                MediaError::Cancelled
            ))),
            "a cancellation travels typed, so §7 rule 7 can silence it"
        );
    }

    /// CC6 §8.4: a verification sends no progress at all, so the bar is
    /// replaced by a line once the encode has finished.
    #[test]
    fn cc6_the_dialog_names_the_verifying_stage_instead_of_freezing_the_bar() {
        let stage = |completed, total| {
            export_stage(&ExportProgress {
                completed_frames: completed,
                total_frames: total,
            })
        };
        assert_eq!(
            stage(0, 0),
            ExportStage::Encoding,
            "no total yet is the pre-roll, not a finished encode"
        );
        assert_eq!(stage(0, 60), ExportStage::Encoding);
        assert_eq!(stage(59, 60), ExportStage::Encoding);
        assert_eq!(
            stage(60, 60),
            ExportStage::Verifying,
            "the last frame is encoded: whatever comes next is the verification"
        );
        assert_eq!(
            stage(61, 60),
            ExportStage::Verifying,
            "and an over-count is not a way back to a progress bar"
        );

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut painted = Vec::new();
        for progress in [
            ExportProgress {
                completed_frames: 30,
                total_frames: 60,
            },
            ExportProgress {
                completed_frames: 60,
                total_frames: 60,
            },
        ] {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(
                    !export_job_body(ui, &progress),
                    "nothing pressed Cancel in a headless frame"
                );
            });
            painted.extend(crate::theme::painted_text(&output));
        }
        for line in &painted {
            assert!(
                !line.contains("  "),
                "a painted line carries a run of spaces from the source: {line:?}"
            );
        }
        let body = painted.join("\n");
        assert!(
            body.contains(VERIFYING_STAGE_NOTE),
            "the verifying stage names itself: {body}"
        );
        assert!(
            body.contains("30 / 60 frames"),
            "and the encoding stage still counts frames: {body}"
        );
        assert!(
            !CANCEL_DURING_VERIFICATION_HINT.contains("  "),
            "{CANCEL_DURING_VERIFICATION_HINT:?}"
        );
    }

    /// CC6 §8.4: PSNR is hundredths of a dB, and a value in `(-1, 0)` has to
    /// keep its sign. `psnr / 100` is `0` there, so composing the string from
    /// the quotient dropped the minus on exactly the readings that matter.
    #[test]
    fn a_sub_decibel_psnr_keeps_its_sign() {
        assert_eq!(decibels(-50), "-0.50");
        assert_eq!(decibels(-1), "-0.01");
        assert_eq!(decibels(-3_300), "-33.00");
        assert_eq!(decibels(0), "0.00");
        assert_eq!(decibels(5_348), "53.48");
        assert_eq!(decibels(i32::MIN), "-21474836.48", "and it never overflows");

        // And it reaches the rendered line.
        let ExportVerification::Measured(mut measured) = verification(true, true) else {
            panic!("the fixture measures");
        };
        measured.comparison.psnr_db_hundredths = Some(-50);
        let text = verification_lines(Some(&ExportVerification::Measured(measured)))
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("PSNR -0.50 dB"),
            "the sign survives into the block: {text}"
        );
    }

    /// CC6 §8.4: the way to the Colour QC window is a control, not a sentence
    /// describing where to click.
    ///
    /// Driven by a real pointer press and release rather than by inspecting
    /// the widget: what the operator needs is that clicking the line *does*
    /// something, and a discarded response is exactly what the sentence used
    /// to be.
    #[test]
    fn the_colour_qc_line_is_a_button_a_click_can_reach() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rect = egui::Rect::NOTHING;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            rect = color_qc_link(ui).rect;
        });
        assert!(
            rect.is_positive(),
            "the link occupies a rectangle a pointer can land on"
        );

        let centre = rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos: centre,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(centre),
                button(true),
                button(false),
            ],
            ..egui::RawInput::default()
        };
        let mut clicked = false;
        let _ = ctx.run_ui(input, |ui| {
            clicked = color_qc_link(ui).clicked();
        });
        assert!(
            clicked,
            "clicking the line is what opens the Colour QC window"
        );
    }

    /// CC6 §11.2.20: the conformance cache is keyed by the delivery lane, so
    /// an 8-bit report can never be served for a 10-bit export.
    #[test]
    fn cc6_conformance_cache_does_not_cross_delivery_lanes() {
        let eight = ConformanceKey {
            project: 1,
            revision: 3,
            aspect: None,
            focus_x_percent: 50,
            focus_y_percent: 50,
            width: 1920,
            height: 1080,
            fps: (30, 1),
            normalize: false,
            delivery: MovieDelivery::Sdr(DeliveryEncodeDepth::Eight),
        };
        let ten = ConformanceKey {
            delivery: MovieDelivery::Sdr(DeliveryEncodeDepth::Ten),
            ..eight
        };
        assert_ne!(eight, ten, "the lane is part of the cache identity");

        let computed = Cell::new(0_usize);
        let compute = |key: ConformanceKey| {
            computed.set(computed.get() + 1);
            Ok(ExportConformance {
                blocking: Vec::new(),
                advisory: vec![QaIssue {
                    severity: QaSeverity::Warning,
                    code: "lane".to_owned(),
                    message: key.delivery.depth().as_str().to_owned(),
                    asset: None,
                    track: None,
                    clip: None,
                    range: None,
                }],
            })
        };

        let mut cache = None;
        let first = cached_conformance(&mut cache, eight, compute).expect("computed");
        assert_eq!(computed.get(), 1);
        assert_eq!(first.advisory[0].message, "eight");

        let cached = cached_conformance(&mut cache, eight, compute).expect("served from cache");
        assert_eq!(computed.get(), 1, "an identical key is served from cache");
        assert_eq!(cached.advisory[0].message, "eight");

        let crossed = cached_conformance(&mut cache, ten, compute).expect("recomputed");
        assert_eq!(computed.get(), 2, "a different lane recomputes");
        assert_eq!(
            crossed.advisory[0].message, "ten",
            "the 8-bit report was not served for the 10-bit key"
        );

        let hlg = ConformanceKey {
            delivery: MovieDelivery::YoutubeHlg,
            ..ten
        };
        cached_conformance(&mut cache, hlg, compute).unwrap();
        assert_eq!(
            computed.get(),
            3,
            "HLG and SDR 10-bit have different checks"
        );

        // And going back is a recompute too: the cache holds one entry.
        let back = cached_conformance(&mut cache, eight, compute).expect("recomputed");
        assert_eq!(computed.get(), 4);
        assert_eq!(back.advisory[0].message, "eight");
    }

    /// Seam 8 keeps the refusal typed: a `DeliveryVariantError` caches and
    /// re-serves like a report (the error is `Clone`), and the render
    /// interpolates the same text the label shows today.
    #[test]
    fn the_conformance_cache_serves_a_typed_refusal() {
        let key = ConformanceKey {
            project: 1,
            revision: 3,
            aspect: None,
            focus_x_percent: 50,
            focus_y_percent: 50,
            width: 1920,
            height: 1080,
            fps: (30, 1),
            normalize: false,
            delivery: MovieDelivery::Sdr(DeliveryEncodeDepth::Eight),
        };
        let computed = Cell::new(0_usize);
        let compute = |_: ConformanceKey| {
            computed.set(computed.get() + 1);
            Err::<ExportConformance, _>(DeliveryVariantError::InvalidFocus { x: 101, y: 50 })
        };
        let mut cache = None;
        let first = cached_conformance(&mut cache, key, compute).expect_err("refused");
        assert_eq!(computed.get(), 1);
        assert_eq!(
            first.to_string(),
            "delivery focal point (101, 50) must stay inside 0..=100 percent"
        );
        let cached = cached_conformance(&mut cache, key, compute).expect_err("still refused");
        assert_eq!(computed.get(), 1, "a refusal caches like a report");
        assert_eq!(cached, first);
    }

    /// CC6 §11.2.19 (R11): the SDR dialog and queue use the same depth contract.
    #[test]
    fn cc6_export_dialog_and_queue_agree_on_delivery_color() {
        let document = Document {
            color_context: ColorContext::sdr_rec709(),
            ..Document::default()
        };
        let dialog_delivery_color = |document: &Document, depth| {
            let dialog = ExportDialog {
                delivery_bit_depth: depth,
                ..fresh_export_dialog()
            };
            dialog_export_settings(
                document,
                &dialog,
                document.fps,
                ExportCancellation::default(),
            )
            .delivery_color
        };
        for depth in DeliveryEncodeDepth::ALL {
            assert_eq!(
                dialog_delivery_color(&document, depth),
                delivery_color_for_depth(&document, depth),
                "the dialog and delivery_color_for_depth disagree at {depth:?}"
            );
            assert_eq!(
                dialog_delivery_color(&document, depth).bit_depth,
                depth.color_bit_depth(),
                "only bit_depth moves"
            );
        }
        assert_ne!(
            dialog_delivery_color(&document, DeliveryEncodeDepth::Eight),
            dialog_delivery_color(&document, DeliveryEncodeDepth::Ten),
            "the two lanes are genuinely different descriptions"
        );
        // Every other field is the document's own delivery contract, untouched.
        assert_eq!(
            document.color_context.delivery.bit_depth,
            kinewright_core::ColorBitDepth::Eight,
            "and the document keeps declaring its own 8-bit delivery"
        );
    }

    /// The dialog follows the profile's `export_settings` for bitrates and
    /// (under a delivery aspect) raster, while Frame size, FPS, and the
    /// loudness checkbox stay overlays the operator can still write.
    #[test]
    fn the_export_dialog_takes_bitrates_and_raster_from_the_profile() {
        let document = Document {
            color_context: ColorContext::sdr_rec709(),
            ..Document::default()
        };
        for aspect in std::iter::once(None).chain(DeliveryAspect::ALL.map(Some)) {
            let profile = export_delivery_profile(aspect);
            let mut dialog = fresh_export_dialog();
            dialog.delivery_aspect = aspect;
            dialog.width = 1_234;
            dialog.height = 5_678;
            dialog.normalize_loudness = true;
            let fps = Rational::new(dialog.fps_numerator, dialog.fps_denominator).unwrap();
            let settings =
                dialog_export_settings(&document, &dialog, fps, ExportCancellation::default());
            let profile_settings = profile.export_settings(
                &document,
                dialog.delivery_bit_depth,
                ExportCancellation::default(),
            );
            assert_eq!(
                settings.video_bitrate, profile_settings.video_bitrate,
                "{aspect:?}: video bitrate follows the profile"
            );
            assert_eq!(
                settings.audio_bitrate, profile_settings.audio_bitrate,
                "{aspect:?}: audio bitrate follows the profile"
            );
            assert_eq!(
                settings.delivery_color, profile_settings.delivery_color,
                "{aspect:?}: delivery colour is the profile's"
            );
            assert_eq!(
                settings.resolution,
                export_frame_size(aspect, dialog.width, dialog.height),
                "{aspect:?}: the dialog's frame size still reaches the job"
            );
            assert_eq!(
                settings.loudness_normalization,
                Some(profile.loudness_target()),
                "{aspect:?}: the checkbox still writes the profile target"
            );
        }

        let widescreen = dialog_export_settings(
            &document,
            &ExportDialog {
                delivery_aspect: Some(DeliveryAspect::Widescreen),
                ..fresh_export_dialog()
            },
            document.fps,
            ExportCancellation::default(),
        );
        assert_eq!(widescreen.resolution, (1_920, 1_080));
        assert_eq!(widescreen.video_bitrate, 8_000_000);
        assert_eq!(
            widescreen.audio_bitrate, 384_000,
            "youtube_1080p is 384 kb/s, not the dialog's old 192 kb/s hard-code"
        );

        let mut high_rate = document.clone();
        high_rate.fps = Rational::new(60, 1).unwrap();
        let high = dialog_export_settings(
            &high_rate,
            &ExportDialog {
                delivery_aspect: Some(DeliveryAspect::Widescreen),
                fps_numerator: 60,
                fps_denominator: 1,
                ..fresh_export_dialog()
            },
            high_rate.fps,
            ExportCancellation::default(),
        );
        assert_eq!(high.video_bitrate, 12_000_000);

        let master = dialog_export_settings(
            &document,
            &ExportDialog {
                width: 640,
                height: 360,
                ..fresh_export_dialog()
            },
            document.fps,
            ExportCancellation::default(),
        );
        assert_eq!(
            master.resolution,
            (640, 360),
            "a master export keeps the dialog's own frame size"
        );
        assert_eq!(master.video_bitrate, 20_000_000);
    }

    /// One decoded audio verification of a written file.
    ///
    /// The exceptions are **derived by core**, never transcribed: the dialog's
    /// verdict has to follow the same rule `verify_delivery_audio` publishes,
    /// so a re-baselined exception moves the fixture and its expectation
    /// together.
    fn audio_verification(
        target: Option<LoudnessTarget>,
        integrated: Option<i32>,
        true_peak: Option<i32>,
    ) -> ExportAudioVerification {
        let measured = kinewright_core::AudioLoudness {
            integrated_lufs_hundredths: integrated,
            sample_peak_dbfs_hundredths: true_peak.map(|peak| peak - 20),
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 576_000,
            momentary_max_lufs_hundredths: integrated.map(|value| value + 300),
            short_term_max_lufs_hundredths: integrated.map(|value| value + 150),
            loudness_range_lu_hundredths: Some(620),
            true_peak_dbtp_hundredths: true_peak,
        };
        let exceptions = kinewright_core::delivery_audio_exceptions(&measured, target);
        ExportAudioVerification::Measured(Box::new(kinewright_core::DeliveryAudioVerification {
            output_path: PathBuf::from("/tmp/export.mp4"),
            measured,
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 576_000,
            target,
            technical_pass: kinewright_core::audio_qc_technical_pass(&exceptions),
            exceptions,
        }))
    }

    /// One normalization report, as the export step's would arrive.
    fn audio_report(gain: i32, passes: u8, reduction: i32, on_target: bool) -> ExportAudioReport {
        let target = DeliveryProfile::Youtube1080p.loudness_target();
        let before = kinewright_core::AudioLoudness {
            integrated_lufs_hundredths: Some(target.integrated_lufs_hundredths - gain),
            sample_peak_dbfs_hundredths: Some(-1_000),
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 576_000,
            momentary_max_lufs_hundredths: None,
            short_term_max_lufs_hundredths: None,
            loudness_range_lu_hundredths: Some(620),
            true_peak_dbtp_hundredths: Some(-900),
        };
        ExportAudioReport {
            target,
            before,
            after: kinewright_core::AudioLoudness {
                integrated_lufs_hundredths: Some(target.integrated_lufs_hundredths),
                true_peak_dbtp_hundredths: Some(-300),
                ..before
            },
            applied_gain_hundredths: gain,
            limiter_passes: passes,
            peak_reduction_hundredths: reduction,
            on_target,
            skipped_reason: None,
        }
    }

    /// Every line one audio block renders, as one string.
    fn audio_text(
        verification: Option<&ExportAudioVerification>,
        report: Option<&ExportAudioReport>,
        profile: DeliveryProfile,
    ) -> String {
        audio_verification_lines(verification, report, profile)
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// AU3 §6.5 and §7 B14: the checkbox is a job parameter that writes the
    /// **profile's own** target into the export settings, and its label names
    /// the figure the operator is agreeing to.
    ///
    /// The mapping is pinned rather than the built `ExportSettings`, because
    /// `start_export` needs a `KinewrightApp`; the field itself is one
    /// expression and the compiler ties it to this function.
    #[test]
    fn au3_the_loudness_checkbox_carries_the_profile_target_into_the_job() {
        for aspect in std::iter::once(None).chain(DeliveryAspect::ALL.map(Some)) {
            assert_eq!(
                export_loudness_target(false, aspect),
                None,
                "{aspect:?}: off is off, and an unasked-for normalization is a changed deliverable"
            );
            assert_eq!(
                export_loudness_target(true, aspect),
                Some(export_delivery_profile(aspect).loudness_target()),
                "{aspect:?}: the target is the profile's published one"
            );
        }
        assert_eq!(
            export_loudness_target(true, None),
            Some(kinewright_core::EBU_R128_PROGRAMME_TARGET),
            "a master export normalizes to the programme target"
        );
        assert_eq!(
            export_loudness_target(true, Some(DeliveryAspect::Widescreen)),
            Some(kinewright_core::STREAMING_PLATFORM_TARGET),
            "a platform aspect normalizes to the platform target"
        );

        // The label follows the aspect, and names both numbers.
        for aspect in std::iter::once(None).chain(DeliveryAspect::ALL.map(Some)) {
            let profile = export_delivery_profile(aspect);
            let target = profile.loudness_target();
            let label = export_loudness_label(profile);
            for expected in [
                profile.as_str().to_owned(),
                format!("{} LUFS", decibels(target.integrated_lufs_hundredths)),
                format!(
                    "{} dBTP",
                    decibels(target.true_peak_ceiling_dbtp_hundredths)
                ),
            ] {
                assert!(
                    label.contains(&expected),
                    "{label:?} must name {expected:?}"
                );
            }
        }
        assert_ne!(
            export_loudness_label(DeliveryProfile::SourceMaster),
            export_loudness_label(DeliveryProfile::Youtube1080p),
            "two profiles with two targets never read the same"
        );
        assert!(
            EXPORT_LOUDNESS_NOTE.contains("monitoring is not delivery"),
            "the muted line says what the checkbox does not change: \
             {EXPORT_LOUDNESS_NOTE}"
        );
        assert!(
            EXPORT_LOUDNESS_NOTE.contains("a job parameter, not a document edit"),
            "and that it is a job parameter: {EXPORT_LOUDNESS_NOTE}"
        );
        assert!(
            !EXPORT_LOUDNESS_NOTE.contains("  "),
            "{EXPORT_LOUDNESS_NOTE:?}"
        );
    }

    /// AU3 §6.5 and §7 B14: the row paints what it claims and a real click
    /// flips the flag `start_export` reads.
    #[test]
    fn au3_the_loudness_row_is_a_checkbox_a_click_can_reach() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut normalize = false;
        let mut rect = egui::Rect::NOTHING;
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_max_width(EXPORT_DIALOG_MEASURED_WIDTH);
            rect = loudness_row(ui, &mut normalize, DeliveryProfile::Youtube1080p).rect;
        });
        let painted = crate::theme::painted_text(&output);
        for expected in [
            "Loudness".to_owned(),
            export_loudness_label(DeliveryProfile::Youtube1080p),
            EXPORT_LOUDNESS_NOTE.to_owned(),
        ] {
            assert!(
                painted.contains(&expected),
                "the row paints {expected:?}; it painted {painted:?}"
            );
        }
        assert!(!normalize, "the box starts clear: off by default");

        let centre = rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos: centre,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(centre),
                button(true),
                button(false),
            ],
            ..egui::RawInput::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            ui.set_max_width(EXPORT_DIALOG_MEASURED_WIDTH);
            let _ = loudness_row(ui, &mut normalize, DeliveryProfile::Youtube1080p);
        });
        assert!(
            normalize,
            "clicking the row is what asks the next export to normalize"
        );
    }

    /// The width the dialog's rows are measured at: a conservatively narrow
    /// width; the real dialog auto-sizes wider (`egui::Window` sets no
    /// `default_width` and grows to its widest child, the `Output` field's
    /// `TextEdit` plus its `Browse…` button), so these heights are upper
    /// bounds.
    const EXPORT_DIALOG_MEASURED_WIDTH: f32 = 460.0;

    /// AU3 §6.7: what the Part B rows cost the dialog body.
    ///
    /// What the two AU3 additions cost on their own, at
    /// `EXPORT_DIALOG_MEASURED_WIDTH`, where both the checkbox label and the
    /// muted line wrap. Measured on this build: the `Loudness` row is 96 px
    /// and the widest `AUDIO` block — a status, three readings, the
    /// normalization line, and the two exceptions a delivery audio
    /// verification can raise (the range maximum is `None` on every profile,
    /// so there is no third) — is 196 px.
    /// `EXPORT_DIALOG_MAX_BODY_HEIGHT` is unchanged: the body scrolls, the
    /// verification block already scrolls with it, and the two additions
    /// together are inside the scroll viewport even fully wrapped. What the
    /// whole body measures against that viewport is
    /// `au3_the_export_dialog_body_measures_past_its_scroll_viewport`.
    #[test]
    fn au3_the_loudness_row_and_audio_block_fit_the_dialog_body() {
        const ROW: f32 = 96.0;
        const BLOCK: f32 = 196.0;

        let measure = |add: &mut dyn FnMut(&mut egui::Ui)| {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut measured = egui::Vec2::ZERO;
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(EXPORT_DIALOG_MEASURED_WIDTH);
                    add(ui);
                    measured = ui.min_rect().size();
                });
            });
            measured.y
        };

        let mut normalize = false;
        let row = measure(&mut |ui| {
            let _ = loudness_row(ui, &mut normalize, DeliveryProfile::Youtube1080p);
        });
        let worst = audio_verification(
            Some(DeliveryProfile::Youtube1080p.loudness_target()),
            None,
            Some(400),
        );
        let report = audio_report(1_600, 2, 250, false);
        let block = measure(&mut |ui| {
            for line in
                audio_verification_lines(Some(&worst), Some(&report), DeliveryProfile::Youtube1080p)
            {
                ui.add(egui::Label::new(egui::RichText::new(line.text).color(line.color)).wrap());
            }
        });
        for (label, measured, recorded) in
            [("Loudness row", row, ROW), ("AUDIO block", block, BLOCK)]
        {
            assert!(
                (measured - recorded).abs() <= 1.0,
                "the doc comment says the {label} measures {recorded} px; it measured {measured}"
            );
        }
        assert!(
            row + block <= EXPORT_DIALOG_MAX_BODY_HEIGHT,
            "AU3 adds {} px to a body budgeted at {EXPORT_DIALOG_MAX_BODY_HEIGHT} px",
            row + block
        );
    }

    /// The export dialog exactly as `KinewrightApp::new` opens it on a fresh
    /// project: the document's own raster and rate, nothing exported yet.
    ///
    /// The raster and the rate are read from `Document` rather than
    /// transcribed, so a re-defaulted project moves the fixture with it.
    pub(super) fn master_key(document: &Document, delivery: MovieDelivery) -> ConformanceKey {
        ConformanceKey {
            project: 1,
            revision: 0,
            aspect: None,
            focus_x_percent: 50,
            focus_y_percent: 50,
            width: document.resolution.0,
            height: document.resolution.1,
            fps: (document.fps.numerator(), document.fps.denominator()),
            normalize: false,
            delivery,
        }
    }

    pub(super) fn fresh_export_dialog() -> ExportDialog {
        let document = Document::default();
        ExportDialog {
            open: true,
            output: "export.mp4".to_owned(),
            width: document.resolution.0,
            height: document.resolution.1,
            fps_numerator: document.fps.numerator(),
            fps_denominator: document.fps.denominator(),
            project_format: (document.resolution, document.fps),
            delivery_aspect: None,
            focus_x_percent: 50,
            focus_y_percent: 50,
            conformance_cache: None,
            delivery_bit_depth: DeliveryEncodeDepth::default(),
            normalize_loudness: false,
            verification: None,
            audio_verification: None,
            audio_report: None,
        }
    }

    /// AU3 §6.7: the measured height of the **whole** dialog body, before any
    /// verification and at the worst case one can produce.
    ///
    /// Measured on this build at `EXPORT_DIALOG_MEASURED_WIDTH`, with a ready
    /// conformance and nothing blocking: the pre-verification body — every
    /// control down to `Export MP4`, with no verification block at all — is
    /// **572 px**, and the tallest a verification can then make it — a
    /// non-conforming, over-budget picture verification plus the widest
    /// `AUDIO` block and its normalization line — is **1480 px**.
    ///
    /// Both are past `EXPORT_DIALOG_MAX_BODY_HEIGHT`, and that is not a
    /// regression: 420 is the `ScrollArea`'s **viewport**, not a bound on the
    /// content, and CC6 chose the scroll deliberately so a data-dependent
    /// findings list could never push the `Export MP4` button off-screen. The
    /// figure is left unchanged; what it costs is that the operator scrolls to
    /// read a verification, exactly as they already did for CC6's.
    #[test]
    fn au3_the_export_dialog_body_measures_past_its_scroll_viewport() {
        const PRE_VERIFICATION: f32 = 572.0;
        const WORST_CASE: f32 = 1_480.0;

        let measure = |verification: Option<&ExportVerification>,
                       audio: Option<&ExportAudioVerification>,
                       report: Option<&ExportAudioReport>| {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let project_color_pipeline = color_pipeline_summary(&ColorContext::sdr_rec709());
            let conformance = Ok(ready_conformance());
            let caption_cues = Ok(Vec::new());
            let mut dialog = fresh_export_dialog();
            dialog.begin_review(1, 1);
            dialog.verification.as_mut().unwrap().picture = verification.cloned();
            dialog.audio_verification = audio.cloned();
            dialog.audio_report = report.cloned();
            let mut measured = 0.0;
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(EXPORT_DIALOG_MEASURED_WIDTH);
                    let scrolled = egui::ScrollArea::vertical()
                        .max_height(EXPORT_DIALOG_MAX_BODY_HEIGHT)
                        .show(ui, |ui| {
                            export_dialog_body(
                                ui,
                                &mut dialog,
                                &ExportDialogBodyContext {
                                    project_color_pipeline: &project_color_pipeline,
                                    color_pipeline_reset_needed: false,
                                    conformance: &conformance,
                                    export_blocked: false,
                                    caption_cues: &caption_cues,
                                    job_progress: None,
                                    other_export: false,
                                    project: 1,
                                    revision: 1,
                                },
                            )
                        });
                    assert!(
                        scrolled.inner.is_empty(),
                        "painting the body without input asks for nothing"
                    );
                    measured = scrolled.content_size.y;
                });
            });
            measured
        };

        let pre_verification = measure(None, None, None);
        let picture = verification(false, false);
        let worst_audio = audio_verification(
            Some(DeliveryProfile::Youtube1080p.loudness_target()),
            None,
            Some(400),
        );
        let report = audio_report(1_600, 2, 250, false);
        let worst_case = measure(Some(&picture), Some(&worst_audio), Some(&report));

        for (label, measured, recorded) in [
            ("pre-verification body", pre_verification, PRE_VERIFICATION),
            ("worst-case body", worst_case, WORST_CASE),
        ] {
            assert!(
                (measured - recorded).abs() <= 1.0,
                "the doc comment says the {label} measures {recorded} px; it measured {measured}"
            );
        }
        assert!(
            pre_verification > EXPORT_DIALOG_MAX_BODY_HEIGHT,
            "the body already scrolls before a verification arrives: \
             {pre_verification} px against a {EXPORT_DIALOG_MAX_BODY_HEIGHT} px viewport"
        );
        assert!(
            worst_case > pre_verification,
            "a verification only ever adds to the body"
        );
    }

    /// AU3 §6.6 and §7 B15: the `AUDIO` block reports one unambiguous verdict
    /// per outcome, and says which figure produced it.
    #[test]
    fn au3_the_audio_block_reports_every_outcome() {
        let target = DeliveryProfile::Youtube1080p.loudness_target();
        let on_target = audio_verification(Some(target), Some(-1_400), Some(-150));
        let off_target = audio_verification(Some(target), Some(-1_800), Some(-150));
        let over_ceiling = audio_verification(Some(target), Some(-1_400), Some(40));
        let measured_only = audio_verification(None, Some(-1_950), Some(-320));
        let unavailable = ExportAudioVerification::Unavailable(WorkerError::Untyped(
            "the file has no audio stream".to_owned(),
        ));

        let statuses = [
            Some(&on_target),
            Some(&off_target),
            Some(&over_ceiling),
            Some(&measured_only),
            Some(&unavailable),
            None,
        ]
        .map(audio_verification_status);
        assert_eq!(
            statuses.map(|status| status.label),
            [
                "AUDIO VERIFIED",
                "AUDIO OFF TARGET",
                "AUDIO OVER CEILING",
                "AUDIO MEASURED",
                "AUDIO NOT VERIFIED",
                "AUDIO NOT VERIFIED",
            ],
            "each outcome gets its own word, and nothing measured is never a pass"
        );
        let distinct: std::collections::HashSet<_> =
            statuses.iter().map(|status| status.label).collect();
        assert_eq!(distinct.len(), 5, "five outcomes, five distinct statuses");
        assert_eq!(
            statuses.map(|status| status.color),
            [
                color::STATUS_SUCCESS,
                color::STATUS_WARNING,
                color::STATUS_DANGER,
                color::TEXT_SECONDARY,
                color::STATUS_WARNING,
                color::STATUS_WARNING,
            ],
            "only the ceiling is danger, and a measurement claims nothing so it is not \
             coloured like a verdict"
        );

        let report = audio_report(640, 1, 0, true);
        let youtube =
            |verification, report| audio_text(verification, report, DeliveryProfile::Youtube1080p);
        let text = youtube(Some(&on_target), Some(&report));
        for expected in [
            "integrated -14.00 LUFS · target -14.00 ±1.00 · within",
            "true peak -1.50 dBTP · ceiling -1.00 · within",
            "loudness range 6.20 LU",
            "normalization gain +6.40 dB · limiter passes 1 · reduction 0.00 dB · on target",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }

        let missed = audio_report(640, 2, 180, false);
        let text = youtube(Some(&off_target), Some(&missed));
        for expected in [
            "integrated -18.00 LUFS · target -14.00 ±1.00 · OFF",
            "normalization gain +6.40 dB · limiter passes 2 · reduction 1.80 dB · off target",
            "delivery_loudness_out_of_tolerance",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        assert!(
            audio_verification_lines(
                Some(&off_target),
                Some(&missed),
                DeliveryProfile::Youtube1080p
            )
            .iter()
            .any(|line| line.text.contains("· OFF") && line.color == color::STATUS_WARNING),
            "a miss is a warning: the file exists and is delivered"
        );

        // Over the ceiling: the one Error a delivery audio verification has.
        let text = youtube(Some(&over_ceiling), Some(&report));
        assert!(
            text.contains("true peak 0.40 dBTP · ceiling -1.00 · OVER"),
            "the overrun names the reading, the ceiling, and the direction:\n{text}"
        );
        assert!(
            audio_verification_lines(
                Some(&over_ceiling),
                Some(&report),
                DeliveryProfile::Youtube1080p
            )
            .iter()
            .any(|line| line.text.contains("delivery_true_peak_over_ceiling")
                && line.color == color::STATUS_DANGER),
            "and the exception is drawn at its own severity"
        );
    }

    /// AU3 §6.6 and §7 B15: with no target the block is a **measurement** —
    /// the profile's figures appear as a reference and no line claims
    /// conformance — and the three states with nothing to read say which one
    /// they are.
    #[test]
    fn au3_the_audio_block_measures_when_no_target_was_asked_for() {
        let target = DeliveryProfile::Youtube1080p.loudness_target();
        let on_target = audio_verification(Some(target), Some(-1_400), Some(-150));
        let off_target = audio_verification(Some(target), Some(-1_800), Some(-150));
        let over_ceiling = audio_verification(Some(target), Some(-1_400), Some(40));
        let measured_only = audio_verification(None, Some(-1_950), Some(-320));
        let unavailable = ExportAudioVerification::Unavailable(WorkerError::Untyped(
            "the file has no audio stream".to_owned(),
        ));
        let report = audio_report(640, 1, 0, true);

        let text = audio_text(Some(&measured_only), None, DeliveryProfile::Youtube1080p);
        for expected in [
            "integrated -19.50 LUFS · reference -14.00 ±1.00 (youtube_1080p) · not normalized",
            "true peak -3.20 dBTP · reference -1.00",
            "normalization off",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        assert!(
            !text.contains("OFF") && !text.contains("OVER") && !text.contains("within"),
            "a reference is never a verdict:\n{text}"
        );
        assert!(
            audio_text(Some(&measured_only), None, DeliveryProfile::SourceMaster)
                .contains("reference -23.00 ±1.00 (source_master)"),
            "and the reference follows the dialog's profile"
        );

        // A skipped step names its reason rather than reporting a gain of 0.
        let skipped = ExportAudioReport {
            skipped_reason: Some("shorter than one 400 ms gating block".to_owned()),
            applied_gain_hundredths: 0,
            limiter_passes: 0,
            on_target: false,
            ..audio_report(0, 0, 0, false)
        };
        let text = audio_text(
            Some(&on_target),
            Some(&skipped),
            DeliveryProfile::Youtube1080p,
        );
        assert!(
            text.contains("normalization skipped: shorter than one 400 ms gating block"),
            "a skip states which skip it was:\n{text}"
        );
        assert!(
            !text.contains("limiter passes"),
            "and never also reports a step that did not run:\n{text}"
        );

        // Unavailable, and nothing measured at all.
        let text = audio_text(Some(&unavailable), None, DeliveryProfile::Youtube1080p);
        assert!(
            text.contains("the file is untouched")
                && text.contains("audio verification could not run: the file has no audio stream"),
            "the encode is not in question, only the measurement:\n{text}"
        );
        let text = audio_text(None, None, DeliveryProfile::Youtube1080p);
        assert!(
            text.contains("No export has had its audio verified in this session."),
            "and before the first export the block says so:\n{text}"
        );

        // A silent file is a warning with both readings it could mean.
        let silent = audio_verification(Some(target), None, None);
        let text = audio_text(Some(&silent), Some(&report), DeliveryProfile::Youtube1080p);
        assert_eq!(
            audio_verification_status(Some(&silent)).label,
            "AUDIO OFF TARGET"
        );
        assert!(
            text.contains("integrated — LUFS") && text.contains("delivery_audio_silent"),
            "a file with no gated loudness reads as a dash and an exception:\n{text}"
        );

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        for case in [
            Some(&on_target),
            Some(&off_target),
            Some(&over_ceiling),
            Some(&measured_only),
            Some(&unavailable),
            None,
        ] {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                verification_block(ui, None, case, Some(&report), DeliveryProfile::Youtube1080p);
            });
            let painted = crate::theme::painted_text(&output);
            assert!(
                painted.iter().any(|text| text == "AUDIO"),
                "the block draws its AUDIO sub-heading; it painted {painted:?}"
            );
            assert!(
                painted
                    .iter()
                    .any(|text| text == audio_verification_status(case).label),
                "and the verdict for {:?}; it painted {painted:?}",
                audio_verification_status(case).label
            );
        }
    }

    /// AU3 §7 B15, in `a_sub_decibel_psnr_keeps_its_sign`'s manner: an
    /// applied gain is a **change**, so it carries its direction, and a value
    /// in `(-1, 0)` keeps its sign the way PSNR does.
    #[test]
    fn au3_a_sub_decibel_normalization_gain_keeps_its_sign() {
        assert_eq!(signed_decibels(-50), "-0.50");
        assert_eq!(signed_decibels(-1), "-0.01");
        assert_eq!(signed_decibels(0), "+0.00");
        assert_eq!(signed_decibels(1), "+0.01");
        assert_eq!(signed_decibels(1_600), "+16.00");
        assert_eq!(optional_decibels(None), crate::mixer_pane_ui::LOUDNESS_NONE);
        assert_eq!(optional_decibels(Some(-1_400)), "-14.00");

        let mut report = audio_report(640, 1, 0, true);
        report.applied_gain_hundredths = -50;
        let text = audio_text(
            Some(&audio_verification(
                Some(DeliveryProfile::Youtube1080p.loudness_target()),
                Some(-1_400),
                Some(-150),
            )),
            Some(&report),
            DeliveryProfile::Youtube1080p,
        );
        assert!(
            text.contains("normalization gain -0.50 dB"),
            "the sign survives into the block: {text}"
        );
    }

    /// AU3 §6.8 and §7 B16: DESIGN.md's Dialogs section describes the Part B
    /// surface, in the words the dialog actually paints.
    ///
    /// The five labels are pinned from the functions that produce them, so a
    /// renamed verdict is a documentation change the compiler and this test
    /// notice together.
    #[test]
    fn au3_the_design_note_states_the_export_loudness_rules() {
        const DESIGN: &str = include_str!("../../../docs/DESIGN.md");
        let dialogs = DESIGN
            .split_once("### Dialogs and confirmations")
            .expect("DESIGN.md has a Dialogs section")
            .1
            .split_once("\n## ")
            .expect("the Dialogs section ends at the next heading")
            .0;
        // The file is hard-wrapped, so each phrase is one that fits a line.
        for expected in [
            "The export dialog's `Loudness` row is a checkbox naming the profile's target in",
            "LUFS and dBTP; like the delivery depth it is a job parameter and never a",
            "document edit, and its muted line says that monitoring is not delivery.",
            "verification block carries an `AUDIO` sub-block",
            "only the ceiling is danger",
        ] {
            assert!(
                dialogs.contains(expected),
                "DESIGN.md's Dialogs section must state: {expected}"
            );
        }
        let target = DeliveryProfile::Youtube1080p.loudness_target();
        let labels = [
            audio_verification_status(Some(&audio_verification(
                Some(target),
                Some(-1_400),
                Some(-150),
            )))
            .label,
            audio_verification_status(Some(&audio_verification(
                Some(target),
                Some(-1_800),
                Some(-150),
            )))
            .label,
            audio_verification_status(Some(&audio_verification(
                Some(target),
                Some(-1_400),
                Some(40),
            )))
            .label,
            audio_verification_status(Some(&audio_verification(None, Some(-1_950), Some(-320))))
                .label,
            audio_verification_status(None).label,
        ];
        for label in labels {
            assert!(
                dialogs.contains(&format!("`{label}`")),
                "DESIGN.md's Dialogs section must name the `{label}` verdict"
            );
        }
    }
}

#[cfg(test)]
mod hdr_tests;
