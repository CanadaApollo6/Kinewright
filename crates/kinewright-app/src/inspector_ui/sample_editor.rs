//! The Inspector edits one recording even when its linked picture is selected.
mod controls;
mod spectrum;
mod voice;
mod waveform;

use std::sync::{Arc, Weak};

use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui;
use kinewright_core::{
    AUDIO_EDIT_RATE, AgentCancel, Analysis, AudioEdit, Clip, ClipId, Command, CommandToken,
    CompositeId, Document, Event, ExportCancellation, IncidentSubject, LegacyMediaGrant,
    MediaAsset, MediaSourceFingerprint, Operation, SampleAudio, TimelineRevision, Track, TrackKind,
    frame_to_samples,
};
use kinewright_media::{SessionMedia, owned_io::PlaybackInputs};

use crate::{
    app::KinewrightApp,
    media_workflow::{SourceDisplayState, source_display_state},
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
    #[cfg(test)]
    pub(super) voice_model: Option<std::path::PathBuf>,
    #[cfg(test)]
    pub(super) voice_render: Option<voice::Render>,
    #[cfg(test)]
    pub(super) after_voice_probe: Option<fn(&std::path::Path)>,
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
    review_generation: u64,
    revision: TimelineRevision,
    document: Weak<Document>,
    grant: Option<LegacyMediaGrant>,
    inputs: Option<Weak<PlaybackInputs>>,
    drawn: u64,
    state: State,
    spectrum: spectrum::Section,
    voice: voice::Section,
    error: Option<String>,
    dispatch: Dispatch,
}

enum Dispatch {
    Idle,
    Checking {
        job: Job<Action>,
        recheck_studio: bool,
    },
    Sent(CommandToken),
    Take(Vec<Operation>),
    StudioTake,
    Toggled {
        revision: TimelineRevision,
        document: Weak<Document>,
    },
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
            .session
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

    fn verify(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        asset: &MediaAsset,
        value: T,
    ) -> Result<Self, String> {
        let asset = asset.clone();
        Self::start(app, ctx, move |media, cancel| {
            media
                .verify_sample_source(&asset, cancel)
                .map_err(|e| e.to_string())?;
            Ok(value)
        })
    }

    fn poll(&self, app: &mut KinewrightApp, asset: &MediaAsset) -> Option<Result<T, String>> {
        let result = match self.reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("Recording reader stopped.".into()),
            Err(TryRecvError::Empty) => return None,
        };
        if result.is_err() && app.focused().legacy_media().is_some() {
            let _ = app.force_source_edit_media_revalidation(asset);
        }
        Some(result)
    }
}

fn cancel_requested(ui: &mut egui::Ui, label: &str) -> bool {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(label);
        ui.button("Cancel").clicked()
    })
    .inner
}

impl View {
    fn show_status(&self, ui: &mut egui::Ui, reason: Option<&String>, refreshing: bool) {
        if let Some(reason) = reason.or(self.error.as_ref()) {
            ui.colored_label(color::STATUS_DANGER, reason);
        } else if refreshing
            && matches!(self.dispatch, Dispatch::Idle)
            && !matches!(self.state, State::Frames(Some(_)))
        {
            ui.label(SourceDisplayState::Checking.label());
        }
    }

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

    fn accepted_toggle(&self, op: &Operation, next: &Document) -> bool {
        let Some(previous) = self.document.upgrade() else {
            return false;
        };
        let Some(clip) = previous.clip(self.target.recording) else {
            return false;
        };
        let Some(saved) = clip.sample_audio().and_then(SampleAudio::spectral_repair) else {
            return false;
        };
        previous.asset(clip.asset) == next.asset(clip.asset)
            && op.timeline(next.timeline_id()) == self.target.timeline
            && op.edit()
                == &Operation::EditSampleAudio {
                    clip: clip.id,
                    edit: spectrum::toggle(saved),
                }
    }

