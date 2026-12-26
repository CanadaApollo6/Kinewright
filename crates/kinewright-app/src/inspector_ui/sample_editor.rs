//! The Inspector edits one recording even when its linked picture is selected.
mod controls;
mod waveform;

use std::sync::{Arc, Weak};

use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui;
use kinewright_core::{
    AUDIO_EDIT_RATE, AgentCancel, Analysis, AudioEdit, Clip, ClipId, Command, CommandToken,
    CompositeId, Document, Event, ExportCancellation, IncidentSubject, LegacyMediaGrant,
    MediaAsset, MediaSourceFingerprint, Operation, TimelineRevision, TrackKind, frame_to_samples,
};
use kinewright_media::{SessionMedia, owned_io::PlaybackInputs};

use crate::{
    app::KinewrightApp,
    media_workflow::source_display_state,
    project::ProjectSession,
    recording::Recorder,
    selection::Selection,
    studio::Mode,
    theme::{color, space},
};
use controls::{Action, Panel};
use waveform::Waveform;

#[derive(Default)]
pub(crate) struct SampleEditor {
    view: Option<View>,
    measured: Option<Measurement>,
}

#[derive(Clone)]
struct Measurement {
    identity: MediaSourceFingerprint,
    stream: u32,
    frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Target {
    session: u64,
    timeline: CompositeId,
    selected: ClipId,
    recording: ClipId,
}

struct View {
    target: Target,
    revision: TimelineRevision,
    document: Weak<Document>,
    grant: Option<LegacyMediaGrant>,
    inputs: Option<Weak<PlaybackInputs>>,
    drawn: u64,
    state: State,
    error: Option<String>,
    sent: Option<CommandToken>,
}

enum State {
    Frames(Option<Job<Measurement>>),
    Samples(Box<Panel>, Waveform),
}

struct Job<T> {
    cancel: AgentCancel,
    reply: Receiver<Result<T, String>>,
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl<T: Send + 'static> Job<T> {
    fn start(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        read: impl FnOnce(&SessionMedia, &ExportCancellation) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let media = app
            .focused()
            .media()
            .dialogue
            .ok_or("Recording unavailable.")?;
        let (tx, reply) = crossbeam_channel::bounded(1);
        let cancel = AgentCancel::default();
        let signal = cancel.clone();
        let ctx = ctx.clone();
        app.spawn_media_worker("kinewright-sample-editor", move || {
            let result = signal.scope(|| read(&media, &ExportCancellation::for_agent_request()));
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        })
        .map_err(|e| e.to_string())?;
        Ok(Self { cancel, reply })
    }

    fn poll(&self) -> Option<Result<T, String>> {
        match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err("Recording reader stopped.".into())),
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl View {
    fn current(&self, project: &ProjectSession) -> bool {
        self.revision == project.revision
            && self.document.ptr_eq(&Arc::downgrade(project.view()))
            && self.grant == project.legacy_media()
            && match (&self.inputs, &project.studio.manual_inputs) {
                (None, None) => true,
                (Some(old), Some(new)) => old.ptr_eq(&Arc::downgrade(new)),
                _ => false,
            }
    }

    fn open(
        project: &ProjectSession,
        target: Target,
        clip: &Clip,
        previous: Option<&Self>,
    ) -> Self {
        let state = if let Some(audio) = clip.sample_audio() {
            let end = audio.at + (audio.source.end - audio.source.start);
            let playhead = frame_to_samples(project.position, AUDIO_EDIT_RATE, project.view().fps);
            let mut cursor = if (audio.at..end).contains(&playhead) {
                playhead
            } else {
                audio.at
            };
            let mut waveform = Waveform::default();
            if let Some(Self {
                state: State::Samples(panel, wave),
                ..
            }) = previous
            {
                cursor = panel.position(audio).unwrap_or(cursor);
                waveform.zoom = wave.zoom;
            }
            State::Samples(Box::new(Panel::new(clip, audio, cursor)), waveform)
        } else {
            State::Frames(None)
        };
        Self {
            target,
            revision: project.revision,
            document: Arc::downgrade(project.view()),
            grant: project.legacy_media(),
            inputs: project.studio.manual_inputs.as_ref().map(Arc::downgrade),
            drawn: 0,
            state,
            error: None,
            sent: None,
        }
    }
}

impl SampleEditor {
    pub(crate) fn observe_reply(
        &mut self,
        session: u64,
        reply: &kinewright_project::operation_actor::Notification,
    ) {
        let Some(view) = self.view.as_mut().filter(|v| v.target.session == session) else {
            return;
        };
        let Some(sent) = view.sent else { return };
        let (token, error) = match reply {
            Ok(Event::OpRejected { token, error, .. }) => {
                let message = match error {
                    kinewright_core::OpError::InvalidSampleAudio { reason, .. } => {
                        (*reason).to_owned()
                    }
                    kinewright_core::OpError::TimeOverflow => "Invalid sample range.".to_owned(),
                    other => other.to_string(),
                };
                (*token, Some(message))
            }
            Ok(Event::MutationRefused { token, reason }) => (*token, Some(reason.to_string())),
            Ok(Event::RevisionConflict { token, .. }) => {
                (*token, Some("Timeline changed. Retry the edit.".into()))
            }
            Ok(Event::DocumentChanged { token, .. }) => (*token, None),
            Err(refusal) => (refusal.token, Some(refusal.to_string())),
            _ => return,
        };
        if token == Some(sent) {
            view.sent = None;
            view.error = error;
        }
    }

