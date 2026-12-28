//! A temporary monitor for an isolated branch or two retained Studio versions.
//! Only the paused programme owns the editor playhead and presenter.
mod neighbors;
use crate::{
    app::KinewrightApp,
    icons::{self, Icon},
    presenter::PresentationContext,
    preview_ui::hdr::Preview,
    theme::{self, color, space},
    timeline_ui::format_timecode,
};
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Key, RichText};
use kinewright_agent::{BranchComparison, writer_host::ExposureVersions};
use kinewright_core::{
    AgentCancel, CompositeId, Document, FrameStamp, Rational, TimeCode, TimelineRevision,
};
use kinewright_media::{
    ComparisonPlayer, ComparisonSide as Side, PreparedComparison, SessionMedia,
    owned_io::{LifetimeGuard, PlaybackInputs},
};
use kinewright_project::{bundle::BundleError, studio_store::FrozenContext};
use neighbors::{Direction, Neighbors};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

// Equality here is the retained allocation, even for two documents with
// identical revisions or two presentations of the same snapshot key.
struct Identity<T>(Arc<T>);
impl<T> PartialEq for Identity<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(PartialEq)]
enum Cuts {
    Branch {
        thread: u64,
        revision: TimelineRevision,
        live: Identity<Document>,
        candidate: Identity<Document>,
        grant: Option<kinewright_core::LegacyMediaGrant>,
        manual: Option<Identity<PlaybackInputs>>,
    },
    Studio {
        contexts: [Identity<PresentationContext>; 2],
        owners: [Identity<FrozenContext>; 2],
    },
}

impl Cuts {
    fn studio(contexts: [Arc<PresentationContext>; 2], owners: [Arc<FrozenContext>; 2]) -> Self {
        Self::Studio {
            contexts: contexts.map(Identity),
            owners: owners.map(Identity),
        }
    }
}

#[derive(PartialEq)]
struct Programme {
    project: u64,
    revision: TimelineRevision,
    timeline: CompositeId,
}

impl Programme {
    fn of(session: &crate::project::ProjectSession) -> Self {
        Self {
            project: session.id,
            revision: session.revision,
            timeline: session.open_timeline(),
        }
    }

    fn current(&self, app: &KinewrightApp) -> bool {
        app.projects
            .get(app.focused_project)
            .is_some_and(|session| *self == Self::of(session))
    }
}

#[derive(PartialEq)]
struct LoopKey {
    programme: Programme,
    centre: TimeCode,
    cuts: Cuts,
}

struct Origin {
    key: Arc<LoopKey>,
    epoch: u64,
    position: TimeCode,
}

impl Origin {
    fn current(&self, app: &KinewrightApp) -> bool {
        self.key.programme.current(app) && self.epoch == app.playback.stamp().epoch
    }
    // Query the branch once when accepting a render, outside the repaint loop.
    fn matches_branch(&self, app: &KinewrightApp) -> bool {
        let Cuts::Branch {
            thread,
            candidate,
            revision,
            ..
        } = &self.key.cuts
        else {
            return true;
        };
        app.focused()
            .threads
            .iter()
            .find(|t| t.id == *thread && !t.running)
            .and_then(|t| t.branch.compare().ok())
            .is_some_and(|c| {
                c.branch_revision == *revision && Arc::ptr_eq(&c.document, &candidate.0)
            })
    }
}

struct Prepared {
    pair: PreparedComparison,
    charges: Vec<LifetimeGuard>,
}

enum Phase {
    Waiting(Instant),
    Rendering(Receiver<Prepared>),
    Ready(Box<Prepared>),
    Miss,
}

struct Slot {
    key: Arc<LoopKey>,
    phase: Phase,
    cancel: AgentCancel,
    progress: Arc<AtomicUsize>,
}

#[derive(Default)]
pub(crate) struct Cache {
    slot: Option<Slot>,
    offered: bool,
    // A cancelled worker may still be finishing its current frame. Only
    // workers wait here, so replacement never competes for the same decoder
    // budget or reports its predecessor as a busy review.
    pub(crate) render: Arc<Mutex<()>>,
}

impl Cache {
    pub(crate) fn clear(&mut self) {
        if let Some(slot) = self.slot.take() {
            slot.cancel.cancel();
        }
    }

    pub(crate) fn finish_frame(&mut self) {
        if !std::mem::take(&mut self.offered) {
            self.clear();
        }
    }

    fn take(&mut self, key: &LoopKey) -> Option<Slot> {
        if self.slot.as_ref().is_some_and(|s| *s.key != *key) {
            self.clear();
        }
        self.offered = false;
        self.slot.take()
    }
}

struct Sources {
    media: [Arc<SessionMedia>; 2],
    labels: [String; 2],
    previews: [Option<Preview>; 2],
    owners: Option<[Arc<FrozenContext>; 2]>,
    fps: Rational,
    duration: TimeCode,
}

struct Monitor {
    neighbors: Neighbors,
    player: ComparisonPlayer,
    centre: i64,
    texture: Picture,
    charges: Vec<LifetimeGuard>,
}

enum State {
    Loading(Receiver<Result<Monitor, String>>),
    Ready(Box<Monitor>),
    Failed(String),
}

pub(crate) struct Review {
    origin: Origin,
    sources: Arc<Sources>,
    state: State,
    progress: Arc<AtomicUsize>,
    cancel: AgentCancel,
    centre: TimeCode,
    side: Side,
    autoplay: bool,
    continuous: bool,
}

impl Drop for Review {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Sources {
    fn reserve(&self) -> Result<Vec<LifetimeGuard>, String> {
        // Account for 48 MiB of pictures plus PCM and display textures.
        self.owners
            .iter()
            .flatten()
            .map(|owner| owner.reserve_frame(64 << 20).map_err(|e| e.to_string()))
            .collect()
    }

    fn prepare(
        &self,
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: &AtomicUsize,
    ) -> Result<Prepared, String> {
        let charges = self.reserve()?;
        let pair = PreparedComparison::prepare(self.media.clone(), centre, cancel, || {
            progress.fetch_add(1, Ordering::Relaxed);
        })
        .map_err(|e| e.to_string())?;
        Ok(Prepared { pair, charges })
    }