    fn open(
        project: &ProjectSession,
        target: Target,
        review_generation: u64,
        clip: &Clip,
        mut previous: Option<Self>,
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
            }) = previous.as_ref()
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
            review_generation,
            revision: project.revision,
            document: Arc::downgrade(project.view()),
            grant: project.legacy_media(),
            inputs: project.studio.manual_inputs.as_ref().map(Arc::downgrade),
            drawn: 0,
            state,
            spectrum: previous
                .as_mut()
                .map(|view| {
                    let keep_draft = matches!(&view.dispatch,
                        Dispatch::Toggled { revision, document }
                            if *revision == project.revision
                                && document.ptr_eq(&Arc::downgrade(&project.document))
                    );
                    view.spectrum.reopen(keep_draft)
                })
                .unwrap_or_default(),
            voice: previous.map(|view| view.voice.reopen()).unwrap_or_default(),
            error: None,
            dispatch: Dispatch::Idle,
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
        let Dispatch::Sent(sent) = view.dispatch else {
            view.observe_take(reply);
            return;
        };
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
            Ok(Event::DocumentChanged {
                token,
                doc,
                revision,
                last_op: Some(op),
                ..
            }) if *token == Some(sent) && view.accepted_toggle(op, doc) => {
                view.dispatch = Dispatch::Toggled {
                    revision: *revision,
                    document: Arc::downgrade(doc),
                };
                return;
            }
            Ok(Event::DocumentChanged { token, .. }) => (*token, None),
            Err(refusal) => (refusal.token, Some(refusal.to_string())),
            _ => return,
        };
        if token == Some(sent) {
            view.dispatch = Dispatch::Idle;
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
    if let Some(known) = cached.filter(|m| m.identity == asset.source_fingerprint) {
        media
            .verify_sample_source(asset, cancel)
            .map_err(|e| e.to_string())?;
        if media
            .dialogue_audio_stream(asset)
            .map_err(|e| e.to_string())?
            == known.stream
        {
            return Ok(known);
        }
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

fn recording<'a>(
    document: &'a Document,
    clip: &Clip,
) -> Option<(&'a Track, usize, &'a MediaAsset)> {
    if !document.clip_plays_media(clip) {
        return None;
    }
    let (track, index) = document
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .find_map(|t| t.clips.iter().position(|c| c.id == clip.id).map(|i| (t, i)))?;
    Some((track, index, document.asset(clip.asset)?))
}

impl KinewrightApp {
    fn sample_access(
        &mut self,
        ctx: &egui::Context,
        asset: &MediaAsset,
        view: &View,
    ) -> Result<SourceDisplayState, String> {
        if self.playing
            || self.pending_resume.is_some()
            || self.comparison.is_some()
            || !matches!(self.recording, Recorder::Idle)
        {
            return Err("Pause playback or recording to edit samples.".into());
        }
        if self.focused().studio.mode != Mode::Editor {
            return Err("Open the current timeline to edit samples.".into());
        }
        if let Some(reason) = self.manual_edit_refusal() {
            return Err(reason);
        }
        let access = if let Some(grant) = &view.grant {
            grant.check().err().map(|error| error.to_string())
        } else if let Some(inputs) = &self.focused().studio.manual_inputs {
            inputs
                .check_local_grant()
                .err()
                .map(|error| error.to_string())
        } else {
            Some("Recording unavailable.".into())
        };
        if let Some(error) = access {
            return Err(error);
        }
        let observation = self.source_media_status_for_asset(asset);
        if let Some(delay) = observation.refresh_after {
            ctx.request_repaint_after(delay);
        }
        Ok(source_display_state(observation.status.as_ref()))
    }

    fn conversion(
        &mut self,
        ui: &mut egui::Ui,
        measurement: &mut Option<Job<Measurement>>,
        asset: &MediaAsset,
    ) -> Result<Option<Action>, String> {
        if let Some(job) = measurement {
            if cancel_requested(ui, "Measuring…") {
                *measurement = None;
            } else if let Some(reply) = job.poll(self, asset) {
                *measurement = None;
                return reply.map(Action::Convert).map(Some);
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

    fn check_sample_edit(
        &mut self,
        ctx: &egui::Context,
        view: &mut View,
        asset: &MediaAsset,
        action: Action,
    ) {
        view.error = None;
        match Job::verify(self, ctx, asset, action) {
            Ok(job) => {
                view.dispatch = Dispatch::Checking {
                    job,
                    recheck_studio: false,
                }
            }
            Err(error) => view.error = Some(error),
        }
    }

    fn poll_sample_edit(
        &mut self,
        ui: &mut egui::Ui,
        view: &mut View,
        asset: &MediaAsset,
        blocked: bool,
        refreshing: bool,
    ) {
        let Dispatch::Checking {
            job,
            recheck_studio,
        } = &mut view.dispatch
        else {
            return;
        };
        if blocked || cancel_requested(ui, "Checking source…") {
            view.dispatch = Dispatch::Idle;
            return;
        }
        if refreshing {
            // A local refresh rehashes the recording. Studio availability only
            // checks the document, so renew the descriptor check after the wait.
            *recheck_studio = view.inputs.is_some();
            return;
        }
        if let Some(result) = job.poll(self, asset) {
            let recheck = *recheck_studio;
            view.dispatch = Dispatch::Idle;
            match result {
                Ok(action) if recheck => self.check_sample_edit(ui.ctx(), view, asset, action),
                Ok(action) => self.submit_sample_edit(view, action),
                Err(error) => view.error = Some(error),
            }
        }
    }

    fn submit_sample_edit(&mut self, view: &mut View, action: Action) {
        let clip = view.target.recording;
        let operation = match action {
            Action::Convert(measured) => {
                let decoded_frames = measured.frames;
                self.sample_editor.measured = Some(measured);
                Operation::EditSampleAudio {
                    clip,
                    edit: AudioEdit::Convert { decoded_frames },
                }
            }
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
            Ok(()) => view.dispatch = Dispatch::Sent(token),
            Err(e) => self.note_manual_send_error(
                e,
                IncidentSubject::Clip(clip),
                "Could not edit the recording.",
            ),
        }
    }

    fn sample_view(&mut self, selected: ClipId, clip: &Clip) -> View {
        let project = self.focused();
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
        let generation = self.branch_review_generation;
        match previous {
            Some(mut view) if view.current(project) => {
                if view.review_generation != generation {
                    view.review_generation = generation;
                    view.spectrum.discard_read();
                    view.voice.discard();
                    if matches!(view.dispatch, Dispatch::Checking { .. }) {
                        view.dispatch = Dispatch::Idle;
                    }
                    match &mut view.state {
                        State::Frames(job) => *job = None,
                        State::Samples(_, wave) => wave.discard_read(),
                    }
                }
                view
            }
            old => View::open(project, target, generation, clip, old),
        }
    }

    pub(super) fn sample_controls(&mut self, ui: &mut egui::Ui, selected: ClipId, clip: &Clip) {
        let project = self.focused();
        let document = Arc::clone(project.view());
        let Some((track, index, asset)) = recording(&document, clip) else {
            return;
        };
        let mut view = self.sample_view(selected, clip);
        view.drawn = ui.ctx().cumulative_pass_nr();
        let access = self.sample_access(ui.ctx(), asset, &view);
        let status = access.as_ref().ok().copied();
        let refreshing = status == Some(SourceDisplayState::Checking);
        let reason = match access {
            Ok(SourceDisplayState::OnlineVerified | SourceDisplayState::Checking) => None,
            Ok(SourceDisplayState::Changed) => Some("The recording has changed.".into()),
            Ok(state) => Some(state.label().into()),
            Err(reason) => Some(reason),
        };
        let looping = self.edit_loop.is_some();
        let unavailable = reason.is_some() || looping;
        let blocked = unavailable || refreshing || !matches!(view.dispatch, Dispatch::Idle);
        let action = ui
            .push_id(("sample", view.target, view.revision), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::ONE, space::HALF);
                match (&mut view.state, clip.sample_audio()) {
                    (State::Frames(_), None)
                        if matches!(view.dispatch, Dispatch::Checking { .. }) =>
                    {
                        Ok(None)
                    }
                    (State::Frames(job @ Some(_)), None) if refreshing && !looping => {
                        if cancel_requested(ui, "Measuring…") {
                            *job = None;
                        }
                        Ok(None)
                    }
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
                                wave.show(
                                    self,
                                    ui,
                                    asset,
                                    audio,
                                    panel,
                                    refreshing || reason.is_some(),
                                );
                                let cut = panel.cuts(ui, track, index, audio);
                                let repair = view.spectrum.show(
                                    self,
                                    ui,
                                    asset,
                                    audio,
                                    panel,
                                    status.filter(|_| !unavailable),
                                );
                                let shape = panel.shape(ui, audio);
                                cut.or(repair).or(shape)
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
                self.check_sample_edit(ui.ctx(), &mut view, asset, action);
            }
            Err(e) => view.error = Some(e),
            _ => self.poll_sample_edit(ui, &mut view, asset, unavailable, refreshing),
        }
        if let Some(audio) = clip.sample_audio() {
            view.voice_controls(self, ui, asset, audio, unavailable, refreshing);
        }
        view.show_status(ui, reason.as_ref(), refreshing);
        if clip.sample_audio().is_some() {
            ui.separator();
        }
        self.sample_editor.view = Some(view);
    }
}