    pub(crate) fn finish_frame(&mut self, ctx: &egui::Context) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.drawn != ctx.cumulative_pass_nr())
        {
            self.view = None;
        }
    }

    pub(crate) fn close(&mut self) {
        self.view = None;
    }
}

fn measure(
    media: &SessionMedia,
    asset: &MediaAsset,
    cancel: &ExportCancellation,
    cached: Option<Measurement>,
) -> Result<Measurement, String> {
    if !asset.source_fingerprint.is_verified() {
        return Err("Relink this recording to verify its source.".into());
    }
    if let Some(known) = cached.filter(|m| m.identity == asset.source_fingerprint)
        && media
            .dialogue_audio_stream(asset)
            .map_err(|e| e.to_string())?
            == known.stream
        && source_display_state(Some(&media.media_availability(asset)))
            .allows_verified_source_access()
        && !cancel.is_cancelled()
    {
        return Ok(known);
    }
    let (stream, frames) = media
        .measure_recording(asset, cancel)
        .map_err(|e| e.to_string())?;
    Ok(Measurement {
        identity: asset.source_fingerprint.clone(),
        stream,
        frames,
    })
}

impl KinewrightApp {
    fn sample_block(
        &mut self,
        ctx: &egui::Context,
        asset: &MediaAsset,
        view: &View,
    ) -> Option<String> {
        if self.playing
            || self.pending_resume.is_some()
            || self.comparison.is_some()
            || !matches!(self.recording, Recorder::Idle)
        {
            return Some("Pause playback or recording to edit samples.".into());
        }
        if self.focused().studio.mode != Mode::Editor {
            return Some("Open the current timeline to edit samples.".into());
        }
        if let Some(reason) = self.manual_edit_refusal() {
            return Some(reason);
        }
        let access = if let Some(grant) = &view.grant {
            grant.check().err().map(|error| error.to_string())
        } else if let Some(inputs) = &self.focused().studio.manual_inputs {
            inputs
                .check_read_authority()
                .err()
                .map(|error| error.to_string())
        } else {
            Some("Recording unavailable.".into())
        };
        if access.is_some() || matches!(view.state, State::Frames(_)) {
            return access;
        }
        let observation = self.source_media_status_for_asset(asset);
        if let Some(delay) = observation.refresh_after {
            ctx.request_repaint_after(delay);
        }
        let state = source_display_state(observation.status.as_ref());
        (!state.allows_verified_source_access()).then(|| state.label().into())
    }