    fn play(
        &self,
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: &AtomicUsize,
        cached: Option<Prepared>,
    ) -> Result<Monitor, String> {
        #[cfg(not(test))]
        let (play, open) = (PreparedComparison::play, ComparisonPlayer::open);
        #[cfg(test)]
        let (play, open) = (
            PreparedComparison::play_stepped,
            ComparisonPlayer::open_stepped,
        );

        let (player, charges) = match cached {
            Some(Prepared { pair, charges })
                if pair.is_current(cancel).map_err(|e| e.to_string())? =>
            {
                (play(pair, cancel).map_err(|e| e.to_string())?, charges)
            }
            stale => {
                drop(stale);
                let charges = self.reserve()?;
                progress.store(0, Ordering::Relaxed);
                let player = open(self.media.clone(), centre, cancel, || {
                    progress.fetch_add(1, Ordering::Relaxed);
                })
                .map_err(|e| e.to_string())?;
                (player, charges)
            }
        };
        let range = player.range();
        Ok(Monitor {
            neighbors: Neighbors::new(&range, self.duration),
            centre: range.start.0 + (range.end.0 - range.start.0) / 2,
            player,
            texture: Picture::default(),
            charges,
        })
    }
}

/// Read both snapshots on the attachment worker. Neither one becomes the
/// programme selection, even briefly, and the editor's stills stay independent.
pub(crate) struct SavedRequest {
    pair: ExposureVersions,
    programme: Programme,
    stamp: FrameStamp,
    position: TimeCode,
}

pub(crate) struct SavedPlayback {
    request: SavedRequest,
    cuts: Result<Cuts, BundleError>,
}

impl SavedRequest {
    pub(crate) fn load(self, attachment: &crate::ja1_attachment::Ja1Attachment) -> SavedPlayback {
        let cuts = self.read_cuts(attachment);
        SavedPlayback {
            request: self,
            cuts,
        }
    }

    fn read_cuts(
        &self,
        attachment: &crate::ja1_attachment::Ja1Attachment,
    ) -> Result<Cuts, BundleError> {
        let read = |key| {
            let owner = Arc::new(attachment.studio_context(key)?);
            let context = Arc::new(PresentationContext {
                snapshot: owner.snapshot.descriptor.key.clone(),
                inputs: owner.playback_inputs()?,
            });
            Ok::<_, BundleError>((context, owner))
        };
        let (a, before) = read(&self.pair.before)?;
        let (b, after) = read(&self.pair.after)?;
        Ok(Cuts::studio([a, b], [before, after]))
    }
}

impl SavedPlayback {
    pub(crate) fn start(self, app: &mut KinewrightApp, ctx: &egui::Context) {
        let request = self.request;
        if !request.programme.current(app)
            || request.stamp != app.playback.stamp()
            || !app.comparison_allowed()
        {
            return;
        }
        // A final position can arrive after Pause. A seek or scrub would
        // have changed the stamp, so keep the frame shown at the click.
        match self.cuts {
            Ok(cuts) => {
                let key = app.loop_key(TimeCode(request.pair.frame), cuts);
                if let Some(sources) = app.loop_sources(&key) {
                    app.set_program_position(request.position);
                    app.open_paused_comparison(ctx, key, sources);
                }
            }
            Err(error) => {
                if app.program_position() != request.position {
                    app.seek_to(request.position);
                }
                let why = match error {
                    BundleError::MediaProbeTimedOut { .. } => "Opening the comparison timed out.",
                    BundleError::Capacity(_) => "Not enough room to open both versions.",
                    _ => "Could not open both versions.",
                };
                app.focused_mut().studio.feedback.message = Some(why.into());
            }
        }
    }
}

impl KinewrightApp {
    pub(crate) fn play_exposure_versions(&mut self, pair: ExposureVersions) {
        if !self.comparison_allowed() {
            return;
        }
        // Play can already be queued before the UI sees the Playing event.
        self.pause_for_comparison();
        self.focused_mut().studio.feedback.message = None;
        let request = SavedRequest {
            pair,
            programme: Programme::of(self.focused()),
            stamp: self.playback.stamp(),
            position: self.program_position(),
        };
        self.start_ja1(crate::ja1_attachment::Action::StudioCompare(Box::new(
            request,
        )));
    }

    fn loop_key(&self, centre: TimeCode, cuts: Cuts) -> LoopKey {
        LoopKey {
            programme: Programme::of(self.focused()),
            centre,
            cuts,
        }
    }

    fn branch_key(&self, thread: usize, branch: &BranchComparison) -> LoopKey {
        let p = self.focused();
        self.loop_key(
            p.main_position(),
            Cuts::Branch {
                thread: p.threads[thread].id,
                revision: branch.branch_revision,
                live: Identity(Arc::clone(&p.document)),
                candidate: Identity(Arc::clone(&branch.document)),
                grant: p.legacy_media(),
                manual: p.studio.manual_inputs.clone().map(Identity),
            },
        )
    }

    fn loop_sources(&self, key: &LoopKey) -> Option<Sources> {
        match &key.cuts {
            Cuts::Branch {
                revision,
                live,
                candidate,
                grant,
                manual,
                ..
            } => {
                let media = |doc: &Identity<Document>| {
                    self.focused()
                        .media_backend
                        .scoped(
                            Arc::clone(&doc.0),
                            grant.clone(),
                            manual.as_ref().map(|inputs| Arc::clone(&inputs.0)),
                            &self.focused().agent_project_path,
                        )
                        .session
                };
                Some(Sources {
                    media: [media(live)?, media(candidate)?],
                    previews: [live, candidate].map(|cut| Preview::resolve(&cut.0)),
                    labels: [
                        format!("Live edit · r{}", key.programme.revision),
                        format!("Agent branch · r{revision}"),
                    ],
                    owners: None,
                    fps: live.0.fps,
                    duration: live.0.duration.max(candidate.0.duration),
                })
            }
            Cuts::Studio { contexts, owners } => {
                let [a, b] = contexts.each_ref().map(|c| c.0.inputs.document());
                Some(Sources {
                    previews: [a, b].map(Preview::resolve),
                    media: contexts
                        .each_ref()
                        .map(|c| self.lut_publisher.certified_media(Arc::clone(&c.0.inputs))),
                    labels: owners
                        .each_ref()
                        .map(|o| Self::studio_version_label(Some(&o.0))),
                    owners: Some(owners.each_ref().map(|o| Arc::clone(&o.0))),
                    fps: a.fps,
                    duration: a.duration.max(b.duration),
                })
            }
        }
    }

