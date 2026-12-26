use std::{path::PathBuf, sync::Arc};

use kinewright_core::{
    Analysis, AssetId, AudioEdit, Command, Document, Event, ExportCancellation, IncidentSubject,
    JournalCommand, MAIN_TIMELINE, MediaAsset, Operation,
};
use kinewright_media::{SessionMedia, voice_take};
use kinewright_project::{
    LockfileHandle, bundle::BundleWriteAdmission, operation_actor::Notification,
};

use super::super::{Dispatch, Job, KinewrightApp, ProjectSession, Target, View, egui};

#[derive(PartialEq, Eq)]
pub(super) struct Destination {
    path: PathBuf,
    writer: String,
}

pub(super) fn destination(project: &ProjectSession) -> Result<Destination, &'static str> {
    if project.is_owned() {
        return Err("Voice isolation unavailable in Studio.");
    }
    let path = project
        .project_path
        .as_ref()
        .filter(|path| path.is_absolute())
        .ok_or("Save the project first.")?;
    let writer = project.recovery.writer().ok_or("Project unavailable.")?;
    Ok(Destination {
        path: path.clone(),
        writer: writer.claim.claim_id,
    })
}

fn store(
    media: &SessionMedia,
    asset: &MediaAsset,
    samples: &[f32],
    writer: &LockfileHandle,
    admission: &BundleWriteAdmission,
    cancel: &ExportCancellation,
) -> Result<MediaAsset, String> {
    let path = writer.resolved_identity();
    let check = || {
        if cancel.is_cancelled() {
            return Err("Cancelled".to_owned());
        }
        writer.verify().map_err(|e| e.to_string())?;
        admission
            .authorize_legacy_write(path)
            .map_err(|e| e.to_string())?;
        media
            .verify_sample_source(asset, cancel)
            .map_err(|e| e.to_string())
    };
    check()?;
    let mut take = voice_take::store(path, samples, cancel).map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    // Reserve an id through the same allocator as concurrent imports.
    let probed = media.probe(&take.path).map_err(|e| e.to_string())?;
    if probed.source_fingerprint != take.source_fingerprint {
        return Err("Voice take changed.".into());
    }
    take.id = probed.id;
    check()?;
    Ok(take)
}

pub(super) fn save(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    asset: &MediaAsset,
    samples: Arc<Vec<f32>>,
) -> Result<Job<MediaAsset>, String> {
    let project = app.focused();
    if project.document.asset(AssetId(u64::MAX)).is_some() {
        return Err("Voice take ID unavailable.".into());
    }
    let writer = project.recovery.writer().ok_or("Project unavailable.")?;
    let path = destination(project)?.path;
    let admission = project.source_admission.clone();
    let asset = asset.clone();
    Job::start(app, ctx, move |media, cancel| {
        if !writer.names_project(&path) {
            return Err("Project path changed.".into());
        }
        store(media, &asset, &samples, &writer, &admission, cancel)
    })
}

fn operations(
    document: &Document,
    target: Target,
    take: MediaAsset,
    decoded_frames: u64,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::new();
    let asset = if let Some(existing) = document.media_pool.iter().find(|entry| {
        entry.path == take.path
            && entry.source_fingerprint == take.source_fingerprint
            && entry.kind == take.kind
            && entry.duration == take.duration
            && entry.fps == take.fps
    }) {
        existing.id
    } else {
        let id = take.id;
        if id == AssetId(0) || document.asset(id).is_some() {
            return Err("Voice take ID unavailable.".into());
        }
        operations.push(Operation::AddAsset { asset: take });
        id
    };
    operations.push(
        Operation::EditSampleAudio {
            clip: target.recording,
            edit: AudioEdit::ReplaceTake {
                asset,
                decoded_frames,
            },
        }
        .inside(target.timeline),
    );
    Ok(operations)
}

impl View {
    pub(super) fn submit_take(&mut self, app: &mut KinewrightApp, take: MediaAsset, frames: u64) {
        self.error = None;
        let operations = match operations(&app.focused().document, self.target, take, frames) {
            Ok(operations) => operations,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let command = Command::DoBatchIfRevision {
            expected: self.revision,
            operations: operations.clone(),
        };
        match app
            .focused_mut()
            .send_manual_to(MAIN_TIMELINE, command, None)
        {
            Ok(()) => self.dispatch = Dispatch::Take(operations),
            Err(error) => app.note_manual_send_error(
                error,
                IncidentSubject::Clip(self.target.recording),
                "Could not apply the voice take.",
            ),
        }
    }

    // Revision-gated batches have no CommandToken. Match the submitted operations
    // on acceptance or rejection and the planned revision on a conflict.
    pub(in super::super) fn observe_take(&mut self, reply: &Notification) {
        let Dispatch::Take(sent) = &self.dispatch else {
            return;
        };
        self.error = match reply {
            Ok(Event::DocumentChanged {
                journal_command: Some(JournalCommand::DoBatch(done)),
                ..
            }) if done == sent => None,
            Ok(Event::BatchRejected { operations, error }) if operations == sent => {
                Some(error.to_string())
            }
            Ok(Event::RevisionConflict {
                expected,
                token: None,
                ..
            }) if *expected == self.revision => Some("Timeline changed. Retry the edit.".into()),
            Ok(Event::MutationRefused {
                reason,
                token: None,
            }) => Some(reason.to_string()),
            Err(refusal) if refusal.token.is_none() => Some(refusal.to_string()),
            _ => return,
        };
        self.dispatch = Dispatch::Idle;
    }
}