    fn conversion(
        &mut self,
        ui: &mut egui::Ui,
        measurement: &mut Option<Job<Measurement>>,
        asset: &MediaAsset,
    ) -> Result<Option<Action>, String> {
        if let Some(job) = measurement {
            let cancel = ui
                .horizontal(|ui| {
                    ui.spinner();
                    ui.label("Measuring…");
                    ui.button("Cancel").clicked()
                })
                .inner;
            if cancel {
                *measurement = None;
            } else if let Some(reply) = job.poll() {
                *measurement = None;
                let measured = reply?;
                let decoded_frames = measured.frames;
                self.sample_editor.measured = Some(measured);
                return Ok(Some(Action::Edit(AudioEdit::Convert { decoded_frames })));
            }
        } else if ui.button("Edit in samples").clicked() {
            let asset = asset.clone();
            let cached = self.sample_editor.measured.clone();
            *measurement = Some(Job::start(self, ui.ctx(), move |media, cancel| {
                measure(media, &asset, cancel, cached)
            })?);
        }
        Ok(None)
    }

    fn submit_sample_edit(&mut self, view: &mut View, action: Action) {
        let clip = view.target.recording;
        let operation = match action {
            Action::Edit(edit) => Operation::EditSampleAudio { clip, edit },
            Action::Gain(db) => super::clip_audio_operation(clip, db, 0, 0),
            _ => unreachable!(),
        };
        let token = self.next_command_token();
        let command = Command::DoIfRevision {
            expected: view.revision,
            operation,
            token: Some(token),
        };
        match self
            .focused_mut()
            .send_manual_to(view.target.timeline, command, None)
        {
            Ok(()) => view.sent = Some(token),
            Err(e) => self.note_manual_send_error(
                e,
                IncidentSubject::Clip(clip),
                "Could not edit the recording.",
            ),
        }
    }

    pub(super) fn sample_controls(&mut self, ui: &mut egui::Ui, selected: ClipId, clip: &Clip) {
        let project = self.focused();
        let document = Arc::clone(project.view());
        let Some((track, index)) = document
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
            .find_map(|t| t.clips.iter().position(|c| c.id == clip.id).map(|i| (t, i)))
        else {
            return;
        };
        if !document.clip_plays_media(clip) {
            return;
        }
        let Some(asset) = document.asset(clip.asset) else {
            return;
        };
        let target = Target {
            session: project.id,
            timeline: project.open_timeline(),
            selected,
            recording: clip.id,
        };
        let previous = self
            .sample_editor
            .view
            .take()
            .filter(|view| view.target == target);
        let project = self.focused();
        let mut view = match previous {
            Some(view) if view.current(project) => view,
            old => View::open(project, target, clip, old.as_ref()),
        };
        view.drawn = ui.ctx().cumulative_pass_nr();
        let reason = self.sample_block(ui.ctx(), asset, &view);
        let looping = self.edit_loop.is_some();
        let blocked = reason.is_some() || looping || view.sent.is_some();
        let action = ui
            .push_id(("sample", target, view.revision), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::ONE, space::HALF);
                match (&mut view.state, clip.sample_audio()) {
                    (State::Frames(job), None) => {
                        if blocked {
                            *job = None;
                        }
                        ui.add_enabled_ui(!blocked, |ui| self.conversion(ui, job, asset))
                            .inner
                    }
                    (State::Samples(panel, wave), Some(audio)) => {
                        let header = panel.header(ui, track, index, audio, looping, blocked);
                        let edit = ui
                            .add_enabled_ui(!blocked, |ui| {
                                wave.show(self, ui, clip, audio, panel, reason.is_some());
                                let cut = panel.cuts(ui, track, index, audio);
                                let shape = panel.shape(ui, audio);
                                cut.or(shape)
                            })
                            .inner;
                        header.or(edit).transpose().map_err(String::from)
                    }
                    _ => unreachable!("the editor belongs to this document"),
                }
            })
            .inner;
        match action {
            Ok(Some(Action::Select(id))) => {
                let project = self.focused_mut();
                project.set_selection(Selection::one(id));
                project.selected_marker = None;
                ui.ctx().request_repaint();
                return;
            }
            Ok(Some(Action::Loop(at))) => self.toggle_sample_loop(clip.id, at),
            Ok(Some(action)) if !blocked => {
                view.error = None;
                self.submit_sample_edit(&mut view, action);
            }
            Err(e) => view.error = Some(e),
            _ => {}
        }
        if let Some(reason) = reason.as_ref().or(view.error.as_ref()) {
            ui.colored_label(color::STATUS_DANGER, reason);
        }
        if clip.sample_audio().is_some() {
            ui.separator();
        }
        self.sample_editor.view = Some(view);
    }
}