    pub(crate) fn branch_play_button(
        &mut self,
        ui: &mut egui::Ui,
        thread: usize,
        branch: &BranchComparison,
        enabled: bool,
    ) -> bool {
        let response = ui
            .add_enabled(enabled, egui::Button::new("Play A/B"))
            .on_hover_text("Compare the live edit and this branch from near the main playhead");
        if enabled && !response.clicked() {
            self.offer_loop(ui, self.branch_key(thread, branch));
        }
        response.clicked()
    }

    pub(crate) fn compare_branch(
        &mut self,
        ctx: &egui::Context,
        thread: usize,
        branch: &BranchComparison,
    ) {
        self.start_comparison(ctx, self.branch_key(thread, branch));
    }

    pub(crate) fn compare_versions(
        &mut self,
        ui: &mut egui::Ui,
        contexts: [Arc<PresentationContext>; 2],
        owners: [Arc<FrozenContext>; 2],
        at: TimeCode,
    ) {
        let key = self.loop_key(at, Cuts::studio(contexts, owners));
        if ui
            .button("Play A/B")
            .on_hover_text("Compare both versions from near the frame kept for B")
            .clicked()
        {
            self.start_comparison(ui.ctx(), key);
        } else {
            self.offer_loop(ui, key);
        }
    }

    fn offer_loop(&mut self, ui: &mut egui::Ui, key: LoopKey) {
        if self.comparison.is_some()
            || self.edit_loop.is_some()
            || self.playing
            || self.resume_after_scrub
            || self.pending_resume.is_some()
            || self.export_job.is_some()
            || self.focused().threads.iter().any(|thread| thread.running)
            || !matches!(self.recording, crate::recording::Recorder::Idle)
        {
            self.comparison_cache.clear();
            return;
        }
        let mut slot = self.comparison_cache.take(&key).unwrap_or_else(|| Slot {
            key: Arc::new(key),
            // Wait for the playhead to settle before starting expensive work.
            phase: Phase::Waiting(Instant::now() + Duration::from_millis(300)),
            cancel: AgentCancel::default(),
            progress: Arc::default(),
        });
        if let Phase::Waiting(until) = slot.phase {
            let delay = until.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                // A cancelled render can take another frame to yield. Avoid
                // queueing a worker for every stop during repeated scrubbing.
                if self.comparison_cache.render.try_lock().is_ok() {
                    slot.phase = self.preload_loop(ui.ctx(), &slot);
                } else {
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                }
            } else {
                ui.ctx().request_repaint_after(delay);
            }
        }
        if let Phase::Rendering(rx) = &slot.phase {
            match rx.try_recv() {
                Ok(ready) => slot.phase = Phase::Ready(Box::new(ready)),
                Err(TryRecvError::Disconnected) => slot.phase = Phase::Miss,
                Err(TryRecvError::Empty) => {
                    ui.small("Preparing A/B…");
                }
            }
        }
        if matches!(slot.phase, Phase::Ready(_)) {
            ui.colored_label(color::ACCENT, "A/B ready");
        }
        self.comparison_cache.offered = true;
        self.comparison_cache.slot = Some(slot);
    }

    fn preload_loop(&mut self, ctx: &egui::Context, slot: &Slot) -> Phase {
        let Some(sources) = self.loop_sources(&slot.key) else {
            return Phase::Miss;
        };
        let centre = slot.key.centre;
        let progress = Arc::clone(&slot.progress);
        let cancel = slot.cancel.clone();
        let render = Arc::clone(&self.comparison_cache.render);
        let ctx = ctx.clone();
        let (tx, rx) = crossbeam_channel::bounded(1);
        if self
            .spawn_media_worker("kinewright-ab-preload", move || {
                let _guard = render
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !cancel.is_cancelled()
                    && let Ok(pair) = cancel.scope(|| sources.prepare(centre, &cancel, &progress))
                {
                    let _ = tx.send(pair);
                }
                drop(tx);
                ctx.request_repaint();
            })
            .is_err()
        {
            return Phase::Miss;
        }
        Phase::Rendering(rx)
    }

    fn comparison_allowed(&mut self) -> bool {
        if !matches!(self.recording, crate::recording::Recorder::Idle)
            || self.focused().studio.voice.is_recording()
        {
            let why = "Finish recording before starting A/B playback.";
            self.status = why.into();
            if self.focused().studio.tab == crate::studio::Tab::Notes {
                self.focused_mut().studio.feedback.message = Some(why.into());
            }
            return false;
        }
        self.comparison.is_none()
    }

    fn pause_for_comparison(&mut self) {
        self.edit_loop = None;
        self.pending_resume = None;
        self.resume_after_scrub = false;
        self.playback.pause();
        self.playing = false;
    }

    fn start_comparison(&mut self, ctx: &egui::Context, key: LoopKey) {
        if !self.comparison_allowed() {
            return;
        }
        let Some(sources) = self.loop_sources(&key) else {
            return;
        };
        self.pause_for_comparison();
        self.open_paused_comparison(ctx, key, sources);
    }

    fn open_paused_comparison(&mut self, ctx: &egui::Context, key: LoopKey, sources: Sources) {
        let centre = key.centre;
        let Slot {
            key,
            phase,
            cancel,
            progress,
        } = self.comparison_cache.take(&key).unwrap_or_else(|| Slot {
            key: Arc::new(key),
            phase: Phase::Miss,
            cancel: AgentCancel::default(),
            progress: Arc::default(),
        });
        let position = self.program_position();
        self.branch_review_generation += 1;
        let origin = Origin {
            key,
            position,
            epoch: self.playback.stamp().epoch,
        };
        let mut review = Review {
            origin,
            sources: Arc::new(sources),
            centre,
            side: Side::A,
            autoplay: true,
            continuous: true,
            progress,
            cancel,
            state: State::Failed(String::new()),
        };
        review.load(self, ctx, centre, phase);
        self.comparison = Some(review);
        ctx.request_repaint();
    }

    pub(crate) fn close_comparison(&mut self) {
        if let Some(mut review) = self.comparison.take()
            && review.origin.current(self)
        {
            let position = review.origin.position;
            if let State::Ready(monitor) =
                std::mem::replace(&mut review.state, State::Failed(String::new()))
                && let Some(prepared) = monitor.into_cached(review.origin.key.centre)
            {
                self.comparison_cache.slot = Some(Slot {
                    key: Arc::clone(&review.origin.key),
                    phase: Phase::Ready(prepared),
                    cancel: AgentCancel::default(),
                    progress: Arc::default(),
                });
            }
            drop(review);
            self.seek_to(position);
        }
    }

