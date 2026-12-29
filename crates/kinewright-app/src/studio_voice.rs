//! Spoken feedback retains its capture until the authenticated owner acknowledges it.
use crate::{
    app::KinewrightApp,
    recording::feedback_capture::{Capture, CaptureReservation, CapturedAudio},
    studio_feedback::{FeedbackRefusal, HANDOFF_REFUSAL},
};
use eframe::egui;
use kinewright_agent::writer_host::{HostClient, HostCommand, HostReply};
use kinewright_project::{
    receipts::IssuerId,
    studio_records::{CommentId, FeedbackEvidenceKind, NoteId},
    voice_ingress::VoiceUpload,
};
use std::{
    io::Read as _,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

type Reply = Receiver<Result<(HostReply, Option<u64>), String>>;
struct UploadReply {
    descriptor: VoiceUpload,
    result: Result<HostReply, String>,
}

pub(crate) fn recover_upload(
    client: &HostClient,
    descriptor: &mut VoiceUpload,
) -> Result<Option<HostReply>, String> {
    client
        .recover_voice_upload(descriptor)
        .map_err(|e| e.to_string())
}

#[derive(Default)]
pub(crate) struct Voice {
    state: State,
    project: Option<kinewright_project::bundle_records::ProjectId>,
    note: Option<NoteId>,
    comment: Option<CommentId>,
    issuer: Option<IssuerId>,
    message: String,
    text: String,
    edited: bool,
    pending_choice: Option<PendingChoice>,
    /// When to retry keeping a finished capture whose binding failed to be
    /// kept: `None` once its `NoteId`, anchor, audio and log are durable.
    retain_at: Option<Instant>,
    /// A received acknowledgment waits for these notes to meet their own
    /// project's host before it is attached (S3 stage fix 4).
    held_ack: bool,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PendingChoice {
    envelope: kinewright_project::studio_records::MetadataEnvelope,
    note: kinewright_project::studio_records::NoteId,
    text_ref: kinewright_project::bundle_records::ObjectRef,
    comment: CommentId,
    text: String,
    draft_text: String,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeptVoice {
    comment: CommentId,
    #[serde(skip)]
    model_installs_seen: u64,
    capture: Option<crate::recording::feedback_capture::KeptCapture>,
    upload: Option<VoiceUpload>,
    status: Option<kinewright_agent::writer_host::VoiceStatus>,
    text: String,
    edited: bool,
    pending_choice: Option<PendingChoice>,
}
/// Said wherever a transition would drop a spoken note that is still recording.
pub(crate) const RECORDING_REFUSAL: &str =
    "Stop the recording first. Your note is still recording.";
/// Said for a finished note whose binding is not kept on this computer yet.
pub(crate) const UNKEPT_REFUSAL: &str =
    "Your note hasn't been saved yet. Retry, or wait for it to save.";
/// Said when the picture shown belongs to another project than the notes.
pub(crate) const PICTURE_REFUSAL: &str = "Select this version again before recording a note.";
/// The close warning's lines for them: neither has a discard.
pub(crate) const RECORDING_CLOSE_TEXT: &str = "A spoken note is still recording. Stop it first: Close keeps it only once it stops, and Discard does not drop it.";
pub(crate) const UNKEPT_CLOSE_TEXT: &str = "A spoken note is not saved on this computer yet. Wait for it to save, or press Retry upload: Close keeps it only once it is saved, and Discard does not drop it.";
/// How often a failed capture retention is tried again.
const RETAIN_RETRY: Duration = Duration::from_millis(500);
impl Voice {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn recording_fixture(
        capture: Capture,
        project: kinewright_project::bundle_records::ProjectId,
    ) -> Self {
        let note = Some(capture.note_id().clone());
        Self {
            state: State::Recording(capture),
            project: Some(project),
            note,
            ..Self::default()
        }
    }

    /// Why nothing may change this project's identity or end its session: a
    /// capture with no durably kept binding. That is a live recording (S3
    /// stage fix 1), or a finished one whose retention write failed (fix 2).
    /// An acknowledgment held for its own project's host also waits (fix 4).
    pub(crate) fn unkept(&self) -> Option<&'static str> {
        match &self.state {
            State::Recording(_) => Some(RECORDING_REFUSAL),
            State::Unprepared(_) | State::Upload { .. } if self.retain_at.is_some() => {
                Some(UNKEPT_REFUSAL)
            }
            State::Upload { .. } if self.held_ack => Some(UNKEPT_REFUSAL),
            _ => None,
        }
    }
    /// Whether this project's notes must stay open for the capture: it has no
    /// kept binding yet. A held acknowledgment does not hold them: its binding
    /// and upload are kept in its own project's file, which finishes it when
    /// that project is open again.
    pub(crate) fn binding_pending(&self) -> bool {
        match &self.state {
            State::Recording(_) => true,
            State::Unprepared(_) | State::Upload { .. } => self.retain_at.is_some(),
            _ => false,
        }
    }
    pub(crate) fn close_text(&self) -> Option<&'static str> {
        self.unkept().map(|why| {
            if why == RECORDING_REFUSAL {
                RECORDING_CLOSE_TEXT
            } else {
                UNKEPT_CLOSE_TEXT
            }
        })
    }
    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.state, State::Recording(_))
    }
    pub(crate) fn stop_recording(&self) {
        if let State::Recording(capture) = &self.state {
            capture.stop();
        }
    }
}
impl KeptVoice {
    pub(crate) fn holds_work(&self) -> bool {
        self.capture.is_some() || self.edited || self.pending_choice.is_some()
    }
}
#[derive(Default)]
enum State {
    #[default]
    Idle,
    Recording(Capture),
    Unprepared(Box<CapturedAudio>),
    Upload {
        captured: Box<CapturedAudio>,
        upload: VoiceUpload,
        log: Vec<u8>,
        reply: Option<Receiver<UploadReply>>,
    },
    Saved {
        residue: Option<Box<CapturedAudio>>,
        status: kinewright_agent::writer_host::VoiceStatus,
        reply: Option<Reply>,
        next_poll: Instant,
    },
}
fn upload(
    client: HostClient,
    captured: &CapturedAudio,
    descriptor: VoiceUpload,
    log: Vec<u8>,
    settled: Option<HostReply>,
) -> Result<Receiver<UploadReply>, String> {
    let path = captured.path.clone();
    #[cfg(all(test, target_os = "linux"))]
    let test_gate = tests::UPLOAD_GATE.with(|gate| gate.borrow_mut().take());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("studio-voice-upload".into())
        .spawn(move || {
            let result = (|| {
                #[cfg(all(test, target_os = "linux"))]
                if let Some((started, release)) = test_gate {
                    let _ = started.send(());
                    tests::wait_for_upload_signal(&release, Duration::from_secs(15))
                        .map_err(|e| e.to_string())?;
                }
                if let Some(reply) = settled {
                    return Ok(reply);
                }
                let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
                client
                    .acknowledge_voice(descriptor.clone(), file.chain(std::io::Cursor::new(log)))
                    .map_err(|e| e.to_string())
            })();
            let _ = tx.send(UploadReply { descriptor, result });
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}
impl KinewrightApp {
    fn feedback_capture_directory(&self) -> Result<std::path::PathBuf, String> {
        kinewright_media::data_subdirectory(
            &self.data_dir,
            std::path::Path::new("feedback-captures"),
        )
        .map_err(|e| e.to_string())
    }

    fn keep_voice_editor(&mut self) -> Result<(), String> {
        let voice = &self.focused().studio.voice;
        let (Some(note), Some(comment)) = (voice.note.clone(), voice.comment.clone()) else {
            return Ok(());
        };
        if voice.project.as_ref() != self.focused().studio.feedback.keeping.project() {
            return Err("Spoken draft belongs to another project".into());
        }
        let text = voice.text.clone();
        let edited = voice.edited;
        let pending_choice = voice.pending_choice.clone();
        let status = match &voice.state {
            State::Saved { status, .. } => Some(status.clone()),
            _ => None,
        };
        let feedback = &mut self.focused_mut().studio.feedback;
        if !feedback.voices.contains_key(&note) && feedback.voices.len() >= 128 {
            return Err("128 kept spoken notes maximum".into());
        }
        let kept = feedback
            .voices
            .entry(note.clone())
            .or_insert_with(|| KeptVoice {
                comment,
                model_installs_seen: 0,
                capture: None,
                upload: None,
                status: None,
                text: String::new(),
                edited: false,
                pending_choice: None,
            });
        kept.text = text;
        kept.edited = edited;
        kept.pending_choice = pending_choice;
        if status.is_some() {
            kept.status = status;
        }
        feedback.active_voice = Some(note);
        feedback.changed = true;
        feedback.retain_for_dispatch()
    }
    /// Keep `captured`'s binding in this project's file. Until that succeeds the
    /// capture stays guarded, and the frame loop tries again (S3 stage fix 2).
    fn keep_voice_capture(
        &mut self,
        captured: &CapturedAudio,
        upload: Option<&VoiceUpload>,
    ) -> Result<(), String> {
        let kept = self.bind_voice_capture(captured, upload);
        self.focused_mut().studio.voice.retain_at =
            kept.is_err().then(|| Instant::now() + RETAIN_RETRY);
        kept
    }
    /// Retry a failed retention once it is due; say when it succeeds.
    fn retry_voice_retention(&mut self, captured: &CapturedAudio, upload: Option<&VoiceUpload>) {
        if self
            .focused()
            .studio
            .voice
            .retain_at
            .is_none_or(|at| Instant::now() < at)
        {
            return;
        }
        self.focused_mut().studio.voice.message = match self.keep_voice_capture(captured, upload) {
            Ok(()) => "Your note is saved on this computer. Retry upload to send it.".into(),
            Err(why) => format!("{UNKEPT_REFUSAL} ({why})"),
        };
    }
    /// Every frame, whatever the layout shows: retry a failed retention once
    /// it is due, so storage that comes back is used outside Studio too.
    pub(crate) fn poll_voice_retention(&mut self, ctx: &egui::Context) {
        if self.focused().studio.voice.retain_at.is_none() {
            return;
        }
        let state = std::mem::take(&mut self.focused_mut().studio.voice.state);
        match &state {
            State::Unprepared(captured) => self.retry_voice_retention(captured, None),
            State::Upload {
                captured, upload, ..
            } => self.retry_voice_retention(captured, Some(upload)),
            _ => (),
        }
        let voice = &mut self.focused_mut().studio.voice;
        voice.state = state;
        if let Some(at) = voice.retain_at {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
    }
    /// Record starts a note, or stops the one recording.
    pub(crate) fn can_record(&self) -> bool {
        self.focused().studio.voice.is_recording() || self.feedback_handoff().is_none()
    }
    fn bind_voice_capture(
        &mut self,
        captured: &CapturedAudio,
        upload: Option<&VoiceUpload>,
    ) -> Result<(), String> {
        // A capture is kept only in its own project's file: one filed under
        // another project could be restored by neither (S3 stage fix 3).
        if self.focused().studio.feedback.keeping.project() != Some(captured.project()) {
            return Err("these notes belong to another project".into());
        }
        self.keep_voice_editor()?;
        let binding = captured.kept_binding().map_err(|e| e.to_string())?;
        let feedback = &mut self.focused_mut().studio.feedback;
        let kept = feedback
            .voices
            .get_mut(captured.note_id())
            .ok_or("Voice draft missing")?;
        kept.capture = Some(binding);
        kept.upload = upload.cloned();
        feedback.retain_for_dispatch()
    }
    fn dispatch_voice_upload(
        &mut self,
        client: HostClient,
        captured: &CapturedAudio,
        mut descriptor: VoiceUpload,
        log: Vec<u8>,
    ) -> Result<Receiver<UploadReply>, String> {
        let settled = recover_upload(&client, &mut descriptor)?;
        self.keep_voice_capture(captured, Some(&descriptor))?;
        upload(client, captured, descriptor, log, settled)
    }
    fn restore_spoken_note(&mut self, note: &NoteId) -> Result<(), String> {
        let kept = self
            .focused()
            .studio
            .feedback
            .voices
            .get(note)
            .cloned()
            .ok_or("Kept spoken note missing")?;
        let comment = kept.comment.clone();
        if kept.status.is_some()
            && !self
                .focused()
                .studio
                .feedback
                .drafts
                .iter()
                .any(|draft| draft.comment == comment)
        {
            self.with_feedback(|feedback, port| -> Result<(), String> {
                feedback.refresh(&*port)?;
                let saved = feedback
                    .saved
                    .iter()
                    .find(|saved| saved.comment == comment)
                    .cloned()
                    .ok_or("Saved spoken note missing")?;
                feedback.revise(&saved);
                Ok(())
            })??;
        }
        self.focused_mut().studio.feedback.active_voice = Some(note.clone());
        self.focused_mut().studio.feedback.active = Some(comment);
        let voice = &mut self.focused_mut().studio.voice;
        if voice.note.as_ref() != Some(note) {
            voice.message.clear();
        }
        voice.comment = Some(kept.comment);
        voice.note = Some(note.clone());
        voice.text = kept.text;
        voice.edited = kept.edited;
        voice.pending_choice = kept.pending_choice;
        voice.issuer = voice
            .pending_choice
            .as_ref()
            .map(|p| p.envelope.id.issuer.clone())
            .or_else(|| kept.upload.as_ref().map(|u| u.envelope.id.issuer.clone()));
        let state = if let Some(binding) = kept.capture {
            let context = self
                .focused()
                .ja1
                .as_ref()
                .ok_or("Project unavailable")?
                .studio_context(&binding.anchor.snapshot)
                .map_err(|e| e.to_string())?;
            let captured = Box::new(
                binding
                    .restore(&context, &self.feedback_capture_directory()?)
                    .map_err(|e| e.to_string())?,
            );
            if let Some(descriptor) = kept.upload {
                let log = captured.playhead_bytes().map_err(|e| e.to_string())?;
                let reply = self.dispatch_voice_upload(
                    self.voice_client()?,
                    &captured,
                    descriptor.clone(),
                    log.clone(),
                );
                let reply = match reply {
                    Ok(reply) => Some(reply),
                    Err(why) => {
                        self.focused_mut().studio.voice.message = why;
                        None
                    }
                };
                State::Upload {
                    captured,
                    upload: descriptor,
                    log,
                    reply,
                }
            } else {
                self.prepare_voice_upload(captured)
            }
        } else if let Some(status) = kept.status {
            State::Saved {
                residue: None,
                status,
                reply: None,
                next_poll: Instant::now(),
            }
        } else {
            State::Idle
        };
        self.focused_mut().studio.voice.state = state;
        Ok(())
    }
    fn acknowledge_spoken_capture(
        &mut self,
        captured: Box<CapturedAudio>,
        status: kinewright_agent::writer_host::VoiceStatus,
    ) -> Result<State, (Box<CapturedAudio>, FeedbackRefusal)> {
        // The capture's files go only once the attached draft is kept by the
        // owner whose project's host admitted its evidence.
        let attached = self
            .attach_voice(
                &self.focused().studio.voice.comment.clone().unwrap(),
                status.voice.clone(),
                status.voice.chosen_transcript_revision.clone(),
            )
            .and_then(|()| {
                let feedback = &mut self.focused_mut().studio.feedback;
                let kept = feedback
                    .voices
                    .get_mut(&status.voice.note_id)
                    .ok_or_else(|| FeedbackRefusal::Failed("Voice draft missing".into()))?;
                kept.status = Some(status.clone());
                feedback
                    .retain_for_dispatch()
                    .map_err(FeedbackRefusal::Failed)
            });
        if let Err(why) = attached {
            return Err((captured, why));
        }
        self.focused_mut().studio.voice.message.clear();
        let residue = match captured.cleanup_acknowledged() {
            Ok(()) => {
                let feedback = &mut self.focused_mut().studio.feedback;
                let kept = feedback.voices.get_mut(&status.voice.note_id).unwrap();
                kept.capture = None;
                kept.upload = None;
                if let Err(why) = feedback.persist() {
                    self.focused_mut().studio.voice.message = why;
                }
                None
            }
            Err(why) => {
                self.focused_mut().studio.voice.message =
                    format!("Audio saved. Capture cleanup needs retry: {why}");
                Some(captured)
            }
        };
        if let Ok(client) = self.voice_client() {
            let _ = client.request(HostCommand::StartTranscription {
                note: status.voice.note_id.clone(),
            });
        }
        Ok(State::Saved {
            residue,
            status,
            reply: None,
            next_poll: Instant::now(),
        })
    }
    fn prepare_voice_upload(&mut self, captured: Box<CapturedAudio>) -> State {
        if let Err(why) = self.keep_voice_capture(&captured, None) {
            self.focused_mut().studio.voice.message = format!("{UNKEPT_REFUSAL} ({why})");
            return State::Unprepared(captured);
        }
        let prepared = (|| -> Result<_, String> {
            let client = self.voice_client()?;
            let grant = client
                .request(HostCommand::IssueMetadataIssuer {
                    issuer: self.focused().studio.voice.issuer.clone(),
                })
                .map_err(|e| e.to_string())?;
            if let Some(error) = grant.error {
                return Err(error.message);
            }
            let grant = grant.metadata_issuer.ok_or("Voice envelope missing")?;
            self.focused_mut().studio.voice.issuer = Some(grant.envelope.id.issuer.clone());
            let (descriptor, log) = captured
                .prepare_upload(grant.envelope, grant.root_generation)
                .map_err(|e| e.to_string())?;
            let rx =
                self.dispatch_voice_upload(client, &captured, descriptor.clone(), log.clone())?;
            Ok((descriptor, log, rx))
        })();
        match prepared {
            Ok((descriptor, log, rx)) => {
                self.focused_mut().studio.voice.message = "Saving audio…".into();
                State::Upload {
                    captured,
                    upload: descriptor,
                    log,
                    reply: Some(rx),
                }
            }
            Err(why) => {
                self.focused_mut().studio.voice.message =
                    format!("Capture kept at {}. {why}", captured.path.display());
                // Keep the complete draft and its reservations even when envelope acquisition fails.
                State::Unprepared(captured)
            }
        }
    }

    /// The host for this project's spoken notes, only where it meets them: a
    /// host of another project never takes or answers for them (S3 stage fix 4).
    fn voice_client(&self) -> Result<HostClient, String> {
        let client = self
            .focused()
            .ja1
            .as_ref()
            .and_then(crate::ja1_attachment::Ja1Attachment::host_client)
            .ok_or("Save and open this project with its writer host before recording a note.")?;
        self.feedback_boundary()?;
        Ok(client)
    }
    /// Retry upload: keep the capture first, then send it again.
    pub(crate) fn voice_retry(&mut self) {
        let state = std::mem::take(&mut self.focused_mut().studio.voice.state);
        self.focused_mut().studio.voice.state = match state {
            State::Unprepared(captured) => self.prepare_voice_upload(captured),
            other => other,
        };
        let state = std::mem::take(&mut self.focused_mut().studio.voice.state);
        self.focused_mut().studio.voice.state = match state {
            State::Upload {
                captured,
                upload: descriptor,
                log,
                reply: None,
            } => {
                let reply = self.voice_client().and_then(|client| {
                    self.dispatch_voice_upload(client, &captured, descriptor.clone(), log.clone())
                });
                let reply = match reply {
                    Ok(reply) => Some(reply),
                    Err(why) => {
                        self.focused_mut().studio.voice.message = why;
                        None
                    }
                };
                State::Upload {
                    captured,
                    upload: descriptor,
                    log,
                    reply,
                }
            }
            state => state,
        };
    }
    pub(crate) fn voice_press(&mut self) {
        if let State::Recording(capture) = &self.focused().studio.voice.state {
            capture.stop();
            return;
        }
        let result = (|| -> Result<(), String> {
            self.voice_client()?;
            if matches!(
                self.focused().studio.voice.state,
                State::Upload { .. } | State::Unprepared(_)
            ) {
                return Err("The recorded note is still waiting for acknowledgment. Retry its upload first.".into());
            }
            let microphone = self
                .record_dialog
                .microphone
                .clone()
                .or_else(|| {
                    self.record_dialog
                        .devices
                        .as_ref()
                        .and_then(|d| d.audio.first().cloned())
                })
                .ok_or("Choose a microphone in Record before recording a spoken note.")?;
            self.begin_spoken_note(crate::recording::FeedbackInput::Microphone(microphone))?;
            Ok(())
        })();
        if let Err(why) = result {
            self.focused_mut().studio.voice.message = why;
            self.focused_mut().studio.tab = crate::studio::Tab::Notes;
        }
    }
    fn begin_spoken_note(&mut self, input: crate::recording::FeedbackInput) -> Result<(), String> {
        if let Some(why) = self.feedback_handoff() {
            return Err(why.into());
        }
        if self.focused().studio.voice.pending_choice.is_some() {
            return Err(
                "Retry the pending transcript choice before recording another note.".into(),
            );
        }
        self.keep_voice_editor()?;
        let feedback = &mut self.focused_mut().studio.feedback;
        while feedback.voices.len() >= 128 {
            let settled = feedback.voices.iter().find(|(_, draft)| !draft.holds_work()).map(|(note, _)| note.clone()).ok_or("128 unfinished spoken notes maximum; finish an earlier note before recording another")?;
            feedback.voices.remove(&settled);
        }
        feedback.retain_for_dispatch()?;
        let comment = self.new_feedback_note()?;
        let anchor = self.voice_anchor(&comment)?;
        let context = match self
            .focused()
            .studio
            .selection
            .clone()
            .filter(|context| context.snapshot.descriptor.key == anchor.snapshot)
        {
            Some(context) => context,
            None => std::sync::Arc::new(
                self.focused()
                    .ja1
                    .as_ref()
                    .ok_or("Project unavailable")?
                    .studio_context(&anchor.snapshot)
                    .map_err(|e| e.to_string())?,
            ),
        };
        // The picture recorded at names the project its capture is kept under:
        // a version opened before Save As still names the project left.
        if context.capture_project_id().ok().as_ref()
            != self.focused().studio.feedback.keeping.project()
        {
            return Err(PICTURE_REFUSAL.into());
        }
        let pinned = context.pin_snapshot().map_err(|e| e.to_string())?;
        let budget = CaptureReservation::reserve_context(&context).map_err(|e| e.to_string())?;
        let directory = self.feedback_capture_directory()?;
        let capture = Capture::start_input(budget, input, directory, anchor, pinned)?;
        let project = self.focused().studio.feedback.keeping.project().cloned();
        let voice = &mut self.focused_mut().studio.voice;
        voice.project = project;
        voice.note = Some(capture.note_id().clone());
        voice.comment = Some(comment);
        voice.text.clear();
        voice.edited = false;
        voice.state = State::Recording(capture);
        voice.message = "Recording at the displayed picture. Press Stop when finished.".into();
        self.keep_voice_editor()
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one frame advances the current capture, upload or ASR state while retaining its recovery carrier"
    )]
    pub(crate) fn voice_frame(&mut self) {
        let project = self.focused().studio.feedback.keeping.project().cloned();
        // A capture with no kept binding keeps its project's voice until it is kept there.
        if self.focused().studio.voice.project != project
            && !self.focused().studio.voice.binding_pending()
        {
            let note = self.focused().studio.feedback.active_voice.clone();
            self.focused_mut().studio.voice = Voice {
                project,
                ..Voice::default()
            };
            if let Some(note) = note
                && let Err(why) = self.restore_spoken_note(&note)
            {
                self.focused_mut().studio.voice.message = why;
            }
        }
        let mut keep = false;
        let state = std::mem::take(&mut self.focused_mut().studio.voice.state);
        let next = match state {
            State::Recording(capture) => match capture.finish() {
                Err(capture) => State::Recording(*capture),
                Ok(captured) => self.prepare_voice_upload(Box::new(captured)),
            },
            State::Upload {
                captured,
                upload: mut descriptor,
                log,
                mut reply,
            } => {
                let received = reply.as_ref().map(|rx| {
                    rx.try_recv().map(|r| {
                        descriptor = r.descriptor;
                        r.result
                    })
                });
                match received {
                    Some(Ok(Ok(response)))
                        if response.error.is_none() && response.voice.is_some() =>
                    {
                        let status = response.voice.clone().unwrap();
                        let acknowledged = self.acknowledge_spoken_capture(captured, status);
                        self.focused_mut().studio.voice.held_ack =
                            matches!(acknowledged, Err((_, FeedbackRefusal::Handoff)));
                        match acknowledged {
                            Ok(state) => state,
                            // Untouched, and the same reply is read again next frame.
                            Err((captured, FeedbackRefusal::Handoff)) => {
                                self.focused_mut().studio.voice.message = HANDOFF_REFUSAL.into();
                                let (again, held) = std::sync::mpsc::sync_channel(1);
                                let _ = again.send(UploadReply {
                                    descriptor: descriptor.clone(),
                                    result: Ok(response),
                                });
                                State::Upload {
                                    captured,
                                    upload: descriptor,
                                    log,
                                    reply: Some(held),
                                }
                            }
                            Err((captured, FeedbackRefusal::Failed(why))) => {
                                self.focused_mut().studio.voice.message = why;
                                State::Upload {
                                    captured,
                                    upload: descriptor,
                                    log,
                                    reply: None,
                                }
                            }
                        }
                    }
                    Some(Ok(response)) => {
                        self.focused_mut().studio.voice.message = match response {
                            Ok(r) => r.error.map_or_else(
                                || "No acknowledgment; capture is kept. Retry upload.".into(),
                                |e| e.message,
                            ),
                            Err(why) => format!("Capture is kept. Retry upload. {why}"),
                        };
                        State::Upload {
                            captured,
                            upload: descriptor,
                            log,
                            reply: None,
                        }
                    }
                    Some(Err(TryRecvError::Disconnected)) => {
                        self.focused_mut().studio.voice.message =
                            "Upload worker stopped. The capture is kept; retry upload.".into();
                        State::Upload {
                            captured,
                            upload: descriptor,
                            log,
                            reply: None,
                        }
                    }
                    _ => State::Upload {
                        captured,
                        upload: descriptor,
                        log,
                        reply: reply.take(),
                    },
                }
            }
            State::Saved {
                mut residue,
                mut status,
                mut reply,
                mut next_poll,
            } => {
                if residue
                    .as_ref()
                    .is_some_and(|capture| capture.cleanup_acknowledged().is_ok())
                {
                    residue = None;
                    if let Some(kept) = self
                        .focused_mut()
                        .studio
                        .feedback
                        .voices
                        .get_mut(&status.voice.note_id)
                    {
                        kept.capture = None;
                        kept.upload = None;
                        keep = true;
                    }
                }
                if let Some(rx) = &reply {
                    match rx.try_recv() {
                        Ok(Ok((response, installation))) => {
                            reply = None;
                            if let Some(updated) = response.voice {
                                if response.error.is_none()
                                    && let Some(installation) = installation
                                    && let Some(draft) = self
                                        .focused_mut()
                                        .studio
                                        .feedback
                                        .voices
                                        .get_mut(&updated.voice.note_id)
                                {
                                    draft.model_installs_seen = installation;
                                }
                                status = updated;
                                keep = true;
                                if !self.focused().studio.voice.edited {
                                    self.focused_mut()
                                        .studio
                                        .voice
                                        .text
                                        .clone_from(&status.text);
                                }
                            }
                            if let Some(error) = response.error {
                                self.focused_mut().studio.voice.message = error.message;
                            }
                        }
                        Ok(Err(why)) => {
                            reply = None;
                            self.focused_mut().studio.voice.message = why;
                        }
                        Err(TryRecvError::Disconnected) => reply = None,
                        Err(TryRecvError::Empty) => (),
                    }
                } else if Instant::now() >= next_poll && status.voice.original_asr_ref.is_none() {
                    if let Ok(client) = self.voice_client() {
                        let note = status.voice.note_id.clone();
                        let installs = self.lut_publisher.speech_models().installs();
                        let draft = self.focused().studio.feedback.voices.get(&note);
                        let retry = status.awaiting_model
                            && draft.is_some_and(|d| installs > d.model_installs_seen);
                        let (tx, rx) = std::sync::mpsc::sync_channel(1);
                        if std::thread::Builder::new()
                            .name("studio-voice-status".into())
                            .spawn(move || {
                                let first = if retry {
                                    HostCommand::StartTranscription { note: note.clone() }
                                } else {
                                    HostCommand::VoiceStatus { note: note.clone() }
                                };
                                let _ = tx.send(
                                    client
                                        .request(first)
                                        .and_then(|reply| {
                                            if reply
                                                .voice
                                                .as_ref()
                                                .is_some_and(|s| s.progress == "Audio saved")
                                            {
                                                client.request(HostCommand::StartTranscription {
                                                    note,
                                                })
                                            } else {
                                                Ok(reply)
                                            }
                                        })
                                        .map(|reply| (reply, retry.then_some(installs)))
                                        .map_err(|e| e.to_string()),
                                );
                            })
                            .is_ok()
                        {
                            reply = Some(rx);
                        }
                    }
                    next_poll = Instant::now() + Duration::from_millis(500);
                }
                State::Saved {
                    residue,
                    status,
                    reply,
                    next_poll,
                }
            }
            state @ (State::Unprepared(_) | State::Idle) => state,
        };
        self.focused_mut().studio.voice.state = next;
        if keep && let Err(why) = self.keep_voice_editor() {
            self.focused_mut().studio.voice.message = why;
        }
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one panel keeps capture, transcript and retry actions next to their visible state"
    )]
    pub(crate) fn voice_controls(&mut self, ui: &mut egui::Ui) {
        let handoff = self.feedback_handoff();
        let mut stop = false;
        let mut retry = false;
        let mut choose = false;
        let mut transcribe = None;
        let mut offer_model = false;
        let mut edited = false;
        let mut selected = None;
        let installs = self.lut_publisher.speech_models().installs();
        let drafts = self
            .focused()
            .studio
            .feedback
            .voices
            .iter()
            .map(|(note, kept)| {
                (
                    note.clone(),
                    kept.status.as_ref().map_or(0, |status| status.anchor.frame),
                )
            })
            .collect::<Vec<_>>();
        let can_select = !matches!(
            self.focused().studio.voice.state,
            State::Recording(_) | State::Upload { .. } | State::Unprepared(_)
        ) && self.focused().studio.voice.pending_choice.is_none();
        if drafts.len() > 1 {
            ui.add_enabled_ui(can_select, |ui| {
                egui::ComboBox::from_id_salt("spoken-note")
                    .selected_text("Open a spoken note")
                    .show_ui(ui, |ui| {
                        for (index, (note, frame)) in drafts.iter().enumerate() {
                            if ui
                                .selectable_label(
                                    self.focused().studio.voice.note.as_ref() == Some(note),
                                    format!("Spoken note {} · frame {frame}", index + 1),
                                )
                                .clicked()
                            {
                                selected = Some(note.clone());
                            }
                        }
                    });
            });
        }
        if let Some(note) = selected {
            let result = self
                .keep_voice_editor()
                .and_then(|()| self.restore_spoken_note(&note));
            if let Err(why) = result {
                self.focused_mut().studio.voice.message = why;
            }
        }
        ui.group(|ui| {
            let studio = &mut self.focused_mut().studio;
            let voice = &mut studio.voice;
            ui.label("Spoken note");
            if !voice.message.is_empty() {
                use crate::display_text::{ROW_CHARS, copyable_label, display_text};
                copyable_label(
                    ui,
                    egui::RichText::new(display_text(&[&voice.message], ROW_CHARS)).small(),
                    &voice.message,
                );
            }
            match &voice.state {
                State::Recording(_) => {
                    stop = ui.button("Stop recording").clicked();
                }
                State::Unprepared(_) => {
                    retry = ui.button("Retry upload").clicked();
                }
                State::Upload { reply, .. } => {
                    retry = ui
                        .add_enabled(reply.is_none(), egui::Button::new("Retry upload"))
                        .clicked();
                }
                State::Saved { status, .. } => {
                    ui.small(format!(
                        "Frame {} · {}",
                        status.anchor.frame, status.progress
                    ));
                    if !status.complete {
                        ui.small(
                            status
                                .capture_error
                                .as_deref()
                                .unwrap_or("Capture is incomplete; recorded audio is saved."),
                        );
                    }
                    edited = ui
                        .add_enabled(
                            voice.pending_choice.is_none(),
                            egui::TextEdit::multiline(&mut voice.text)
                                .desired_rows(2)
                                .hint_text("Edit the transcript, or type the note here."),
                        )
                        .changed();
                    voice.edited |= edited;
                    choose = ui
                        .button(if voice.pending_choice.is_some() {
                            "Retry transcript choice"
                        } else {
                            "Choose this transcript"
                        })
                        .clicked();
                    if ui.button("Transcribe saved audio").clicked() {
                        transcribe = Some(status.voice.note_id.clone());
                    }
                    // A finished download retries by itself on the next poll.
                    offer_model = status.awaiting_model
                        && studio
                            .feedback
                            .voices
                            .get(&status.voice.note_id)
                            .is_none_or(|draft| installs <= draft.model_installs_seen);
                }
                State::Idle => {
                    stop = ui
                        .add_enabled(handoff.is_none(), egui::Button::new("Record spoken note"))
                        .on_disabled_hover_text(handoff.unwrap_or_default())
                        .clicked();
                }
            }
        });
        if offer_model {
            self.speech_model_offer(ui, kinewright_media::recognizer::default_model());
        }
        if edited && let Err(why) = self.keep_voice_editor() {
            self.focused_mut().studio.voice.message = why;
        }
        if stop {
            self.voice_press();
        }
        if retry {
            self.voice_retry();
        }
        if let Some(note) = transcribe
            && let Ok(client) = self.voice_client()
        {
            let _ = client.request(HostCommand::StartTranscription { note });
        }
        if choose && let Err(why) = self.choose_spoken_transcript() {
            self.focused_mut().studio.voice.message = why;
        }
    }
    pub(crate) fn stage_saved_voice(&mut self, batch: bool) -> Result<(), String> {
        self.with_feedback(|feedback, port| feedback.refresh(&*port))??;
        let note = self
            .focused()
            .studio
            .feedback
            .saved
            .iter()
            .find(|note| note.revision.voice_ref.is_some())
            .cloned()
            .ok_or("No saved voice note in this bundle")?;
        let voice_ref = note.revision.voice_ref.as_ref().ok_or("Voice missing")?;
        let response = self
            .voice_client()?
            .request(HostCommand::VoiceStatus {
                note: voice_ref.note_id.clone(),
            })
            .map_err(|e| e.to_string())?;
        if let Some(error) = response.error {
            return Err(error.message);
        }
        let status = response.voice.ok_or("Saved voice status missing")?;
        let project = self.focused().studio.feedback.keeping.project().cloned();
        let voice = &mut self.focused_mut().studio.voice;
        voice.project = project;
        voice.text.clone_from(&status.text);
        voice.note = Some(status.voice.note_id.clone());
        voice.comment = Some(note.comment);
        voice.message = "Saved voice note · chosen transcript".into();
        voice.state = State::Saved {
            residue: None,
            status,
            reply: None,
            next_poll: Instant::now() + Duration::from_secs(60),
        };
        if batch {
            let batch = self
                .focused()
                .studio
                .feedback
                .batches
                .first()
                .cloned()
                .ok_or("No submitted batch")?;
            self.with_feedback(|feedback, port| feedback.reopen(&*port, &batch))??;
        }
        Ok(())
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one retained choice spans admission, pre-dispatch persistence, exact replay and settlement"
    )]
    fn choose_spoken_transcript(&mut self) -> Result<(), String> {
        self.keep_voice_editor()?;
        if let Some(why) = self.feedback_handoff() {
            return Err(why.into());
        }
        let client = self.voice_client()?;
        if self.focused().studio.voice.pending_choice.is_none() {
            let (note, text, comment) = {
                let voice = &self.focused().studio.voice;
                let State::Saved { status, .. } = &voice.state else {
                    return Err("Audio is not acknowledged yet".into());
                };
                (
                    status.voice.note_id.clone(),
                    voice.text.clone(),
                    voice.comment.clone().ok_or("Voice draft missing")?,
                )
            };
            let admitted = client
                .request(HostCommand::AdmitFeedbackEvidence {
                    kind: FeedbackEvidenceKind::Text,
                    bytes: text.as_bytes().to_vec(),
                })
                .map_err(|e| e.to_string())?;
            if let Some(error) = admitted.error {
                return Err(error.message);
            }
            let text_ref = admitted
                .feedback_evidence
                .ok_or("Transcript was not admitted")?;
            let issued = client
                .request(HostCommand::IssueMetadataIssuer {
                    issuer: self.focused().studio.voice.issuer.clone(),
                })
                .map_err(|e| e.to_string())?;
            if let Some(error) = issued.error {
                return Err(error.message);
            }
            let envelope = issued
                .metadata_issuer
                .ok_or("Transcript envelope missing")?
                .envelope;
            let draft_text = self
                .focused()
                .studio
                .feedback
                .drafts
                .iter()
                .find(|d| d.comment == comment)
                .ok_or("Voice draft missing")?
                .text
                .clone();
            self.focused_mut().studio.voice.pending_choice = Some(PendingChoice {
                envelope,
                note,
                text_ref,
                comment,
                text,
                draft_text,
            });
        }
        let pending = self
            .focused()
            .studio
            .voice
            .pending_choice
            .clone()
            .ok_or("Transcript choice missing")?;
        self.keep_voice_editor()?;
        let admitted = client
            .request(HostCommand::AdmitFeedbackEvidence {
                kind: FeedbackEvidenceKind::Text,
                bytes: pending.text.as_bytes().to_vec(),
            })
            .map_err(|e| e.to_string())?;
        if let Some(error) = admitted.error {
            return Err(error.message);
        }
        if admitted.feedback_evidence.as_ref() != Some(&pending.text_ref) {
            return Err("Transcript evidence changed".into());
        }
        let response = client
            .request(HostCommand::ChooseTranscript {
                envelope: pending.envelope,
                note: pending.note,
                text_ref: pending.text_ref.clone(),
            })
            .map_err(|e| e.to_string())?;
        if let Some(error) = response.error {
            if !matches!(error.code.as_str(), "unsettled" | "durability_unknown") {
                self.focused_mut().studio.voice.pending_choice = None;
                self.keep_voice_editor()?;
            }
            return Err(error.message);
        }
        let status = response
            .voice
            .ok_or("Transcript choice was not acknowledged")?;
        self.attach_voice(
            &pending.comment,
            status.voice.clone(),
            Some(pending.text_ref),
        )?;
        if let Some(draft) = self
            .focused_mut()
            .studio
            .feedback
            .draft_mut(&pending.comment)
            && draft.text == pending.draft_text
        {
            draft.text = pending.text;
        }
        let voice = &mut self.focused_mut().studio.voice;
        voice.pending_choice = None;
        voice.edited = false;
        voice.message =
            "Transcript chosen. Save the note, then select its revision for Revise cut.".into();
        let residue = match std::mem::take(&mut voice.state) {
            State::Saved { residue, .. } => residue,
            _ => None,
        };
        voice.state = State::Saved {
            residue,
            status,
            reply: None,
            next_poll: Instant::now() + Duration::from_secs(1),
        };
        self.keep_voice_editor()
    }
}

