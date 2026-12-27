use std::{path::PathBuf, sync::Arc};

use kinewright_core::{
    Analysis, AssetId, AudioEdit, Command, Document, Event, ExportCancellation, IncidentSubject,
    JournalCommand, MAIN_TIMELINE, MediaAsset, Operation,
};
use kinewright_media::{SessionMedia, voice_take};
use kinewright_project::{
    LockfileHandle, bundle::BundleWriteAdmission, editing_session::VoiceTakeTarget,
    operation_actor::Notification,
};

use super::super::{Dispatch, Job, KinewrightApp, ProjectSession, Target, View, egui};

#[derive(PartialEq, Eq)]
pub(super) enum Destination {
    Linked { path: PathBuf, writer: String },
    Studio(PathBuf),
}

pub(super) enum Prepared {
    Linked(Box<MediaAsset>),
    Studio(Arc<Vec<u8>>),
}

pub(super) fn destination(project: &ProjectSession) -> Result<Destination, &'static str> {
    let path = project
        .project_path
        .as_ref()
        .filter(|path| path.is_absolute())
        .ok_or("Save the project first.")?;
    if project.is_owned() {
        if project.ja1_read_only()
            || project.ja1.is_none()
            || project.studio.manual_inputs.is_none()
        {
            return Err("Recording unavailable.");
        }
        // The local writer publishes against the last saved manual checkpoint.
        // A hosted manual session submits its current edit with the request.
        if !project.studio_host_managed() && project.edit_dirty() {
            return Err("Save changes first.");
        }
        return Ok(Destination::Studio(path.clone()));
    }
    let writer = project.recovery.writer().ok_or("Project unavailable.")?;
    Ok(Destination::Linked {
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
    #[cfg(test)] after_probe: Option<fn(&std::path::Path)>,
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
    let take = voice_take::store(path, samples, cancel).map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    // Reserve an id through the same allocator as concurrent imports.
    let mut probed = media.probe(&take.path).map_err(|e| e.to_string())?;
    if probed.source_fingerprint != take.source_fingerprint {
        return Err("Voice take changed.".into());
    }
    probed.name = take.name;
    #[cfg(test)]
    if let Some(change) = after_probe {
        change(&probed.path);
    }
    check()?;
    // Recheck the bounded WAV after the potentially much larger original.
    media
        .verify_sample_source(&probed, cancel)
        .map_err(|e| e.to_string())?;
    Ok(probed)
}

pub(super) fn save(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    asset: &MediaAsset,
    samples: Arc<Vec<f32>>,
) -> Result<Job<Prepared>, String> {
    let project = app.focused();
    if project.document.asset(AssetId(u64::MAX)).is_some() {
        return Err("Voice take ID unavailable.".into());
    }
    let asset = asset.clone();
    let Destination::Linked { path, .. } = destination(project)? else {
        return Job::start(app, ctx, move |media, cancel| {
            let check = || {
                media
                    .verify_sample_source(&asset, cancel)
                    .map_err(|e| e.to_string())
            };
            check()?;
            let wav = voice_take::wav(&samples).map_err(|e| e.to_string())?;
            check()?;
            Ok(Prepared::Studio(Arc::new(wav)))
        });
    };
    let writer = project.recovery.writer().ok_or("Project unavailable.")?;
    let admission = project.source_admission.clone();
    #[cfg(test)]
    let after_probe = app.sample_editor.after_voice_probe;
    Job::start(app, ctx, move |media, cancel| {
        let result = if writer.names_project(&path) {
            store(
                media,
                &asset,
                &samples,
                &writer,
                &admission,
                cancel,
                #[cfg(test)]
                after_probe,
            )
        } else {
            Err("Project path changed.".into())
        };
        writer.release_if_last();
        result.map(Box::new).map(Prepared::Linked)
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
    pub(super) fn submit_take(
        &mut self,
        app: &mut KinewrightApp,
        prepared: Prepared,
        asset: &MediaAsset,
        frames: std::ops::Range<u64>,
    ) {
        self.error = None;
        if !self.current(app.focused()) {
            return;
        }
        let take = match prepared {
            Prepared::Studio(wav) => {
                let target = VoiceTakeTarget {
                    revision: self.revision,
                    timeline: self.target.timeline,
                    clip: self.target.recording,
                    source: asset.id,
                    frames,
                    fingerprint: asset.source_fingerprint.clone(),
                };
                app.start_ja1(crate::ja1_attachment::Action::ApplyVoiceTake { target, wav });
                if app.focused().ja1_job.is_some() {
                    self.dispatch = Dispatch::StudioTake;
                }
                return;
            }
            Prepared::Linked(take) => *take,
        };
        let operations = match operations(
            &app.focused().document,
            self.target,
            take,
            frames.end - frames.start,
        ) {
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
