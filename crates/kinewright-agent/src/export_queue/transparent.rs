//! Queued exports of one clip with its transparency, as a folder of PNG files.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use kinewright_core::{
    AssetId, ClipId, Document, ExportCancellation, IsolatedClip, IsolationNote, MediaError,
    MediaSourceFingerprint, TransparentExportReport, isolate_clip,
};
use kinewright_media::check_transparent_export_folder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    ExportJobId, ExportJobProgress, ExportJobRecord, ExportJobState, ExportQueue, ExportQueueError,
    QueueState, Work, canonical_output_path, export_media_preflight, lock_jobs, lut_preflight,
    mark_cancelled, mark_failed, mark_running, panic_message, preflight_with_source_identities,
    source_identity_drift, with_progress,
};

/// What an export of one clip with its transparency adds to its job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TransparentExportJob {
    pub clip: ClipId,
    /// What the project does around the clip that the files do not show.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<IsolationNote>,
    /// Read back from the files. Present once the folder is in place, also
    /// when the job was cancelled too late to stop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<TransparentExportReport>,
}

pub(super) struct TransparentWork {
    id: ExportJobId,
    clip: IsolatedClip,
    folder: PathBuf,
    cancellation: ExportCancellation,
    verified_sources: BTreeMap<AssetId, MediaSourceFingerprint>,
}

impl ExportQueue {
    /// Queue one clip of `document` as numbered PNG files with transparency.
    /// `folder` is created, or may exist when it is empty.
    ///
    /// # Errors
    ///
    /// Returns an error for a clip without a picture of its own, a folder that
    /// has files in it or is where media of the project belongs, missing media or looks of that clip, or a stopped or
    /// full queue.
    pub fn enqueue_transparent(
        &self,
        document: &Document,
        clip: ClipId,
        folder: &Path,
    ) -> Result<ExportJobRecord, ExportQueueError> {
        self.runtime.check_admission()?;
        let folder = canonical_output_path(folder)?;
        let folder = check_transparent_export_folder(&folder, document)
            .map_err(ExportQueueError::OutputFolder)?;
        let isolated = isolate_clip(document, clip)?;
        let (media, verified_sources) =
            preflight_with_source_identities(&isolated.document, self.state.analysis.as_ref());
        if !media.export_ready() {
            return Err(ExportQueueError::MediaPreflight(Box::new(media)));
        }
        let luts = lut_preflight(&isolated.document, &self.state.lut_project_path)?;
        if !luts.export_ready() {
            return Err(ExportQueueError::LutPreflight(Box::new(luts)));
        }
        self.accept(folder.clone(), |id, cancellation| {
            let record = ExportJobRecord {
                id,
                output_path: folder.clone(),
                profile: None,
                focus_x_percent: 50,
                focus_y_percent: 50,
                overwrite: false,
                state: ExportJobState::Queued,
                progress: ExportJobProgress::default(),
                conformance: None,
                delivery_bit_depth: None,
                delivery_lane: None,
                programme_light: None,
                error: None,
                verification: None,
                verification_unavailable_reason: None,
                verifying: false,
                audio_report: None,
                audio_verification: None,
                audio_verification_unavailable_reason: None,
                transparent: Some(TransparentExportJob {
                    clip,
                    notes: isolated.notes.clone(),
                    report: None,
                }),
            };
            let work = TransparentWork {
                id,
                clip: isolated,
                folder,
                cancellation,
                verified_sources,
            };
            (record, Work::Transparent(work))
        })
    }
}

pub(super) fn run(state: &Arc<QueueState>, work: &TransparentWork) {
    if work.cancellation.is_cancelled() || !mark_running(state, work.id) {
        mark_cancelled(state, work.id, None, None);
        return;
    }
    if let Err(reason) = check_again(state, work) {
        mark_failed(state, work.id, reason);
        return;
    }
    let result = with_progress(state, work.id, |progress| {
        state.exporter.export_transparent(
            &work.clip,
            &work.folder,
            work.cancellation.clone(),
            progress,
        )
    });
    match result {
        Ok(Ok(report)) => settle(state, work, report),
        Ok(Err(MediaError::Cancelled)) => mark_cancelled(state, work.id, None, None),
        Ok(Err(error)) => mark_failed(state, work.id, error.to_string()),
        Err(payload) => {
            let reason = panic_message(payload.as_ref());
            mark_failed(state, work.id, format!("export backend panicked: {reason}"));
        }
    }
}

/// The folder and the project's files may have changed while the job waited.
fn check_again(state: &QueueState, work: &TransparentWork) -> Result<(), String> {
    check_transparent_export_folder(&work.folder, &work.clip.document)?;
    let media = export_media_preflight(&work.clip.document, state.analysis.as_ref());
    if !media.export_ready() {
        return Err(media.summary());
    }
    let luts = lut_preflight(&work.clip.document, &state.lut_project_path)
        .map_err(|error| error.to_string())?;
    if !luts.export_ready() {
        return Err(luts.summary());
    }
    Ok(())
}

fn settle(state: &Arc<QueueState>, work: &TransparentWork, report: TransparentExportReport) {
    let sources = &work.verified_sources;
    let drift = source_identity_drift(&work.clip.document, state.analysis.as_ref(), sources);
    if let Some(reason) = drift {
        let moved = set_aside(&work.folder);
        let changed = ExportQueueError::SourceIdentityChanged(reason);
        mark_failed(state, work.id, format!("{changed}; {moved}"));
        return;
    }
    if let Some(job) = lock_jobs(state).get_mut(&work.id) {
        // A cancel that came too late keeps its state, and the report says
        // that the files are there.
        if job.record.state != ExportJobState::Cancelled {
            job.record.state = ExportJobState::Completed;
            job.record.progress = ExportJobProgress {
                completed_frames: report.frames,
                total_frames: report.frames,
            };
        }
        if let Some(transparent) = &mut job.record.transparent {
            transparent.report = Some(report);
        }
    }
}

/// Move a folder whose footage changed under it away from the chosen name.
fn set_aside(folder: &Path) -> String {
    let mut last = String::new();
    for number in 1..100 {
        let mut name = folder.as_os_str().to_owned();
        name.push(".untrusted");
        if number > 1 {
            name.push(format!("-{number}"));
        }
        let aside = PathBuf::from(name);
        if fs::symlink_metadata(&aside).is_ok() {
            continue;
        }
        match fs::rename(folder, &aside) {
            Ok(()) => return format!("its files were moved to {}", aside.display()),
            Err(error) => last = error.to_string(),
        }
    }
    format!(
        "its files could not be moved ({last}); do not use {}",
        folder.display()
    )
}