    pub(crate) fn show_comparison(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(mut review) = self.comparison.take() else {
            return false;
        };
        if !review.origin.current(self) {
            self.status = "A/B closed because the active programme changed.".into();
            return false;
        }
        review.poll(self);
        let close = review.show(self, ui);
        self.comparison = Some(review);
        if close {
            self.close_comparison();
            ui.ctx().request_repaint();
        }
        true
    }
}

impl Review {
    fn load(
        &mut self,
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        centre: TimeCode,
        phase: Phase,
    ) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.state = State::Loading(rx);
        self.centre = centre;
        let progress = Arc::clone(&self.progress);
        let sources = Arc::clone(&self.sources);
        let gate = Arc::clone(&app.comparison_cache.render);
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        if let Err(e) = app.spawn_media_worker("kinewright-ab-review", move || {
            let render = || {
                // Promote the existing job. Never wait on the UI thread or
                // hold the render lock while waiting for its producer.
                let cached = match phase {
                    Phase::Ready(pair) => Some(*pair),
                    Phase::Rendering(rx) => rx.recv().ok(),
                    _ => None,
                };
                let _guard = gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sources.play(centre, &cancel, &progress, cached)
            };
            let _ = tx.send(cancel.scope(render));
            ctx.request_repaint();
        }) {
            self.state = State::Failed(e.to_string());
        }
    }

    fn poll(&mut self, app: &KinewrightApp) {
        if let State::Loading(rx) = &self.state {
            self.state = match rx.try_recv() {
                Ok(Ok(mut monitor)) if self.origin.matches_branch(app) => {
                    monitor.player.set_side(self.side);
                    monitor.player.set_continuous(self.continuous);
                    if self.autoplay {
                        monitor.player.toggle();
                    }
                    State::Ready(Box::new(monitor))
                }
                Ok(Ok(_)) => State::Failed(
                    "The branch changed. Reopen A/B to review the latest edit.".into(),
                ),
                Ok(Err(e)) => State::Failed(e),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    State::Failed("The A/B renderer stopped.".into())
                }
            };
        }
        if let State::Ready(monitor) = &mut self.state {
            if let Err(e) = monitor.player.update() {
                self.state = State::Failed(e.to_string());
            } else if let Some(centre) = monitor.finish_switch() {
                self.centre = centre;
            }
        }
    }

    fn show(&mut self, app: &mut KinewrightApp, ui: &mut egui::Ui) -> bool {
        let mut close = key(ui, Key::Escape);
        let mut reload = None;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(color::CANVAS)
                    .inner_margin(egui::Margin::symmetric(24, 16)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::caps_label("A/B REVIEW", color::ACCENT));
                    if ui.available_width() >= 530.0 {
                        ui.separator();
                        ui.label("Shared timeline timecode");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close |= ui.button("Return   Esc").clicked();
                        if ui.available_width() >= 204.0 {
                            ui.colored_label(
                                color::TEXT_SECONDARY,
                                format!(
                                    "Playhead saved at {}",
                                    format_timecode(
                                        self.origin.position,
                                        app.program_document().fps
                                    )
                                ),
                            );
                        }
                    });
                });
                ui.add_space(space::THREE);
                match &mut self.state {
                    State::Loading(_) => {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() * 0.35);
                            ui.spinner();
                            ui.heading("Preparing both cuts");
                            ui.label(format!(
                                "{} frames ready",
                                self.progress.load(Ordering::Relaxed)
                            ));
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(50));
                    }
                    State::Failed(error) => {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() * 0.35);
                            ui.heading("A/B playback unavailable");
                            ui.label(error.as_str());
                            if ui.button("Retry").clicked() {
                                reload = Some(self.centre);
                            }
                        });
                    }
                    State::Ready(monitor) => {
                        let request = monitor.show(ui, &self.sources);
                        self.side = monitor.player.side();
                        self.autoplay = monitor.player.playing();
                        self.continuous = monitor.player.continuous();
                        if !close {
                            reload = monitor.drive_neighbors(
                                app,
                                ui.ctx(),
                                &self.sources,
                                &self.origin,
                                request,
                            );
                        }
                    }
                }
            });
        if !close && let Some(at) = reload {
            self.load(app, ui.ctx(), at, Phase::Miss);
        }
        close
    }
}

fn key(ui: &egui::Ui, key: Key) -> bool {
    ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key))
}

fn time_display(ui: &mut egui::Ui, at: TimeCode, fps: Rational) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.label(RichText::new(format_timecode(at, fps)).font(theme::timecode_font()));
        if ui.available_width() > 108.0 {
            ui.colored_label(color::TEXT_SECONDARY, format!("Frame {}", at.0));
        }
    });
}

fn cut_buttons(ui: &mut egui::Ui, p: &mut ComparisonPlayer, sources: &Sources, compact: bool) {
    if key(ui, Key::A) {
        p.set_side(Side::A);
    }
    if key(ui, Key::B) {
        p.set_side(Side::B);
    }
    ui.horizontal(|ui| {
        let width = if compact {
            (ui.available_width() - ui.spacing().item_spacing.x) / 2.0
        } else {
            174.0
        };
        for (side, label) in [(Side::A, "A"), (Side::B, "B")] {
            let title = &sources.labels[usize::from(side == Side::B)];
            let caption = RichText::new(format!("{label}     {title}")).strong();
            let button = if p.side() == side {
                egui::Button::new(caption.color(color::CANVAS))
                    .selected(true)
                    .fill(color::ACCENT)
            } else {
                egui::Button::new(caption)
            };
            if ui
                .add_sized([width, 32.0], button.truncate())
                .on_hover_text(title)
                .clicked()
            {
                p.set_side(side);
                ui.ctx().request_repaint();
            }
        }
        if !compact {
            time_display(ui, p.position(), sources.fps);
        }
    });
}

