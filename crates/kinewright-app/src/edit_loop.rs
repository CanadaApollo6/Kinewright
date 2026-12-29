mod monitor;
pub(crate) mod point;

use crate::{
    app::KinewrightApp, comparison::Picture, keys::KeyAction, project::ProjectSession,
    recording::Recorder, studio::Mode,
};
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui;
use kinewright_core::{AgentCancel, AssetId, Document, LegacyMediaGrant, MediaError, TimeCode};
use kinewright_media::{
    ComparisonPlayer, PreparedComparison, TimelineVisualLayer, owned_io::PlaybackInputs,
    review_audio_spans, visual_layers_at,
};
use point::EditPoint;
use std::{
    collections::HashSet,
    ops::Range,
    slice,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handle {
    Half,
    One,
    Two,
}

impl Handle {
    fn frames(self, doc: &Document) -> i64 {
        let halves = match self {
            Self::Half => 1,
            Self::One => 2,
            Self::Two => 4,
        };
        let fps = doc.fps;
        let n = i64::from(fps.numerator());
        let d = i64::from(fps.denominator());
        ((halves * n + d) / (2 * d)).min(2 * n / d).clamp(1, 120)
    }
}

struct Loading {
    rx: Receiver<Result<ComparisonPlayer, MediaError>>,
    progress: Arc<AtomicUsize>,
    cancel: AgentCancel,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

enum State {
    Queued,
    Loading(Loading),
    Ready(Box<ComparisonPlayer>, Picture),
}

pub(crate) struct EditLoop {
    project: u64,
    document: Arc<Document>,
    grant: Option<LegacyMediaGrant>,
    inputs: Option<Arc<PlaybackInputs>>,
    point: EditPoint,
    cut: TimeCode,
    before: Handle,
    after: Handle,
    paused: Option<TimeCode>,
    redraw: Duration,
    text_edit_focused: bool,
    state: State,
}

fn uses_blocked(layers: &[TimelineVisualLayer], blocked: &HashSet<AssetId>) -> bool {
    layers.iter().any(|layer| match layer {
        TimelineVisualLayer::Video(v) => blocked.contains(&v.source.asset),
        TimelineVisualLayer::Composite(c) => uses_blocked(&c.layers, blocked),
        TimelineVisualLayer::Matted(m) => {
            uses_blocked(slice::from_ref(&m.layer), blocked)
                || (m.matte.source.as_deref())
                    .is_some_and(|source| uses_blocked(slice::from_ref(source), blocked))
        }
        _ => false,
    })
}

impl EditLoop {
    fn range(&self) -> Range<TimeCode> {
        let start = (self.cut.0 - self.before.frames(&self.document)).max(0);
        let end = self.cut.0.saturating_add(self.after.frames(&self.document));
        TimeCode(start)..TimeCode(end.min(self.document.duration.0))
    }

    fn current(&self, project: &ProjectSession) -> bool {
        Arc::ptr_eq(&self.document, project.view())
            && self.grant == project.legacy_media()
            && match (&self.inputs, &project.studio.manual_inputs) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    fn restart(&mut self) {
        self.paused = self.paused.map(|_| self.cut);
        self.state = State::Queued;
    }

    fn check_sources(&self, app: &KinewrightApp) -> Result<(), String> {
        if self.grant.is_none() {
            return Ok(());
        }
        let blocked = self
            .document
            .media_pool
            .iter()
            .filter_map(|asset| {
                let status = app.media_statuses.status(self.project, asset)?;
                let state = crate::media_workflow::source_display_state(Some(&status));
                state.blocks_preview().then_some(asset.id)
            })
            .collect::<HashSet<_>>();
        if blocked.is_empty() {
            return Ok(());
        }
        let range = self.range();
        let audio = review_audio_spans(&self.document, range.clone()).map_err(|e| e.to_string())?;
        if audio.iter().any(|s| blocked.contains(&s.asset)) {
            return Err("Relink the missing or changed audio in this range.".into());
        }
        for frame in range.start.0..range.end.0 {
            let layers =
                visual_layers_at(&self.document, TimeCode(frame)).map_err(|e| e.to_string())?;
            if uses_blocked(&layers, &blocked) {
                return Err("Relink the missing or changed video in this range.".into());
            }
        }
        Ok(())
    }

    fn position(&self) -> TimeCode {
        match &self.state {
            State::Ready(p, _) => p.position(),
            _ => self.paused.unwrap_or(self.range().start),
        }
    }

    fn seek(&mut self, at: TimeCode) {
        let range = self.range();
        let at = TimeCode(at.0.clamp(range.start.0, range.end.0 - 1));
        self.paused = Some(at);
        if let State::Ready(p, _) = &mut self.state {
            p.seek(at);
        }
    }

    fn play(&mut self, play: bool) {
        if play == self.paused.is_none() {
            return;
        }
        self.paused = (!play).then(|| self.position());
        if let State::Ready(p, _) = &mut self.state {
            p.toggle();
        }
    }

    fn load(&mut self, app: &mut KinewrightApp, ctx: &egui::Context) -> Result<(), String> {
        let gate = Arc::clone(&app.comparison_cache.render);
        if matches!(gate.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
            ctx.request_repaint_after(Duration::from_millis(30));
            return Ok(());
        }
        self.check_sources(app)?;
        let media = app
            .focused()
            .media_backend
            .scoped(
                Arc::clone(&self.document),
                self.grant.clone(),
                self.inputs.clone(),
                &app.focused().agent_project_path,
            )
            .session
            .ok_or("No preview renderer is available.")?;
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cancel = AgentCancel::default();
        let progress = Arc::<AtomicUsize>::default();
        self.state = State::Loading(Loading {
            rx,
            cancel: cancel.clone(),
            progress: Arc::clone(&progress),
        });
        let range = self.range();
        ctx.request_repaint_after(Duration::from_millis(80));
        let ctx = ctx.clone();
        app.spawn_media_worker("kinewright-edit-loop", move || {
            let _guard = gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = cancel.scope(|| {
                let prepared = PreparedComparison::prepare_loop(media, range, &cancel, || {
                    progress.fetch_add(1, Ordering::Relaxed);
                })?;
                #[cfg(test)]
                return prepared.play_stepped(&cancel);
                #[cfg(not(test))]
                prepared.play(&cancel)
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        })
        .map_err(|e| e.to_string())
    }

    fn poll(&mut self, app: &mut KinewrightApp, ctx: &egui::Context) -> Result<(), String> {
        let project = app.focused();
        if !self.current(project) {
            self.document = Arc::clone(project.view());
            self.grant = project.legacy_media();
            self.inputs.clone_from(&project.studio.manual_inputs);
            self.cut = self
                .point
                .position(&self.document)
                .ok_or("The edit point is gone.")?;
            self.restart();
        }
        if matches!(self.state, State::Queued) {
            self.load(app, ctx)?;
            return Ok(());
        }
        if let State::Loading(load) = &self.state {
            match load.rx.try_recv() {
                Ok(Ok(mut player)) => {
                    if let Some(at) = self.paused {
                        player.seek(at);
                    } else {
                        player.toggle();
                    }
                    self.state = State::Ready(Box::new(player), Picture::default());
                }
                Ok(Err(error)) => return Err(error.to_string()),
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(80)),
                Err(TryRecvError::Disconnected) => {
                    return Err("The preview renderer stopped.".into());
                }
            }
        }
        if let State::Ready(p, _) = &mut self.state {
            p.update().map_err(|e| e.to_string())?;
            if p.playing() {
                let last = ctx.input(|i| i.stable_dt.min(0.1));
                self.redraw = (self.redraw * 3 + Duration::from_secs_f32(last)) / 4;
                ctx.request_repaint();
            }
        }
        Ok(())
    }
}

impl KinewrightApp {
    fn edit_loop_block(&self) -> Option<&'static str> {
        let studio = &self.focused().studio;
        if studio.mode != Mode::Editor || studio.selection.is_some() {
            Some("Open the current timeline in the editor to loop a cut.")
        } else if !matches!(self.recording, Recorder::Idle) {
            Some("Finish recording before looping a cut.")
        } else if !self.program_playback_ready()
            || self.comparison.is_some()
            || self.qc_mask.is_scrubbing()
        {
            Some("Wait for the timeline preview before looping a cut.")
        } else {
            None
        }
    }

    pub(crate) fn toggle_edit_loop(&mut self) {
        self.toggle_loop_at(None);
    }

    pub(crate) fn toggle_sample_loop(&mut self, clip: kinewright_core::ClipId, at: u64) {
        self.toggle_loop_at(Some(EditPoint::sample(clip, at)));
    }

    fn toggle_loop_at(&mut self, point: Option<EditPoint>) {
        if self.edit_loop.take().is_some() {
            return;
        }
        if let Some(reason) = self.edit_loop_block() {
            self.status = reason.into();
            return;
        }
        let project = self.focused();
        let doc = project.view();
        let Some((point, cut)) = point
            .or_else(|| EditPoint::nearest(doc, project.position, project.selection.main()))
            .and_then(|point| Some((point, point.position(doc)?)))
        else {
            self.status = "Loop Cut needs an edit inside the timeline.".into();
            return;
        };
        self.edit_loop = Some(EditLoop {
            project: project.id,
            point,
            cut,
            document: Arc::clone(doc),
            grant: project.legacy_media(),
            inputs: project.studio.manual_inputs.clone(),
            before: Handle::One,
            after: Handle::One,
            paused: None,
            redraw: Duration::ZERO,
            text_edit_focused: false,
            state: State::Queued,
        });
        self.comparison_cache.clear();
        self.branch_review_generation += 1;
        self.pending_resume = None;
        self.resume_after_scrub = false;
        self.playback.pause();
        self.playing = false;
    }

    pub(crate) fn recheck_loop_sources(&mut self) {
        if let Some(review) = &self.edit_loop
            && let Err(reason) = review.check_sources(self)
        {
            self.edit_loop = None;
            self.status = format!("Loop Cut stopped. {reason}");
        }
    }

    pub(crate) fn update_edit_loop(&mut self, ctx: &egui::Context) {
        let Some(mut review) = self.edit_loop.take() else {
            return;
        };
        if review.project != self.focused().id
            || review.document.timeline_id() != self.focused().open_timeline()
        {
            return;
        }
        if let Some(reason) = self.edit_loop_block() {
            self.status = format!("Loop Cut stopped. {reason}");
            return;
        }
        match review.poll(self, ctx) {
            Ok(()) => self.edit_loop = Some(review),
            Err(e) => self.status = format!("Loop Cut stopped. {e}"),
        }
    }

    pub(crate) fn finish_edit_loop_frame(&mut self, ctx: &egui::Context) {
        let Some(review) = &mut self.edit_loop else {
            return;
        };
        let was_typing = std::mem::replace(&mut review.text_edit_focused, ctx.text_edit_focused());
        if !was_typing
            && !ctx.egui_wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.edit_loop = None;
        }
    }

    pub(crate) fn edit_loop_key(&mut self, action: KeyAction) -> bool {
        let Some(review) = self.edit_loop.as_mut() else {
            return false;
        };
        match action {
            KeyAction::TogglePlayback => review.play(review.paused.is_some()),
            KeyAction::Pause => review.play(false),
            KeyAction::PlayForward => review.play(true),
            KeyAction::ShuttleBackwardFrame | KeyAction::StepBackward => {
                review.seek(TimeCode(review.position().0 - 1));
            }
            KeyAction::StepForward => review.seek(TimeCode(review.position().0 + 1)),
            KeyAction::PreviousEdit | KeyAction::NextEdit => {
                let forward = action == KeyAction::NextEdit;
                if let Some(next) = review.point.adjacent(&review.document, forward)
                    && let Some(cut) = next.position(&review.document)
                {
                    review.point = next;
                    review.cut = cut;
                    review.restart();
                } else {
                    self.status = if forward {
                        "No later edit."
                    } else {
                        "No earlier edit."
                    }
                    .into();
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests;