#[cfg(test)]
#[test]
fn ix1_voice_capture_message_bounds_the_kept_recording_path_before_layout() {
    use crate::app::in1_tests::{in1_harness, in1_shutdown};
    use crate::ix1_tests::{assert_locator_layout, hostile_locator};

    let (mut app, _engine) = in1_harness(kinewright_core::Document::default());
    let locator = hostile_locator();
    app.focused_mut().studio.voice.message = format!("Capture kept at {locator}. Try again.");
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let output = ctx.run_ui(egui::RawInput::default(), |ui| app.voice_controls(ui));
    assert_locator_layout(&output, 160);
    in1_shutdown(&mut app);
}

#[cfg(all(test, target_os = "linux"))]
#[path = "studio_e2e_tests.rs"]
mod e2e_tests;
#[allow(
    clippy::mixed_attributes_style,
    reason = "keep the production-source scan boundary explicit and gate Linux fixtures"
)]
#[cfg(test)]
mod tests {
    #![cfg(target_os = "linux")]
    use super::*;
    use crate::{
        app::in1_tests::{in1_harness, in1_shutdown},
        studio::tests::{fixtures, wait_frame},
    };
    use kinewright_core::{Playback, TimeCode};
    use kinewright_media::test_support::{SpeechClip, normalized_words, run_ffmpeg};
    use std::sync::Arc;