impl Monitor {
    fn show(&mut self, ui: &mut egui::Ui, sources: &Sources) -> Option<TimeCode> {
        let p = &mut self.player;
        let fps = sources.fps;
        let range = p.range();
        if key(ui, Key::Space) {
            p.toggle();
        }
        if key(ui, Key::ArrowLeft) {
            p.seek(TimeCode(p.position().0 - 1));
        }
        if key(ui, Key::ArrowRight) {
            p.seek(TimeCode(p.position().0 + 1));
        }
        let compact = ui.available_width() < 560.0;
        cut_buttons(ui, p, sources, compact);
        ui.add_space(space::TWO);
        let mut controls = 164.0;
        if range.end.0 - range.start.0 < sources.duration.0 {
            controls += ui.text_style_height(&egui::TextStyle::Small) + ui.spacing().item_spacing.y;
        }
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - controls).max(60.0),
        );
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let shown = (p.side(), p.position());
        self.picture(ui, rect, sources.previews[usize::from(shown.0 == Side::B)]);
        let p = &mut self.player;
        ui.add_space(space::TWO);
        peaks(ui, p);
        ui.horizontal(|ui| {
            if icons::transport_button(ui, Icon::StepBack, "Previous frame (Left)", false).clicked()
            {
                p.seek(TimeCode(p.position().0 - 1));
            }
            let icon = if p.playing() { Icon::Pause } else { Icon::Play };
            if icons::transport_button(ui, icon, "Play or pause (Space)", p.playing()).clicked() {
                p.toggle();
            }
            if icons::transport_button(ui, Icon::StepForward, "Next frame (Right)", false).clicked()
            {
                p.seek(TimeCode(p.position().0 + 1));
            }
            ui.separator();
            if !compact
                && ui
                    .selectable_label(p.continuous(), "Continuous")
                    .on_hover_text("Play through to the end of the longer cut")
                    .clicked()
            {
                p.set_continuous(true);
            }
            if ui
                .selectable_label(!p.continuous(), "Loop")
                .on_hover_text("Repeat the visible section")
                .clicked()
            {
                p.set_continuous(compact && !p.continuous());
            }
            if compact {
                time_display(ui, p.position(), fps);
                return;
            }
            ui.label(format!(
                "{}  –  {}",
                format_timecode(range.start, fps),
                format_timecode(range.end, fps)
            ));
            if ui.available_width() >= 340.0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.colored_label(
                        color::TEXT_SECONDARY,
                        "A / B   switch cut      Space   play / pause      ← →   step",
                    );
                });
            }
        });
        if p.playing() || shown != (p.side(), p.position()) {
            ui.ctx().request_repaint();
        }
        self.navigation(ui, sources)
    }

    fn navigation(&mut self, ui: &mut egui::Ui, sources: &Sources) -> Option<TimeCode> {
        let range = self.player.range();
        let length = range.end.0 - range.start.0;
        let mut reload = None;
        if length < sources.duration.0 {
            ui.separator();
            ui.horizontal(|ui| {
                let compact = ui.available_width() < 540.0;
                for direction in [Direction::Previous, Direction::Next] {
                    if let Some(at) =
                        self.neighbors
                            .button(ui, direction, compact, self.player.continuous())
                    {
                        reload = Some(at);
                    }
                }
                if !compact {
                    ui.label("Centre on");
                }
                ui.spacing_mut().slider_width = (ui.available_width() - 100.0).clamp(60.0, 480.0);
                let response = ui.add_enabled(
                    !self.neighbors.switching(),
                    egui::Slider::new(&mut self.centre, 0..=sources.duration.0 - 1)
                        .show_value(false)
                        .trailing_fill(true),
                );
                if response.drag_stopped() || (response.changed() && !response.dragged()) {
                    reload = Some(TimeCode(self.centre));
                }
                ui.label(format_timecode(TimeCode(self.centre), sources.fps));
            });
            self.neighbors.status(ui, self.player.buffering());
        }
        reload
    }

    fn picture(&mut self, ui: &egui::Ui, rect: egui::Rect, preview: Option<Preview>) {
        let p = &self.player;
        ui.painter().rect_filled(rect, 4, color::LETTERBOX);
        let Some((id, size)) = self.texture.current(ui.ctx(), p, Duration::ZERO) else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Beyond the end of this cut",
                theme::code_font(),
                color::TEXT_SECONDARY,
            );
            return;
        };
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        egui::Image::new((id, size * scale)).paint_at(
            ui,
            egui::Rect::from_center_size(rect.center(), size * scale),
        );
        if let Some(preview) = preview {
            preview.above_waveform(ui, rect);
        }
    }
}

#[derive(Default)]
pub(crate) struct Picture(Option<(Side, TimeCode, egui::TextureHandle)>);