    pub(super) static VOICE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
    thread_local! {
        pub(super) static UPLOAD_GATE: std::cell::RefCell<Option<(
            std::sync::mpsc::SyncSender<()>, std::sync::mpsc::Receiver<()>
        )>> = const { std::cell::RefCell::new(None) };
    }
    pub(super) fn wait_for_upload_signal(
        receiver: &Receiver<()>,
        timeout: Duration,
    ) -> Result<(), std::sync::mpsc::RecvTimeoutError> {
        receiver.recv_timeout(timeout)
    }
    fn hosted_case(
        run: impl FnOnce(
            &mut KinewrightApp,
            &crate::studio::tests::Fixtures,
            &Arc<kinewright_media::FfmpegMediaEngine>,
        ),
    ) {
        let _serial = VOICE_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut retire = crate::studio::tests::Retire::default();
        let mut fixture = fixtures();
        let document = fixture.contexts[0].document.clone();
        let key = fixture.contexts[0].snapshot.descriptor.key.clone();
        fixture.contexts.clear();
        let (mut app, engine) = in1_harness(document);
        retire.arm(&engine);
        app.frames = engine.controls().frames();
        app.media_events = engine.controls().events();
        let mut attachment =
            crate::ja1_attachment::Ja1Attachment::new(fixture.owners.remove(0)).unwrap();
        attachment
            .launch_host(
                "fix1-voice".into(),
                kinewright_agent::writer_host::SessionRoots {
                    read: vec![fixture.root.root().into()],
                    write: vec![fixture.root.root().into()],
                },
            )
            .unwrap();
        let context = Arc::new(attachment.studio_context(&key).unwrap());
        app.focused_mut().ja1 = Some(attachment);
        app.focused_mut().install_ja1_view();
        app.install_studio_context(context).unwrap();
        app.focused_mut().studio.feedback.directory_override =
            Some(fixture.root.path("kept-feedback"));
        wait_frame(&mut app, &egui::Context::default(), &key, TimeCode::ZERO);
        app.feedback_frame();
        run(&mut app, &fixture, &engine);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app.focused_mut().ja1.as_mut().unwrap().close() {
            assert!(Instant::now() < deadline, "FIX1_CLOSE_HOST");
            std::thread::sleep(Duration::from_millis(10));
        }
        in1_shutdown(&mut app);
        drop(app);
        drop(engine);
        retire.wait();
    }
    fn quiet(fixture: &crate::studio::tests::Fixtures) -> std::path::PathBuf {
        let source = fixture.root.path("quiet.wav");
        if !source.exists() {
            run_ffmpeg(
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=16000:cl=mono",
                    "-t",
                    "0.25",
                    "-c:a",
                    "pcm_s16le",
                ],
                &source,
            );
        }
        source
    }
    pub(super) fn recorded(
        app: &mut KinewrightApp,
        fixture: &crate::studio::tests::Fixtures,
    ) -> Box<CapturedAudio> {
        let source = quiet(fixture);
        app.begin_spoken_note(crate::recording::FeedbackInput::Wav(source))
            .unwrap();
        finished(app)
    }
    /// The current recording once its worker ends, taken out of the voice.
    fn finished(app: &mut KinewrightApp) -> Box<CapturedAudio> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let State::Recording(capture) =
                std::mem::take(&mut app.focused_mut().studio.voice.state)
            else {
                panic!("recording");
            };
            match capture.finish() {
                Ok(captured) => return Box::new(captured),
                Err(capture) => app.focused_mut().studio.voice.state = State::Recording(*capture),
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub(super) fn send_capture(
        app: &mut KinewrightApp,
        captured: Box<CapturedAudio>,
        refuse: bool,
    ) {
        let client = app.voice_client().unwrap();
        let grant = client
            .request(HostCommand::IssueMetadataIssuer { issuer: None })
            .unwrap()
            .metadata_issuer
            .unwrap();
        let (mut descriptor, log) = captured
            .prepare_upload(grant.envelope, grant.root_generation)
            .unwrap();
        if refuse {
            descriptor.root_generation += 99;
        }
        app.keep_voice_capture(&captured, Some(&descriptor))
            .unwrap();
        let reply = upload(client, &captured, descriptor.clone(), log.clone(), None).unwrap();
        app.focused_mut().studio.voice.state = State::Upload {
            captured,
            upload: descriptor,
            log,
            reply: Some(reply),
        };
    }
    pub(super) fn wait_saved(app: &mut KinewrightApp) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.voice_frame();
            if matches!(app.focused().studio.voice.state, State::Saved { .. }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "FIX1_ACK {}",
                app.focused().studio.voice.message
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn wait_refused(app: &mut KinewrightApp) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.voice_frame();
            if matches!(
                app.focused().studio.voice.state,
                State::Upload { reply: None, .. }
            ) {
                return;
            }
            assert!(Instant::now() < deadline, "FIX1_REFUSAL");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn reopen(
        app: &mut KinewrightApp,
        fixture: &crate::studio::tests::Fixtures,
        engine: &Arc<kinewright_media::FfmpegMediaEngine>,
    ) {
        reopen_at(app, fixture, engine, None);
    }
    #[track_caller]
    fn poll_saved_voice(app: &mut KinewrightApp, ready: impl Fn(&KinewrightApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready(app) {
            app.voice_frame();
            let voice = &app.focused().studio.voice;
            let State::Saved { status, reply, .. } = &voice.state else {
                panic!("lost saved note: {}", voice.message);
            };
            assert!(
                Instant::now() < deadline,
                "{:?} progress={:?} awaiting_model={} pending={} message={:?}",
                status.voice.note_id,
                status.progress,
                status.awaiting_model,
                reply.is_some(),
                voice.message
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn a_spoken_note_offers_the_missing_model_and_retries_after_the_download() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        fn saved_awaiting(app: &KinewrightApp) -> bool {
            matches!(
                &app.focused().studio.voice.state,
                State::Saved { status, .. } if status.awaiting_model
            )
        }
        // A provisioned root would transcribe the tone instead of waiting for a model.
        if std::env::var_os("KINEWRIGHT_STUDIO_VOICE_MODEL_DATA_DIR").is_some() {
            return;
        }
        hosted_case(|app, fixture, engine| {
            let attempts = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&attempts);
            let models = engine.speech_models();
            models.set_test_installer(move |_, data, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(data.to_path_buf())
            });
            let tone = fixture.root.path("tone.wav");
            run_ffmpeg(
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=16000",
                    "-t",
                    "0.25",
                    "-ac",
                    "1",
                    "-c:a",
                    "pcm_s16le",
                ],
                &tone,
            );
            let record = |app: &mut KinewrightApp| {
                app.begin_spoken_note(crate::recording::FeedbackInput::Wav(tone.clone()))
                    .unwrap();
                wait_saved(app);
                poll_saved_voice(app, saved_awaiting);
                app.focused().studio.voice.note.clone().unwrap()
            };
            let earliest = record(app);
            let earlier = record(app);
            let current = record(app);

            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let output = ctx.run_ui(egui::RawInput::default(), |ui| app.voice_controls(ui));
            let painted = crate::theme::painted_text(&output).join("\n");
            assert!(
                painted.contains("Transcripts need a speech model"),
                "{painted}"
            );
            assert!(
                !painted.contains("Saving audio…") && !painted.contains("Press Stop"),
                "{painted}"
            );
            assert_eq!(attempts.load(Ordering::SeqCst), 0);
            let at = crate::ix1_tests::layout_text_position(&output, |text| {
                text.starts_with("Download (")
            });
            let _ = crate::ix1_tests::click_text(&ctx, at, egui::PointerButton::Primary, |ui| {
                app.voice_controls(ui);
            });
            // Leave the first two jobs unpolled when switching notes. The third
            // must still get a slot once either transcription has finished.
            for note in [current, earlier, earliest] {
                if app.focused().studio.voice.note.as_ref() != Some(&note) {
                    app.restore_spoken_note(&note).unwrap();
                    app.voice_frame();
                    let State::Saved {
                        reply: Some(_),
                        next_poll,
                        ..
                    } = &mut app.focused_mut().studio.voice.state
                    else {
                        panic!("expected a retry for {note:?}");
                    };
                    // Make the status poll due before this retry reply is applied.
                    *next_poll = Instant::now();
                }
                poll_saved_voice(app, |app| {
                    app.focused().studio.feedback.voices[&note].model_installs_seen == 1
                });
                assert!(
                    matches!(&app.focused().studio.voice.state,
                        State::Saved { status, reply: None, .. } if status.voice.note_id == note
                            && status.progress == "Transcribing…" && !status.awaiting_model),
                    "expected accepted retry before polling {note:?}"
                );
            }
            // The fake installer leaves this host without weights.
            poll_saved_voice(app, saved_awaiting);
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert_eq!(models.installs(), 1);
        });
    }
    /// Close this host and reopen `path`, or the project's own path.
    fn reopen_at(
        app: &mut KinewrightApp,
        fixture: &crate::studio::tests::Fixtures,
        engine: &Arc<kinewright_media::FfmpegMediaEngine>,
        path: Option<std::path::PathBuf>,
    ) {
        let mut attachment = app.focused_mut().ja1.take().unwrap();
        let path = path.unwrap_or_else(|| attachment.project_path().unwrap().clone());
        let key = app
            .focused()
            .studio
            .selection
            .as_ref()
            .unwrap()
            .snapshot
            .descriptor
            .key
            .clone();
        let document = app
            .focused()
            .studio
            .selection
            .as_ref()
            .unwrap()
            .document
            .clone();
        app.focused_mut().studio.feedback.persist().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !attachment.close() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(attachment);
        let (replacement, _) =
            crate::app::in1_tests::in1_harness_with_engine(document, Arc::clone(engine));
        let mut old = std::mem::replace(app, replacement);
        in1_shutdown(&mut old);
        drop(old);
        let owner = kinewright_project::editing_session::Ja1EditingSession::open(
            &path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap();
        let mut attachment = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
        attachment
            .launch_host(
                "fix1-voice-reopened".into(),
                kinewright_agent::writer_host::SessionRoots {
                    read: vec![fixture.root.root().into()],
                    write: vec![fixture.root.root().into()],
                },
            )
            .unwrap();
        let context = Arc::new(attachment.studio_context(&key).unwrap());
        app.frames = engine.controls().frames();
        app.media_events = engine.controls().events();
        app.focused_mut().ja1 = Some(attachment);
        app.focused_mut().install_ja1_view();
        app.install_studio_context(context).unwrap();
        app.focused_mut().studio.feedback.directory_override =
            Some(fixture.root.path("kept-feedback"));
        wait_frame(app, &egui::Context::default(), &key, TimeCode::ZERO);
        app.feedback_frame();
        app.voice_frame();
        // The restored note's status request can publish transcription metadata.
        // Finish it before the next recording snapshots an upload generation.
        let deadline = Instant::now() + Duration::from_secs(20);
        while matches!(
            app.focused().studio.voice.state,
            State::Saved { reply: Some(_), .. }
        ) {
            assert!(
                Instant::now() < deadline,
                "FIX1_REOPEN_STATUS {}",
                app.focused().studio.voice.message
            );
            std::thread::sleep(Duration::from_millis(10));
            app.voice_frame();
        }
    }
    #[test]
    fn fix1_acknowledgment_keeps_typed_text_live_and_reopened() {
        hosted_case(|app, fixture, engine| {
            let captured = recorded(app, fixture);
            let comment = app.focused().studio.voice.comment.clone().unwrap();
            send_capture(app, captured, true);
            let typed = "Keep these exact words.\nCafé, chart 42, and the title.  ";
            app.focused_mut()
                .studio
                .feedback
                .draft_mut(&comment)
                .unwrap()
                .text = typed.into();
            app.focused_mut().studio.feedback.persist().unwrap();
            wait_refused(app);
            let State::Upload {
                captured,
                upload: descriptor,
                log,
                ..
            } = std::mem::take(&mut app.focused_mut().studio.voice.state)
            else {
                panic!("upload")
            };
            assert!(captured.path.exists());
            let reply = app
                .dispatch_voice_upload(
                    app.voice_client().unwrap(),
                    &captured,
                    descriptor.clone(),
                    log.clone(),
                )
                .unwrap();
            app.focused_mut().studio.voice.state = State::Upload {
                captured,
                upload: descriptor,
                log,
                reply: Some(reply),
            };
            wait_saved(app);
            assert_eq!(
                app.focused_mut()
                    .studio
                    .feedback
                    .draft_mut(&comment)
                    .unwrap()
                    .text
                    .as_bytes(),
                typed.as_bytes(),
                "FIX1_ACK_KEEPS_TYPED_TEXT"
            );
            reopen(app, fixture, engine);
            assert_eq!(
                app.focused_mut()
                    .studio
                    .feedback
                    .draft_mut(&comment)
                    .unwrap()
                    .text
                    .as_bytes(),
                typed.as_bytes(),
                "FIX1_REOPEN_KEEPS_TYPED_TEXT"
            );
        });
    }
    #[test]
    fn fix1_transcript_edit_survives_refused_choice_and_another_note() {
        hosted_case(|app, fixture, engine| {
            let captured = recorded(app, fixture);
            send_capture(app, captured, false);
            wait_saved(app);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let corrected = "Keep my correction verbatim.\nWarm amber, not orange.  ";
            app.focused_mut().studio.voice.text = corrected.into();
            app.focused_mut().studio.voice.edited = true;
            app.keep_voice_editor().unwrap();
            let client = app.voice_client().unwrap();
            let text_ref = client
                .request(HostCommand::AdmitFeedbackEvidence {
                    kind: FeedbackEvidenceKind::Text,
                    bytes: corrected.as_bytes().to_vec(),
                })
                .unwrap()
                .feedback_evidence
                .unwrap();
            let mut envelope = client
                .request(HostCommand::IssueMetadataIssuer { issuer: None })
                .unwrap()
                .metadata_issuer
                .unwrap()
                .envelope;
            envelope.owner_epoch += 1;
            let comment = app.focused().studio.voice.comment.clone().unwrap();
            app.focused_mut().studio.voice.pending_choice = Some(PendingChoice {
                envelope,
                note: note.clone(),
                text_ref,
                comment,
                text: corrected.into(),
                draft_text: String::new(),
            });
            assert!(app.choose_spoken_transcript().is_err());
            assert!(app.focused().studio.voice.pending_choice.is_none());
            reopen(app, fixture, engine);
            assert_eq!(
                app.focused().studio.voice.text.as_bytes(),
                corrected.as_bytes(),
                "FIX1_TRANSCRIPT_REOPEN"
            );
            let second = recorded(app, fixture);
            assert_eq!(
                app.focused().studio.feedback.voices[&note].text.as_bytes(),
                corrected.as_bytes(),
                "FIX1_TRANSCRIPT_NEW_NOTE"
            );
            send_capture(app, second, false);
            wait_saved(app);
            app.focused_mut().studio.voice.text = "Choose these words for the second note.".into();
            app.choose_spoken_transcript().unwrap();
            let confirmation = app.focused().studio.voice.message.clone();
            assert!(!confirmation.is_empty());
            app.restore_spoken_note(&note).unwrap();
            assert_ne!(app.focused().studio.voice.message, confirmation);
            assert_eq!(
                app.focused().studio.voice.text.as_bytes(),
                corrected.as_bytes()
            );
        });
    }
    #[test]
    fn fix1_pending_choice_keeps_original_envelope_and_intervening_text() {
        hosted_case(|app, fixture, engine| {
            let captured = recorded(app, fixture);
            send_capture(app, captured, false);
            wait_saved(app);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let comment = app.focused().studio.voice.comment.clone().unwrap();
            let original = "Typed before choosing.  ";
            let later = "Typed after the pending choice.\nKeep these bytes.  ";
            let correction = "My precise transcript correction.";
            app.focused_mut()
                .studio
                .feedback
                .draft_mut(&comment)
                .unwrap()
                .text = original.into();
            let client = app.voice_client().unwrap();
            let text_ref = client
                .request(HostCommand::AdmitFeedbackEvidence {
                    kind: FeedbackEvidenceKind::Text,
                    bytes: correction.as_bytes().to_vec(),
                })
                .unwrap()
                .feedback_evidence
                .unwrap();
            let envelope = client
                .request(HostCommand::IssueMetadataIssuer { issuer: None })
                .unwrap()
                .metadata_issuer
                .unwrap()
                .envelope;
            let exact = serde_json::to_vec(&envelope).unwrap();
            app.focused_mut().studio.voice.text = correction.into();
            app.focused_mut().studio.voice.edited = true;
            app.focused_mut().studio.voice.pending_choice = Some(PendingChoice {
                envelope,
                note: note.clone(),
                text_ref,
                comment: comment.clone(),
                text: correction.into(),
                draft_text: original.into(),
            });
            app.keep_voice_editor().unwrap();
            let disk: serde_json::Value = serde_json::from_slice(
                &std::fs::read(fixture.root.path("kept-feedback").join(format!(
                        "{}.json",
                        app.focused()
                            .studio
                            .feedback
                            .keeping
                            .project()
                            .unwrap()
                            .as_str()
                    )))
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_vec(&disk["voices"][note.as_str()]["pending_choice"]["envelope"])
                    .unwrap(),
                serde_json::to_vec(&serde_json::from_slice::<serde_json::Value>(&exact).unwrap())
                    .unwrap(),
                "FIX1_CHOICE_KEPT_BEFORE_DISPATCH"
            );
            app.focused_mut()
                .studio
                .feedback
                .draft_mut(&comment)
                .unwrap()
                .text = later.into();
            app.choose_spoken_transcript().unwrap();
            assert_eq!(
                app.focused_mut()
                    .studio
                    .feedback
                    .draft_mut(&comment)
                    .unwrap()
                    .text
                    .as_bytes(),
                later.as_bytes(),
                "FIX1_CHOICE_KEEPS_INTERVENING_TEXT"
            );
            reopen(app, fixture, engine);
            assert_eq!(
                app.focused_mut()
                    .studio
                    .feedback
                    .draft_mut(&comment)
                    .unwrap()
                    .text
                    .as_bytes(),
                later.as_bytes()
            );
        });
    }
    #[test]
    fn fix1_uncertain_choice_reopens_original_envelope() {
        hosted_case(|app, fixture, engine| {
            let captured = recorded(app, fixture);
            send_capture(app, captured, false);
            wait_saved(app);
            let client = app.voice_client().unwrap();
            let correction = "Keep the uncertain correction exactly.  ";
            let text_ref = client
                .request(HostCommand::AdmitFeedbackEvidence {
                    kind: FeedbackEvidenceKind::Text,
                    bytes: correction.as_bytes().to_vec(),
                })
                .unwrap()
                .feedback_evidence
                .unwrap();
            let envelope = client
                .request(HostCommand::IssueMetadataIssuer { issuer: None })
                .unwrap()
                .metadata_issuer
                .unwrap()
                .envelope;
            let exact = serde_json::to_vec(&envelope).unwrap();
            app.focused_mut().studio.voice.text = correction.into();
            app.focused_mut().studio.voice.edited = true;
            app.focused_mut().studio.voice.pending_choice = Some(PendingChoice {
                envelope,
                note: app.focused().studio.voice.note.clone().unwrap(),
                text_ref,
                comment: app.focused().studio.voice.comment.clone().unwrap(),
                text: correction.into(),
                draft_text: String::new(),
            });
            assert!(app.focused_mut().ja1.as_mut().unwrap().close());
            assert!(app.choose_spoken_transcript().is_err());
            reopen(app, fixture, engine);
            assert_eq!(
                app.focused().studio.voice.text.as_bytes(),
                correction.as_bytes(),
                "FIX1_UNCERTAIN_TEXT_REOPEN"
            );
            assert_eq!(
                serde_json::to_vec(
                    &app.focused()
                        .studio
                        .voice
                        .pending_choice
                        .as_ref()
                        .unwrap()
                        .envelope
                )
                .unwrap(),
                exact,
                "FIX1_UNCERTAIN_ENVELOPE_REOPEN"
            );
        });
    }
    #[test]
    fn fix1_full_voice_drafts_refuse_before_capture() {
        hosted_case(|app, _fixture, _engine| {
            let comment = CommentId::fresh().unwrap();
            for _ in 0..128 {
                app.focused_mut().studio.feedback.voices.insert(
                    NoteId::fresh().unwrap(),
                    KeptVoice {
                        comment: comment.clone(),
                        model_installs_seen: 0,
                        capture: None,
                        upload: None,
                        status: None,
                        text: "Unfinished correction".into(),
                        edited: true,
                        pending_choice: None,
                    },
                );
            }
            let drafts = app.focused().studio.feedback.drafts.len();
            let result = app.begin_spoken_note(crate::recording::FeedbackInput::Wav(
                std::path::PathBuf::from("not-started.wav"),
            ));
            assert!(result.is_err(), "FIX1_FULL_DRAFTS_REFUSE");
            assert!(
                matches!(app.focused().studio.voice.state, State::Idle),
                "FIX1_FULL_DRAFTS_NO_CAPTURE"
            );
            assert_eq!(app.focused().studio.feedback.drafts.len(), drafts);
            assert_eq!(app.focused().studio.feedback.voices.len(), 128);
        });
    }
    #[test]
    fn fix1_pre_ack_capture_reopens_and_retries_same_bytes() {
        hosted_case(|app, fixture, engine| {
            let captured = recorded(app, fixture);
            let path = captured.path.clone();
            let bytes = std::fs::read(&path).unwrap();
            send_capture(app, captured, true);
            wait_refused(app);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let kept =
                serde_json::to_vec(&app.focused().studio.feedback.voices[&note].capture).unwrap();
            let upload = app.focused().studio.feedback.voices[&note]
                .upload
                .clone()
                .unwrap();
            reopen(app, fixture, engine);
            assert_eq!(
                serde_json::to_vec(&app.focused().studio.feedback.voices[&note].capture).unwrap(),
                kept
            );
            wait_saved(app);
            let State::Saved { status, .. } = &app.focused().studio.voice.state else {
                panic!("saved")
            };
            assert_eq!(status.voice.note_id, note);
            assert_eq!(status.voice.audio_ref, upload.audio);
            assert_eq!(status.voice.playhead_log_ref, Some(upload.log));
            assert_eq!(
                kinewright_media::sha256_bytes(&bytes),
                status.voice.audio_ref.sha256
            );
            assert!(!path.exists());
            assert_eq!(
                app.voice_client()
                    .unwrap()
                    .request(HostCommand::ListFeedback)
                    .unwrap()
                    .feedback_index
                    .unwrap()
                    .notes
                    .len(),
                1
            );
        });
    }

    /// A real capture worker held before completion: `FFmpeg` reads the note
    /// from a pipe that stays open until `release`.
    /// Read from the state itself, never through the guard under test.
    fn live(app: &KinewrightApp) -> bool {
        matches!(app.focused().studio.voice.state, State::Recording(_))
    }
    struct Held {
        release: Option<std::sync::mpsc::Sender<()>>,
        writer: Option<std::thread::JoinHandle<()>>,
    }
    impl Held {
        fn release(&mut self) {
            drop(self.release.take());
            if let Some(writer) = self.writer.take() {
                writer.join().unwrap();
            }
        }
    }
    impl Drop for Held {
        // A failed witness still lets FFmpeg reach the end of the pipe.
        fn drop(&mut self) {
            drop(self.release.take());
        }
    }
    fn held_recording(app: &mut KinewrightApp, fixture: &crate::studio::tests::Fixtures) -> Held {
        use std::io::Write as _;
        let bytes = std::fs::read(quiet(fixture)).unwrap();
        let pipe = fixture.root.path("held.wav");
        let made = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap();
        assert!(made.success(), "M1_FIFO");
        app.begin_spoken_note(crate::recording::FeedbackInput::Wav(pipe.clone()))
            .unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(&pipe).unwrap();
            let half = bytes.len() / 2;
            let _ = file.write_all(&bytes[..half]);
            let _ = held.recv();
            let _ = file.write_all(&bytes[half..]);
        });
        std::thread::sleep(Duration::from_millis(300));
        app.voice_frame();
        assert!(
            live(app),
            "M1_CAPTURE_HELD {}",
            app.focused().studio.voice.message
        );
        Held {
            release: Some(release),
            writer: Some(writer),
        }
    }
    fn settle_jobs(app: &mut KinewrightApp) {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(30);
        while app.focused().ja1_job.is_some() || app.focused().ja1_activation.is_some() {
            app.poll_background(&ctx);
            assert!(Instant::now() < deadline, "M1_JOB_DEADLINE");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// What a finished note reached the host with: the capture's bytes and its
    /// upload descriptor, read before acknowledgement cleans the capture up.
    fn finish_saved(app: &mut KinewrightApp) -> (Vec<u8>, VoiceUpload) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut sent = None;
        loop {
            app.feedback_frame();
            app.voice_frame();
            match &app.focused().studio.voice.state {
                State::Upload {
                    captured, upload, ..
                } if sent.is_none() => {
                    sent = Some((std::fs::read(&captured.path).unwrap(), upload.clone()));
                }
                State::Saved { .. } => return sent.expect("M1_UPLOAD_SEEN"),
                State::Idle => panic!("M1_CAPTURE_DROPPED {}", app.focused().studio.voice.message),
                _ => (),
            }
            assert!(
                Instant::now() < deadline,
                "M1_FINISH_DEADLINE {}",
                app.focused().studio.voice.message
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// The note is saved by A's host exactly as recorded: its `NoteId`, frame,
    /// audio and playhead log, and nothing else.
    fn assert_exact_note(
        app: &KinewrightApp,
        note: &NoteId,
        key: &kinewright_project::studio_records::SnapshotKey,
        bytes: &[u8],
        upload: &VoiceUpload,
    ) {
        let State::Saved { status, .. } = &app.focused().studio.voice.state else {
            panic!("saved")
        };
        assert_eq!(&status.voice.note_id, note, "M1_EXACT_NOTE");
        assert_eq!(&status.anchor.snapshot, key, "M1_EXACT_ANCHOR");
        assert_eq!(status.anchor.frame, 0, "M1_EXACT_FRAME");
        assert_eq!(
            status.voice.audio_ref.sha256,
            kinewright_media::sha256_bytes(bytes),
            "M1_EXACT_AUDIO"
        );
        assert_eq!(status.voice.audio_ref, upload.audio, "M1_EXACT_AUDIO_REF");
        assert_eq!(
            status.voice.playhead_log_ref.as_ref(),
            Some(&upload.log),
            "M1_EXACT_LOG"
        );
        assert!(
            app.focused().studio.feedback.voices[note].status.is_some(),
            "M1_KEPT_UNDER_A"
        );
        let notes = app
            .voice_client()
            .unwrap()
            .request(HostCommand::ListFeedback)
            .unwrap()
            .feedback_index
            .unwrap()
            .notes;
        assert_eq!(notes.len(), 1, "M1_ONE_NOTE");
    }
    fn displayed_key(app: &KinewrightApp) -> kinewright_project::studio_records::SnapshotKey {
        app.focused()
            .studio
            .selection
            .as_ref()
            .unwrap()
            .snapshot
            .descriptor
            .key
            .clone()
    }
    #[test]
    fn studio_exposure_playback_keeps_stop_available_for_a_spoken_note() {
        hosted_case(|app, fixture, _engine| {
            app.focused_mut().studio.tab = crate::studio::Tab::Notes;
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let stamp = app.playback.stamp();
            app.play_exposure_versions(kinewright_agent::writer_host::ExposureVersions {
                before: key.clone(),
                after: key.clone(),
                before_number: 1,
                after_number: 2,
                frame: 0,
            });
            assert!(app.focused().ja1_job.is_none());
            assert_eq!(app.playback.stamp(), stamp);
            assert!(live(app));
            assert_eq!(
                app.focused().studio.feedback.message.as_deref(),
                Some("Finish recording before starting A/B playback.")
            );
            held.release();
            drop(finished(app));
        });
    }
    #[test]
    fn m1_save_as_while_recording_is_refused_and_the_note_finishes_under_a() {
        hosted_case(|app, fixture, _engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let path = app.focused().ja1.as_ref().unwrap().project_path();
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            app.return_to_current_edit();
            settle_jobs(app);
            // The Save As route after its file dialog, then the menu entries
            // that would leave or replace this project.
            app.start_ja1(crate::ja1_attachment::Action::SaveAs(
                fixture.root.path("m1-b.kinewright"),
            ));
            let refused = app.status.clone();
            settle_jobs(app);
            if refused == RECORDING_REFUSAL {
                assert!(!app.save_project(true), "M1_SAVE_AS_REFUSED");
                assert_eq!(app.status, RECORDING_REFUSAL);
                let projects = app.projects.len();
                app.new_project();
                assert_eq!(app.projects.len(), projects, "M1_NEW_REFUSED");
            }
            for _ in 0..5 {
                app.feedback_frame();
                app.voice_frame();
            }
            assert!(live(app), "M1_STILL_RECORDING");
            held.release();
            let (bytes, upload) = finish_saved(app);
            assert_exact_note(app, &note, &key, &bytes, &upload);
            assert_eq!(refused, RECORDING_REFUSAL, "M1_SAVE_AS_REFUSAL_TEXT");
            assert_eq!(
                app.focused().studio.feedback.keeping.project().cloned(),
                a,
                "M1_STILL_A"
            );
            assert_eq!(app.focused().ja1.as_ref().unwrap().project_path(), path);
        });
    }
    #[test]
    fn m1_close_while_recording_is_refused_and_the_note_finishes_under_a() {
        hosted_case(|app, fixture, _engine| {
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            app.request_exit(&egui::Context::default());
            assert!(!app.exit_allowed(), "M1_CLOSE_REFUSED");
            assert!(!app.exit_waits_for_choice(), "M1_NO_DISCARD_OFFERED");
            assert_eq!(app.status, RECORDING_REFUSAL);
            assert!(app.focused().is_dirty(), "M1_RECORDING_IS_UNSAVED");
            assert!(
                app.focused()
                    .ja1_close_warning()
                    .contains(RECORDING_CLOSE_TEXT),
                "M1_CLOSE_WARNING"
            );
            assert!(
                app.focused().ja1.as_ref().unwrap().host_attached(),
                "M1_HOST_KEPT"
            );
            held.release();
            let (bytes, upload) = finish_saved(app);
            assert_exact_note(app, &note, &key, &bytes, &upload);
        });
    }
    #[test]
    fn m1_identity_change_under_a_live_capture_keeps_it_with_a() {
        hosted_case(|app, fixture, engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let a_path = app.focused().ja1.as_ref().unwrap().project_path();
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            // Past every App refusal: the attachment itself moves to B.
            app.focused_mut()
                .ja1
                .as_mut()
                .unwrap()
                .apply(crate::ja1_attachment::Action::SaveAs(
                    fixture.root.path("m1-b.kinewright"),
                ))
                .unwrap();
            app.focused_mut().install_ja1_view();
            app.feedback_frame();
            held.release();
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut kept = None;
            while app.focused().studio.feedback.keeping.project().cloned() == a {
                app.feedback_frame();
                app.voice_frame();
                if let State::Unprepared(captured) = &app.focused().studio.voice.state {
                    kept = Some((
                        std::fs::read(&captured.path).unwrap(),
                        captured.playhead_bytes().unwrap(),
                    ));
                }
                assert!(Instant::now() < deadline, "M1_REOPENS_B");
                std::thread::sleep(Duration::from_millis(10));
            }
            app.voice_frame();
            reopen_at(app, fixture, engine, a_path);
            assert_eq!(app.focused().studio.feedback.keeping.project().cloned(), a);
            assert!(
                app.focused().studio.feedback.voices[&note]
                    .capture
                    .is_some(),
                "M1_A_HOLDS_CAPTURE"
            );
            wait_saved(app);
            let State::Saved { status, .. } = &app.focused().studio.voice.state else {
                panic!("saved")
            };
            assert_eq!(status.voice.note_id, note, "M1_EXACT_NOTE");
            assert_eq!(status.anchor.snapshot, key, "M1_EXACT_ANCHOR");
            let (bytes, log) = kept.expect("M1_CAPTURE_KEPT");
            assert_eq!(
                status.voice.audio_ref.sha256,
                kinewright_media::sha256_bytes(&bytes),
                "M1_EXACT_AUDIO"
            );
            assert_eq!(
                status
                    .voice
                    .playhead_log_ref
                    .as_ref()
                    .map(|log| &log.sha256),
                Some(&kinewright_media::sha256_bytes(&log)),
                "M1_EXACT_LOG"
            );
        });
    }

    /// The kept-feedback folder refuses writes until dropped (S3 stage fix 2).
    struct ReadOnly(std::path::PathBuf);
    impl ReadOnly {
        fn new(folder: std::path::PathBuf) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
            Self(folder)
        }
    }
    impl Drop for ReadOnly {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    /// Finish a held capture while its first retention write fails, and return
    /// the exact audio and playhead log it holds.
    fn finish_unkept(
        app: &mut KinewrightApp,
        held: &mut Held,
        note: &NoteId,
    ) -> (Vec<u8>, Vec<u8>) {
        held.release();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            app.voice_frame();
            if let State::Unprepared(captured) = &app.focused().studio.voice.state {
                assert!(
                    app.focused().studio.feedback.voices[note].capture.is_none(),
                    "M2_FIRST_WRITE_FAILED"
                );
                return (
                    std::fs::read(&captured.path).unwrap(),
                    captured.playhead_bytes().unwrap(),
                );
            }
            assert!(
                !matches!(app.focused().studio.voice.state, State::Idle),
                "M2_CAPTURE_DROPPED"
            );
            assert!(Instant::now() < deadline, "M2_FINISH_DEADLINE");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// With storage back, the frame loop keeps the binding under A; Retry
    /// upload then saves exactly that audio, `NoteId`, anchor and log.
    fn retain_then_upload(
        app: &mut KinewrightApp,
        a: Option<&kinewright_project::bundle_records::ProjectId>,
        note: &NoteId,
        key: &kinewright_project::studio_records::SnapshotKey,
        (bytes, log): (Vec<u8>, Vec<u8>),
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let ctx = egui::Context::default();
        while app.focused().studio.voice.retain_at.is_some() {
            app.poll_background(&ctx);
            app.feedback_frame();
            app.voice_frame();
            assert!(
                !matches!(app.focused().studio.voice.state, State::Idle),
                "M2_CAPTURE_DROPPED {}",
                app.focused().studio.voice.message
            );
            assert!(Instant::now() < deadline, "M2_RETAIN_DEADLINE");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            app.focused().studio.feedback.keeping.project(),
            a,
            "M2_STILL_A"
        );
        assert!(
            app.focused().studio.feedback.voices[note].capture.is_some(),
            "M2_A_HOLDS_CAPTURE"
        );
        app.voice_retry();
        let State::Upload { upload, .. } = &app.focused().studio.voice.state else {
            panic!("M2_UPLOAD {}", app.focused().studio.voice.message)
        };
        let upload = upload.clone();
        assert_eq!(
            upload.log.sha256,
            kinewright_media::sha256_bytes(&log),
            "M2_EXACT_LOG"
        );
        wait_saved(app);
        assert_exact_note(app, note, key, &bytes, &upload);
    }
    #[test]
    fn m2_save_as_before_an_unkept_capture_is_kept_is_refused() {
        hosted_case(|app, fixture, _engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let storage = ReadOnly::new(fixture.root.path("kept-feedback"));
            let kept = finish_unkept(app, &mut held, &note);
            app.return_to_current_edit();
            settle_jobs(app);
            app.start_ja1(crate::ja1_attachment::Action::SaveAs(
                fixture.root.path("m2-b.kinewright"),
            ));
            let refused = app.status.clone();
            settle_jobs(app);
            if refused == UNKEPT_REFUSAL {
                assert!(!app.save_project(true), "M2_SAVE_AS_REFUSED");
                assert_eq!(app.status, UNKEPT_REFUSAL);
            }
            for _ in 0..5 {
                app.feedback_frame();
                app.voice_frame();
            }
            drop(storage);
            retain_then_upload(app, a.as_ref(), &note, &key, kept);
            assert_eq!(refused, UNKEPT_REFUSAL, "M2_SAVE_AS_REFUSAL_TEXT");
        });
    }
    #[test]
    fn m2_close_before_an_unkept_capture_is_kept_is_refused() {
        hosted_case(|app, fixture, _engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let storage = ReadOnly::new(fixture.root.path("kept-feedback"));
            let kept = finish_unkept(app, &mut held, &note);
            app.request_exit(&egui::Context::default());
            assert!(!app.exit_allowed(), "M2_CLOSE_REFUSED");
            assert!(!app.exit_waits_for_choice(), "M2_NO_DISCARD_OFFERED");
            assert_eq!(app.status, UNKEPT_REFUSAL);
            assert!(app.focused().is_dirty(), "M2_UNKEPT_IS_UNSAVED");
            assert!(
                app.focused()
                    .ja1_close_warning()
                    .contains(UNKEPT_CLOSE_TEXT),
                "M2_CLOSE_WARNING"
            );
            drop(storage);
            retain_then_upload(app, a.as_ref(), &note, &key, kept);
        });
    }

    /// S3 stage fix 3: A's last write fails as the attachment and the picture
    /// move to B, then storage comes back. Record before the next handoff must
    /// be refused, or keep its capture under B. B's host never acknowledges
    /// it, so only B's kept binding can bring the note back.
    #[test]
    fn m3_record_while_the_notes_are_handed_to_b_is_refused() {
        hosted_case(|app, fixture, engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let key = displayed_key(app);
            // A keeps a typed draft, so leaving A has a last write to make.
            app.new_feedback_note().unwrap();
            app.feedback_frame();
            let storage = ReadOnly::new(fixture.root.path("kept-feedback"));
            let attachment = app.focused_mut().ja1.as_mut().unwrap();
            attachment
                .apply(crate::ja1_attachment::Action::SaveAs(
                    fixture.root.path("m3-b.kinewright"),
                ))
                .unwrap();
            let b_path = attachment.project_path();
            let b = attachment.studio_project_id().ok();
            let context = Arc::new(attachment.studio_context(&key).unwrap());
            app.focused_mut().install_ja1_view();
            app.install_studio_context(context).unwrap();
            wait_frame(app, &egui::Context::default(), &key, TimeCode::ZERO);
            app.feedback_frame();
            assert_eq!(
                app.focused().studio.feedback.keeping.project().cloned(),
                a,
                "M3_HANDOFF_PENDING"
            );
            assert_ne!(a, b, "M3_B_IS_NEW");
            drop(storage);
            let source = quiet(fixture);
            let first = app.begin_spoken_note(crate::recording::FeedbackInput::Wav(source.clone()));
            if let Err(why) = &first {
                assert_eq!(
                    why,
                    crate::studio_feedback::HANDOFF_REFUSAL,
                    "M3_RECORD_REFUSAL_TEXT"
                );
                assert!(!app.can_record(), "M3_RECORD_DISABLED");
                assert!(
                    app.focused().studio.feedback.voices.is_empty(),
                    "M3_NOTHING_KEPT_UNDER_A"
                );
                assert_eq!(
                    app.new_feedback_note(),
                    Err(crate::studio_feedback::HANDOFF_REFUSAL.into()),
                    "M3_NEW_NOTE_REFUSED"
                );
                app.feedback_frame();
                assert_eq!(
                    app.focused().studio.feedback.keeping.project().cloned(),
                    b,
                    "M3_HANDED_TO_B"
                );
                app.voice_frame();
                app.begin_spoken_note(crate::recording::FeedbackInput::Wav(source))
                    .unwrap();
            }
            let note = app.focused().studio.voice.note.clone().unwrap();
            let shown = displayed_key(app);
            // No acknowledgment: the capture is kept the way a failed upload
            // preparation leaves it, and B's host never hears of it.
            let captured = finished(app);
            let bytes = std::fs::read(&captured.path).unwrap();
            let log = captured.playhead_bytes().unwrap();
            let _ = app.keep_voice_capture(&captured, None);
            app.focused_mut().studio.voice.state = State::Unprepared(captured);
            for _ in 0..5 {
                app.feedback_frame();
                app.voice_frame();
            }
            reopen_at(app, fixture, engine, b_path);
            assert_eq!(
                app.focused().studio.feedback.keeping.project().cloned(),
                b,
                "M3_REOPENED_B"
            );
            assert!(
                app.focused()
                    .studio
                    .feedback
                    .voices
                    .get(&note)
                    .is_some_and(|kept| kept.capture.is_some()),
                "M3_KEPT_UNDER_B"
            );
            app.voice_retry();
            let State::Upload { upload, .. } = &app.focused().studio.voice.state else {
                panic!("M3_UPLOAD {}", app.focused().studio.voice.message)
            };
            let upload = upload.clone();
            assert_eq!(
                upload.log.sha256,
                kinewright_media::sha256_bytes(&log),
                "M3_EXACT_LOG"
            );
            wait_saved(app);
            assert_exact_note(app, &note, &shown, &bytes, &upload);
        });
    }
    /// The retention retry runs in the per-frame pump, so storage that comes
    /// back is used while the Editor layout is shown (S3 stage fix 3, m1).
    #[test]
    fn m3_a_failed_retention_is_retried_outside_studio() {
        hosted_case(|app, fixture, _engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let key = displayed_key(app);
            let mut held = held_recording(app, fixture);
            let note = app.focused().studio.voice.note.clone().unwrap();
            let storage = ReadOnly::new(fixture.root.path("kept-feedback"));
            let kept = finish_unkept(app, &mut held, &note);
            app.return_to_current_edit();
            app.focused_mut().studio.mode = crate::studio::Mode::Editor;
            drop(storage);
            // Only the pump runs: the Editor layout draws no Studio frame.
            let ctx = egui::Context::default();
            let deadline = Instant::now() + Duration::from_secs(30);
            while app.focused().studio.voice.retain_at.is_some() {
                app.poll_background(&ctx);
                assert!(Instant::now() < deadline, "M3_RETRIED_OUTSIDE_STUDIO");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                app.focused().studio.feedback.voices[&note]
                    .capture
                    .is_some(),
                "M3_KEPT_OUTSIDE_STUDIO"
            );
            retain_then_upload(app, a.as_ref(), &note, &key, kept);
        });
    }

    /// The raw frame proof a captured draft keeps until it is acknowledged.
    fn captured_proof(app: &KinewrightApp, comment: &CommentId) -> Option<String> {
        let draft = app
            .focused()
            .studio
            .feedback
            .drafts
            .iter()
            .find(|draft| &draft.comment == comment)?;
        match &draft.origin {
            crate::studio_feedback::Origin::Captured { proof, .. } => Some(
                kinewright_media::sha256_bytes(&serde_json::to_vec(proof).unwrap()),
            ),
            crate::studio_feedback::Origin::Revises { .. } => None,
        }
    }
    /// Saving the note from A alone admits nothing new: its frame proof,
    /// strokes and voice are A's own.
    fn assert_saved_from_a(
        app: &mut KinewrightApp,
        comment: &CommentId,
        note: &NoteId,
        proof: &str,
        strokes: &[crate::studio_feedback::Stroke],
    ) {
        let saved = app
            .with_feedback(|feedback, port| feedback.save(port, comment))
            .unwrap();
        assert!(
            matches!(saved, crate::studio_feedback::Outcome::Saved(_)),
            "M4_SAVED_FROM_A {}",
            app.focused()
                .studio
                .feedback
                .message
                .clone()
                .unwrap_or_default()
        );
        app.with_feedback(|feedback, port| feedback.refresh(&*port))
            .unwrap()
            .unwrap();
        let revision = app
            .focused()
            .studio
            .feedback
            .saved
            .iter()
            .find(|saved| &saved.comment == comment)
            .cloned()
            .expect("M4_NOTE_LISTED");
        assert_eq!(
            revision.revision.frame_proof_ref.sha256, proof,
            "M4_EXACT_PROOF"
        );
        assert_eq!(revision.strokes, strokes, "M4_EXACT_STROKES");
        assert_eq!(
            revision.revision.voice_ref.map(|voice| voice.note_id),
            Some(note.clone()),
            "M4_EXACT_VOICE"
        );
    }
    /// S3 stage fix 4: A's successful acknowledgment is read only after Save
    /// As to B, while A's last write fails. It must wait for A's own host.
    /// Reopening A without B then saves the exact note.
    #[test]
    fn m4_a_delayed_acknowledgment_waits_for_its_own_projects_host() {
        hosted_case(|app, fixture, engine| {
            let a = app.focused().studio.feedback.keeping.project().cloned();
            let a_path = app.focused().ja1.as_ref().unwrap().project_path();
            let key = displayed_key(app);
            let captured = recorded(app, fixture);
            let note = captured.note_id().clone();
            let comment = app.focused().studio.voice.comment.clone().unwrap();
            let bytes = std::fs::read(&captured.path).unwrap();
            let log = captured.playhead_bytes().unwrap();
            let strokes = vec![vec![[0.25_f32, 0.5], [0.75, 0.5]]];
            app.focused_mut()
                .studio
                .feedback
                .draft_mut(&comment)
                .unwrap()
                .strokes
                .clone_from(&strokes);
            send_capture(app, captured, false);
            let proof = captured_proof(app, &comment).expect("M4_RAW_PROOF");
            // A's host has acknowledged; the Studio has not read the reply yet.
            let State::Upload { reply, upload, .. } = &mut app.focused_mut().studio.voice.state
            else {
                panic!("M4_UPLOAD")
            };
            let acknowledgment = reply.take().unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            let received = loop {
                if let Ok(received) = acknowledgment.try_recv() {
                    break received;
                }
                assert!(Instant::now() < deadline, "M4_ACK_DEADLINE");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(
                received
                    .result
                    .as_ref()
                    .is_ok_and(|r| r.error.is_none() && r.voice.is_some()),
                "M4_A_ACKNOWLEDGED"
            );
            let sent = upload.clone();
            let (queued, held) = std::sync::mpsc::sync_channel(1);
            queued.send(received).unwrap();
            *reply = Some(held);
            let storage = ReadOnly::new(fixture.root.path("kept-feedback"));
            let b_path = fixture.root.path("m4-b.kinewright");
            app.focused_mut()
                .ja1
                .as_mut()
                .unwrap()
                .apply(crate::ja1_attachment::Action::SaveAs(b_path.clone()))
                .unwrap();
            app.focused_mut().install_ja1_view();
            app.feedback_frame();
            let pending = app.focused().studio.feedback.keeping.project().cloned() == a;
            drop(storage);
            app.voice_frame();
            // Recorded now, checked after recovery, so a lost note fails there.
            let held = pending
                && matches!(
                    &app.focused().studio.voice.state,
                    State::Upload { captured, reply: Some(_), .. } if captured.path.exists()
                )
                && captured_proof(app, &comment).as_ref() == Some(&proof)
                && app.focused().studio.voice.unkept() == Some(UNKEPT_REFUSAL);
            app.feedback_frame();
            app.voice_frame();
            let handed = app.focused().studio.feedback.keeping.project().cloned() != a;
            reopen_at(app, fixture, engine, a_path);
            std::fs::remove_file(&b_path).unwrap();
            std::fs::remove_dir_all(b_path.with_extension("kinewright-assets")).unwrap();
            wait_saved(app);
            assert_exact_note(app, &note, &key, &bytes, &sent);
            assert_eq!(
                sent.log.sha256,
                kinewright_media::sha256_bytes(&log),
                "M4_EXACT_LOG"
            );
            assert_saved_from_a(app, &comment, &note, &proof, &strokes);
            assert!(pending, "M4_HANDOFF_PENDING");
            assert!(held, "M4_ACK_HELD");
            assert!(handed, "M4_HANDED_TO_B");
        });
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one real-model witness retains the complete capture, publication, edit, batch and cleanup chain"
    )]
    fn c9_studio_real_spoken_note_edit_and_batch() {
        let _serial = VOICE_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(model_data) = std::env::var_os("KINEWRIGHT_STUDIO_VOICE_MODEL_DATA_DIR") else {
            assert!(
                std::env::var_os("KINEWRIGHT_C9_CONTROL_REQUIRED").is_none(),
                "C9_REAL_MODEL_REQUIRED"
            );
            eprintln!(
                "NOT RUN c9_studio_real_spoken_note_edit_and_batch: set KINEWRIGHT_STUDIO_VOICE_MODEL_DATA_DIR to an isolated provisioned root"
            );
            return;
        };
        let spec = kinewright_media::recognizer::default_model();
        let model = std::path::PathBuf::from(model_data)
            .join("models")
            .join(spec.id)
            .join(spec.files[0].name);
        if kinewright_media::sha256_file(&model).ok().as_deref() != Some(spec.files[0].sha256) {
            assert!(
                std::env::var_os("KINEWRIGHT_C9_CONTROL_REQUIRED").is_none(),
                "C9_REAL_MODEL_REQUIRED"
            );
            eprintln!(
                "NOT RUN c9_studio_real_spoken_note_edit_and_batch: pinned {} is not installed",
                spec.name
            );
            return;
        }
        let mut retire = crate::studio::tests::Retire::default();
        let mut fixture = fixtures();
        let context = Arc::clone(&fixture.contexts[0]);
        let key = context.snapshot.descriptor.key.clone();
        let (mut app, engine) = in1_harness(context.document.clone());
        retire.arm(&engine);
        app.frames = engine.controls().frames();
        app.media_events = engine.controls().events();
        drop(context);
        fixture.contexts.clear();
        let mut attachment =
            crate::ja1_attachment::Ja1Attachment::new(fixture.owners.remove(0)).unwrap();
        attachment
            .launch_host(
                "c8-studio-control".into(),
                kinewright_agent::writer_host::SessionRoots {
                    read: vec![fixture.root.root().into()],
                    write: vec![fixture.root.root().into()],
                },
            )
            .unwrap();
        let fresh_context = attachment.studio_context(&key);
        eprintln!(
            "C8_HOST_READER_RESULT {:?}",
            fresh_context
                .as_ref()
                .map(|_| "context")
                .map_err(ToString::to_string)
        );
        let context = Arc::new(fresh_context.expect("C8_AUTHENTICATED_HOST_SNAPSHOT_READ_PORT"));
        app.focused_mut().ja1 = Some(attachment);
        app.focused_mut().install_ja1_view();
        app.install_studio_context(context).unwrap();
        let ctx = egui::Context::default();
        wait_frame(&mut app, &ctx, &key, TimeCode::ZERO);
        app.feedback_frame();
        let speech = SpeechClip::plain(
            "c8-studio-note",
            "Please make this chart warmer.",
            "KINEWRIGHT_C8_CONTROL_AUDIO",
        );
        let wav = fixture.root.path("spoken.wav");
        run_ffmpeg(
            &[
                "-i",
                speech.mp4.to_str().unwrap(),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
            ],
            &wav,
        );
        app.begin_spoken_note(crate::recording::FeedbackInput::Wav(wav))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(240);
        let mut capture_path = None;
        eprintln!("C9_G11_MODEL_SHA256 {}", spec.files[0].sha256);
        loop {
            app.voice_frame();
            if let State::Upload { captured, .. } = &app.focused().studio.voice.state {
                capture_path = Some(captured.path.clone());
            }
            if let State::Saved { status, .. } = &app.focused().studio.voice.state {
                if !status.text.is_empty() {
                    assert_eq!(status.anchor.snapshot, key, "C8_STUDIO_PINNED_VERSION");
                    assert_eq!(status.anchor.frame, 0, "C8_STUDIO_PINNED_FRAME");
                    assert!(
                        normalized_words(&status.text)
                            .iter()
                            .any(|word| word == "warmer"),
                        "C8_REAL_ASR_TEXT {}",
                        status.text
                    );
                    eprintln!("C8_REAL_ASR_TEXT {}", status.text);
                    break;
                }
                assert!(
                    !status.progress.contains("not installed"),
                    "C8_REAL_MODEL_REQUIRED {}",
                    status.progress
                );
            }
            assert!(
                Instant::now() < deadline,
                "C8_STUDIO_DEADLINE {}",
                app.focused().studio.voice.message
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let voice = &mut app.focused_mut().studio.voice;
        voice.text = "Make this chart warmer and keep the title.".into();
        voice.edited = true;
        app.choose_spoken_transcript().unwrap();
        let comment = app.focused().studio.voice.comment.clone().unwrap();
        let outcome = app
            .with_feedback(|feedback, port| feedback.save(port, &comment))
            .unwrap();
        assert!(
            matches!(outcome, crate::studio_feedback::Outcome::Saved(_)),
            "C8_STUDIO_SAVE {outcome:?}"
        );
        let reference = app
            .focused()
            .studio
            .feedback
            .saved
            .iter()
            .find(|n| n.revision.comment_id == comment)
            .unwrap()
            .reference
            .clone();
        app.with_feedback(|feedback, port| {
            feedback.toggle(&reference);
            feedback.submit(port)
        })
        .unwrap();
        let client = app.voice_client().unwrap();
        let index = client
            .request(HostCommand::ListFeedback)
            .unwrap()
            .feedback_index
            .unwrap();
        assert_eq!(index.batches.len(), 1, "C8_STUDIO_BATCH");
        let batch = index.batches.keys().next().unwrap().clone();
        let read = client
            .request(HostCommand::ReadSubmittedBatch { batch })
            .unwrap();
        let revision = &read.submitted_revisions[0];
        assert!(revision.voice_ref.is_some(), "C8_STUDIO_BATCH_VOICE");
        assert!(
            revision.transcript_revision.is_some(),
            "C8_STUDIO_BATCH_TRANSCRIPT"
        );
        assert_eq!(revision.anchor.snapshot, key);
        let State::Saved {
            residue, status, ..
        } = &app.focused().studio.voice.state
        else {
            panic!("saved voice")
        };
        assert!(residue.is_none(), "C8_CAPTURE_FILES_CLEANED");
        let capture_path = capture_path.expect("capture traversed the upload state");
        assert!(
            !capture_path.exists() && !capture_path.with_extension("log").exists(),
            "C9_ACKNOWLEDGED_CAPTURE_FILES_DELETED"
        );
        eprintln!(
            "C8_STUDIO_VOICE {:?}, batch {:?}",
            status.voice.note_id,
            index.batches.keys().next()
        );
        let source = app.focused().ja1.as_ref().unwrap().project_path().unwrap();
        assert!(
            app.focused_mut().ja1.as_mut().unwrap().close(),
            "C9_CONTROL_CLOSE_REAPS_HOST"
        );
        in1_shutdown(&mut app);
        drop(app);
        drop(engine);
        retire.wait();
        if let Some(export) = std::env::var_os("KINEWRIGHT_C9_CONTROL_EXPORT") {
            let export = std::path::PathBuf::from(export);
            std::fs::create_dir(&export).unwrap();
            let destination = export.join(source.file_name().unwrap());
            std::fs::copy(&source, &destination).unwrap();
            copy_control_objects(
                &source.with_extension("kinewright-assets"),
                &destination.with_extension("kinewright-assets"),
            );
            eprintln!("C9_CONTROL_BUNDLE {}", destination.display());
        }
    }
    fn copy_control_objects(source: &std::path::Path, destination: &std::path::Path) {
        std::fs::create_dir(destination).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let to = destination.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_control_objects(&entry.path(), &to);
            } else if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), to).unwrap();
            } else {
                panic!("control bundle has a non-regular object");
            }
        }
    }
    include!("studio_voice_te13_fix5_tests.rs");
}