impl Picture {
    pub(crate) fn current(
        &mut self,
        ctx: &egui::Context,
        p: &ComparisonPlayer,
        redraw: Duration,
    ) -> Option<(egui::TextureId, egui::Vec2)> {
        let (at, frame) = p.frame_for_display(redraw);
        let frame = frame?;
        if !matches!(&self.0,Some((side,shown,_)) if (*side,*shown)==(p.side(),at)) {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            let texture = if let Some((_, _, mut texture)) = self.0.take() {
                texture.set(image, egui::TextureOptions::LINEAR);
                texture
            } else {
                ctx.load_texture("review-picture", image, egui::TextureOptions::LINEAR)
            };
            self.0 = Some((p.side(), at, texture));
        }
        let (_, _, texture) = self.0.as_ref()?;
        Some((texture.id(), texture.size_vec2()))
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "bounded window of at most 240 frames in display points"
)]
fn peaks(ui: &mut egui::Ui, p: &mut ComparisonPlayer) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 58.0),
        egui::Sense::click_and_drag(),
    );
    let plot = rect.shrink2(egui::vec2(26.0, 0.0));
    let start = p.range().start;
    let width = plot.width() / p.peaks(Side::A).len() as f32;
    if let Some(pos) = response.interact_pointer_pos() {
        p.seek(TimeCode(
            start.0 + ((pos.x - plot.left()) / width).floor() as i64,
        ));
    }
    for (side, tag, y) in [
        (Side::A, "A", rect.top() + 14.0),
        (Side::B, "B", rect.bottom() - 14.0),
    ] {
        let tint = if side == p.side() {
            color::ACCENT
        } else {
            color::TEXT_MUTED
        };
        ui.painter().text(
            egui::pos2(rect.left() + 10.0, y),
            egui::Align2::CENTER_CENTER,
            tag,
            theme::code_font(),
            tint,
        );
        ui.painter().hline(
            plot.x_range(),
            y,
            egui::Stroke::new(1.0, color::BORDER_STRONG),
        );
        for (i, level) in p.peaks(side).iter().enumerate() {
            let x = plot.left() + (i as f32 + 0.5) * width;
            let height = level.sqrt().min(1.0) * 13.0;
            ui.painter().rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(x, y),
                    egui::vec2((width - 1.0).max(1.0), 2.0 * height),
                ),
                1,
                tint,
            );
        }
    }
    let x = plot.left() + ((p.position().0 - start.0) as f32 + 0.5) * width;
    ui.painter().vline(
        x,
        rect.y_range(),
        egui::Stroke::new(2.0, color::TEXT_PRIMARY),
    );
    response
        .on_hover_text("Drag to inspect a frame. Both rows show the stereo peak of each frame.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::in1_tests::{in1_harness, in1_shutdown};
    use kinewright_core::{Analysis, Command, Operation, Playback};

    fn panel_frame(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: fn(&mut KinewrightApp, &mut egui::Ui),
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(820.0, 900.0),
                )),
                events,
                ..Default::default()
            },
            |ui| draw(app, ui),
        );
        app.comparison_cache.finish_frame();
        output
    }

    fn branch_panel(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        app.branch_review_panel(ui, 0, 0);
    }

    fn start_preload(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: fn(&mut KinewrightApp, &mut egui::Ui),
    ) {
        panel_frame(app, ctx, draw, vec![]);
        let slot = app.comparison_cache.slot.as_mut().unwrap();
        assert!(matches!(slot.phase, Phase::Waiting(_)));
        slot.phase = Phase::Waiting(Instant::now());
        panel_frame(app, ctx, draw, vec![]);
        assert!(app.comparison.is_none());
    }

    fn wait_preload(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: fn(&mut KinewrightApp, &mut egui::Ui),
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let output = panel_frame(app, ctx, draw, vec![]);
            let slot = app.comparison_cache.slot.as_ref().unwrap();
            match &slot.phase {
                Phase::Ready(_) => {
                    assert!(output.shapes.iter().any(
                        |s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()=="A/B ready")
                    ));
                    assert!(slot.progress.swap(0, Ordering::Relaxed) > 0);
                    return;
                }
                Phase::Rendering(_) => assert!(Instant::now() < deadline),
                _ => panic!("background loop was discarded"),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click_play(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: fn(&mut KinewrightApp, &mut egui::Ui),
    ) {
        click_button(app, ctx, draw, "Play A/B");
    }
    fn click_button(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: fn(&mut KinewrightApp, &mut egui::Ui),
        label: &str,
    ) {
        let mut panel = |events| panel_frame(app, ctx, draw, events);
        let output = panel(vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::Shape::Text(t) = &s.shape
                    && t.galley.text() == label
                {
                    return Some(s.shape.visual_bounding_rect().center());
                }
                None
            })
            .unwrap_or_else(|| panic!("missing {label}"));
        for pressed in [true, false] {
            let _ = panel(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert!(app.comparison.is_some(), "{}", app.status);
    }

    fn paint(app: &mut KinewrightApp, ctx: &egui::Context, press: Option<Key>) {
        let events = press
            .into_iter()
            .map(|key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(if press.is_some() { 360.0 } else { 1024.0 }, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                app.show_comparison(ui);
            },
        );
    }

    fn wait(app: &mut KinewrightApp, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            app.poll_background(ctx);
            paint(app, ctx, None);
            match &app
                .comparison
                .as_ref()
                .unwrap_or_else(|| panic!("review closed: {}", app.status))
                .state
            {
                State::Failed(e) => panic!("review failed: {e}"),
                State::Loading(_) => assert!(Instant::now() < deadline),
                State::Ready(_) => return,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn player(app: &mut KinewrightApp) -> &mut ComparisonPlayer {
        let State::Ready(m) = &mut app.comparison.as_mut().unwrap().state else {
            panic!("ready")
        };
        &mut m.player
    }

    fn frequency(stereo: &[f32]) -> f64 {
        let count = stereo
            .windows(3)
            .step_by(2)
            .filter(|s| s[0] <= 0.0 && s[2] > 0.0)
            .count();
        f64::from(u32::try_from(count).unwrap()) * 96_000.0
            / f64::from(u32::try_from(stereo.len()).unwrap())
    }

    #[test]
    fn studio_switch_plays_the_pinned_versions_and_returns_to_the_original_frame() {
        let mut retire = crate::studio::tests::Retire::default();
        let fixtures = crate::studio::tests::fixtures();
        let owners = [
            Arc::clone(&fixtures.contexts[0]),
            Arc::clone(&fixtures.contexts[1]),
        ];
        let (mut app, engine) = in1_harness(owners[0].document.clone());
        retire.arm(&engine);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        app.poll_background(&ctx);
        app.frames = engine.controls().frames();
        app.media_events = engine.controls().events();
        for (slot, at) in [TimeCode(1), TimeCode(4)].into_iter().enumerate() {
            let version = &owners[slot];
            app.install_studio_context(Arc::clone(version)).unwrap();
            app.seek_to(at);
            crate::studio::tests::wait_frame(&mut app, &ctx, &version.snapshot.descriptor.key, at);
            app.capture_studio_still(slot, &ctx);
        }
        let snapshot = app.studio_selected_key();
        start_preload(&mut app, &ctx, KinewrightApp::studio_compare);
        wait_preload(&mut app, &ctx, KinewrightApp::studio_compare);
        assert_eq!(app.program_position(), TimeCode(4));
        assert_eq!(app.studio_selected_key(), snapshot);
        click_play(&mut app, &ctx, KinewrightApp::studio_compare);
        assert_eq!(app.comparison.as_ref().unwrap().centre, TimeCode(4));
        wait(&mut app, &ctx);
        assert_eq!(
            app.comparison
                .as_ref()
                .unwrap()
                .progress
                .load(Ordering::Relaxed),
            0
        );
        let a = player(&mut app).test_output(4800);
        assert!((frequency(&a) - 440.0).abs() < 30.0);
        let red = player(&mut app).picture().unwrap().rgba.clone();
        paint(&mut app, &ctx, Some(Key::B));
        let b = player(&mut app).test_output(4800);
        assert!((frequency(&b) - 880.0).abs() < 30.0);
        assert_eq!(player(&mut app).side(), Side::B);
        assert_ne!(red, player(&mut app).picture().unwrap().rgba);
        let position = player(&mut app).position();
        paint(&mut app, &ctx, Some(Key::Space));
        assert!(!player(&mut app).playing());
        paint(&mut app, &ctx, Some(Key::A));
        assert_eq!(player(&mut app).side(), Side::A);
        assert_eq!(player(&mut app).position(), position);
        paint(&mut app, &ctx, Some(Key::ArrowLeft));
        assert_eq!(player(&mut app).position(), TimeCode(position.0 - 1));
        paint(&mut app, &ctx, Some(Key::Escape));
        assert!(app.comparison.is_none());
        assert_eq!(app.studio_selected_key(), snapshot);
        assert_eq!(app.program_position(), TimeCode(4));
        assert!(!app.playing);
        click_play(&mut app, &ctx, KinewrightApp::studio_compare);
        wait(&mut app, &ctx);
        assert_eq!(
            app.comparison
                .as_ref()
                .unwrap()
                .progress
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(player(&mut app).side(), Side::A);
        app.close_comparison();
        let old = app.comparison_cache.slot.as_ref().unwrap().cancel.clone();
        crate::studio::tests::wait_frame(
            &mut app,
            &ctx,
            &owners[1].snapshot.descriptor.key,
            TimeCode(4),
        );
        app.capture_studio_still(0, &ctx);
        panel_frame(&mut app, &ctx, KinewrightApp::studio_compare, vec![]);
        assert!(old.is_cancelled());
        assert_eq!(
            app.comparison_cache.slot.as_ref().unwrap().key.centre,
            TimeCode(4)
        );
        app.comparison_cache.finish_frame();
        assert!(app.comparison_cache.slot.is_none());
        in1_shutdown(&mut app);
    }

    fn colour_clip(filter: &str) -> kinewright_media::test_support::GeneratedMedia {
        kinewright_media::test_support::GeneratedMedia::ffmpeg(
            "ab-branch",
            &[
                "-f",
                "lavfi",
                "-i",
                &format!("color={filter}"),
                "-vf",
                "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
            ],
            "mp4",
        )
    }

    fn draw_monitor(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        assert!(app.show_comparison(ui));
    }

    fn wait_for_window(app: &mut KinewrightApp, ctx: &egui::Context, start: i64) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let p = player(app);
            p.test_output(128);
            paint(app, ctx, None);
            if player(app).range().start == TimeCode(start) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "window {start} never became audible"
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn wait_for_continuation(app: &mut KinewrightApp, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            paint(app, ctx, None);
            let State::Ready(m) = &app.comparison.as_ref().unwrap().state else {
                panic!("lost playback")
            };
            if m.neighbors.armed() {
                return;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn continuous_review_buffers_advances_and_skips_overlap_at_the_end() {
        use kinewright_media::test_support::single_clip_document;
        let file = colour_clip(
            "red:s=160x90:r=6:d=10,drawbox=color=blue:t=fill:enable='gte(t,4)',drawbox=color=green:t=fill:enable='gte(t,8)'",
        );
        let mut retire = crate::studio::tests::Retire::default();
        let probe = kinewright_media::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = single_clip_document(probe.probe(file.path()).unwrap());
        drop(probe);
        let clip = doc.tracks[0].clips[0].id;
        let (mut app, engine) = in1_harness(doc);
        retire.arm(&engine);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        app.poll_background(&ctx);
        let branch = app.focused().threads[0].branch.clone();
        branch
            .core()
            .request(Command::Do(Operation::SetClipEnabled {
                clip,
                enabled: false,
            }))
            .unwrap();
        app.seek_to(TimeCode(0));
        app.compare_branch(&ctx, 0, &branch.compare().unwrap());
        wait(&mut app, &ctx);

        // Consume all four seconds before the UI can accept a worker result.
        let p = player(&mut app);
        p.set_side(Side::B);
        p.test_output(192_020);
        assert!(p.buffering());
        assert_eq!(p.position(), TimeCode(23));
        wait_for_continuation(&mut app, &ctx);
        let p = player(&mut app);
        p.test_output(1);
        assert!(!p.buffering());
        assert_eq!((p.side(), p.position()), (Side::B, TimeCode(24)));
        p.set_side(Side::A);
        wait_for_continuation(&mut app, &ctx);
        click_button(&mut app, &ctx, draw_monitor, "Loop");
        let p = player(&mut app);
        p.test_output(192_000);
        assert_eq!(p.position(), TimeCode(24));
        assert!(p.picture().unwrap().rgba[2] > 150);
        click_button(&mut app, &ctx, draw_monitor, "Continuous");
        wait_for_continuation(&mut app, &ctx);
        let p = player(&mut app);
        p.test_output(192_000);
        assert_eq!(p.range(), TimeCode(36)..TimeCode(60));
        assert_eq!(p.position(), TimeCode(48));
        assert!(p.picture().unwrap().rgba[1] > 80);
        p.test_output(96_000);
        assert_eq!(p.position(), TimeCode(59));
        assert!(!p.playing() && !p.buffering());
        p.toggle();
        p.test_output(1);
        assert_eq!(p.position(), TimeCode(36));
        paint(&mut app, &ctx, Some(Key::Escape));
        assert_eq!(app.program_position(), TimeCode(0));
        in1_shutdown(&mut app);
    }

    #[test]
    fn adjacent_loops_reuse_both_directions_without_interrupting_the_monitor() {
        use kinewright_media::test_support::single_clip_document;
        let file = colour_clip(
            "red:s=160x90:r=6:d=12,drawbox=color=blue:t=fill:enable='gte(t,4)',drawbox=color=green:t=fill:enable='gte(t,8)'",
        );
        let mut retire = crate::studio::tests::Retire::default();
        let probe = kinewright_media::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = single_clip_document(probe.probe(file.path()).unwrap());
        drop(probe);
        let clip = doc.tracks[0].clips[0].id;
        let (mut app, engine) = in1_harness(doc);
        retire.arm(&engine);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        app.poll_background(&ctx);
        let branch = app.focused().threads[0].branch.clone();
        branch
            .core()
            .request(Command::Do(Operation::SetClipEnabled {
                clip,
                enabled: false,
            }))
            .unwrap();
        app.seek_to(TimeCode(36));
        app.compare_branch(&ctx, 0, &branch.compare().unwrap());
        wait(&mut app, &ctx);
        assert!(player(&mut app).continuous());
        click_button(&mut app, &ctx, draw_monitor, "Loop");
        assert!(!player(&mut app).continuous());
        let initial = player(&mut app).picture().unwrap().rgba.clone();
        assert!(initial[2] > 150);
        let grant = app.focused().legacy_media().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            paint(&mut app, &ctx, None);
            let State::Ready(m) = &app.comparison.as_ref().unwrap().state else {
                panic!("lost playback")
            };
            if m.neighbors.both_ready() {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let opened = grant.locator_opens();
        // Any decode would now stall. Revalidation still runs on a worker.
        let gate = Arc::clone(&app.comparison_cache.render);
        let guard = gate.lock().unwrap();
        player(&mut app).set_side(Side::B);
        player(&mut app).test_output(10);
        click_button(&mut app, &ctx, draw_monitor, "Next loop");
        wait_for_window(&mut app, &ctx, 48);
        let p = player(&mut app);
        assert!(p.playing());
        assert_eq!(p.side(), Side::B);
        assert!(p.picture().unwrap().rgba[1] < 10);
        p.set_side(Side::A);
        p.test_output(10);
        assert!(p.picture().unwrap().rgba[1] > 80);
        p.toggle();
        click_button(&mut app, &ctx, draw_monitor, "Previous loop");
        wait_for_window(&mut app, &ctx, 24);
        let p = player(&mut app);
        assert!(!p.playing());
        assert_eq!(p.position(), TimeCode(24));
        assert!(Arc::ptr_eq(&initial, &p.picture().unwrap().rgba));
        assert_eq!(grant.locator_opens(), opened);
        // Resume the middle loop while the previous section is blocked on
        // the decode gate. Continuous must still arm the cached next cut.
        player(&mut app).toggle();
        paint(&mut app, &ctx, None);
        click_button(&mut app, &ctx, draw_monitor, "Continuous");
        wait_for_continuation(&mut app, &ctx);
        assert_eq!(grant.locator_opens(), opened);
        click_button(&mut app, &ctx, draw_monitor, "Loop");
        // Hold the next speculative admission. A click must join that job
        // without stopping the visible loop or starting another decoder.
        let hold = grant.hold_work();
        drop(guard);
        hold.wait(1);
        click_button(&mut app, &ctx, draw_monitor, "Previous loop");
        let p = player(&mut app);
        p.test_output(9000);
        assert!(p.playing() && p.position() > TimeCode(24));
        drop(hold);
        wait_for_window(&mut app, &ctx, 0);
        assert!(player(&mut app).picture().unwrap().rgba[0] > 150);
        app.close_comparison();
        assert_eq!(app.program_position(), TimeCode(36));
        assert!(matches!(
            app.comparison_cache.slot.as_ref().map(|s| &s.phase),
            Some(Phase::Ready(_))
        ));
        app.compare_branch(&ctx, 0, &branch.compare().unwrap());
        wait(&mut app, &ctx);
        assert!(Arc::ptr_eq(
            &initial,
            &player(&mut app).picture().unwrap().rgba
        ));
        app.close_comparison();
        in1_shutdown(&mut app);
    }

    #[test]
    fn branch_review_is_read_only_and_an_obsolete_load_cannot_steal_a_seek() {
        use kinewright_media::test_support::single_clip_document;
        let file = colour_clip("red:s=160x90:r=24:d=1");
        let mut retire = crate::studio::tests::Retire::default();
        let probe = kinewright_media::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = single_clip_document(probe.probe(file.path()).unwrap());
        drop(probe);
        let clip = doc.tracks[0].clips[0].id;
        let (mut app, engine) = in1_harness(doc);
        retire.arm(&engine);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        app.poll_background(&ctx);
        let original = Arc::clone(&app.focused().document);
        let revision = app.focused().revision;
        let branch = app.focused().threads[0].branch.clone();
        branch
            .core()
            .request(Command::Do(Operation::SetClipEnabled {
                clip,
                enabled: false,
            }))
            .unwrap();
        let comparison = branch.compare().unwrap();
        assert_eq!(comparison.operations.len(), 1);
        app.seek_to(TimeCode(9));
        // Hold the worker while clicking Play to force the in-flight handoff.
        let grant = app.focused().legacy_media().unwrap();
        let hold = grant.hold_work();
        start_preload(&mut app, &ctx, branch_panel);
        hold.wait(1);
        let slot = app.comparison_cache.slot.as_ref().unwrap();
        assert!(matches!(slot.phase, Phase::Rendering(_)));
        let progress = Arc::clone(&slot.progress);
        click_play(&mut app, &ctx, branch_panel);
        assert!(app.comparison_cache.slot.is_none());
        assert!(Arc::ptr_eq(
            &app.comparison.as_ref().unwrap().progress,
            &progress
        ));
        drop(hold);
        wait(&mut app, &ctx);
        player(&mut app).seek(TimeCode(11));
        assert!(player(&mut app).picture().unwrap().rgba[0] > 150);
        paint(&mut app, &ctx, Some(Key::B));
        assert!(player(&mut app).picture().unwrap().rgba[0] < 10);
        assert_eq!(player(&mut app).position(), TimeCode(11));
        app.close_comparison();
        assert_eq!(app.program_position(), TimeCode(9));
        assert_eq!(app.focused().revision, revision);
        assert!(Arc::ptr_eq(&original, &app.focused().document));
        assert_eq!(branch.compare().unwrap(), comparison);
        // Replacing the source changes neither revision nor the playhead.
        let blue = colour_clip("blue:s=160x90:r=24:d=1");
        std::fs::rename(blue.path(), file.path()).unwrap();
        click_play(&mut app, &ctx, branch_panel);
        wait(&mut app, &ctx);
        assert!(player(&mut app).picture().unwrap().rgba[2] > 150);
        app.close_comparison();
        let old = app.comparison_cache.slot.as_ref().unwrap().cancel.clone();
        app.seek_to(TimeCode(10));
        start_preload(&mut app, &ctx, branch_panel);
        assert!(old.is_cancelled());
        wait_preload(&mut app, &ctx, branch_panel);
        let old = app.comparison_cache.slot.as_ref().unwrap().cancel.clone();
        branch
            .core()
            .request(Command::Do(Operation::SetClipEnabled {
                clip,
                enabled: true,
            }))
            .unwrap();
        panel_frame(&mut app, &ctx, branch_panel, vec![]);
        assert!(old.is_cancelled());
        app.compare_branch(&ctx, 0, &branch.compare().unwrap());
        let cancel = app.comparison.as_ref().unwrap().cancel.clone();
        app.seek_to(TimeCode(17));
        paint(&mut app, &ctx, None);
        assert!(app.comparison.is_none());
        assert!(cancel.is_cancelled());
        assert_eq!(app.program_position(), TimeCode(17));
        in1_shutdown(&mut app);
    }
}
