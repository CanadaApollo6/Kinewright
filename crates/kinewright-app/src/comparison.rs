//! A temporary monitor for an isolated branch or two retained Studio versions.
//! Only the paused programme owns the editor playhead and presenter.
use crate::{
    app::KinewrightApp,
    icons::{self, Icon},
    presenter::PresentationContext,
    theme::{self, color, space},
    timeline_ui::format_timecode,
};
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Key, RichText};
use kinewright_agent::BranchComparison;
use kinewright_core::{AgentCancel, CompositeId, Document, Rational, TimeCode, TimelineRevision};
use kinewright_media::{
    ComparisonPlayer, ComparisonSide as Side, SessionMedia, owned_io::LifetimeGuard,
};
use kinewright_project::studio_store::FrozenContext;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Origin {
    project: u64,
    revision: TimelineRevision,
    timeline: CompositeId,
    epoch: u64,
    position: TimeCode,
    branch: Option<(u64, Arc<Document>)>,
}

impl Origin {
    fn current(&self, app: &KinewrightApp) -> bool {
        app.projects
            .get(app.focused_project)
            .is_some_and(|project| {
                self.project == project.id
                    && project.revision == self.revision
                    && project.open_timeline() == self.timeline
                    && app.playback.stamp().epoch == self.epoch
            })
    }
    // Check once when accepting a render. A branch query can copy the
    // operation list and must not sit in the video repaint loop.
    fn matches_branch(&self, app: &KinewrightApp) -> bool {
        self.branch.as_ref().is_none_or(|(id, doc)| {
            app.focused()
                .threads
                .iter()
                .find(|t| t.id == *id && !t.running)
                .and_then(|t| t.branch.compare().ok())
                .is_some_and(|c| Arc::ptr_eq(&c.document, doc))
        })
    }
}

struct Sources {
    media: [Arc<SessionMedia>; 2],
    labels: [String; 2],
    owners: Option<[Arc<FrozenContext>; 2]>,
    fps: Rational,
    duration: TimeCode,
}

struct Monitor {
    player: ComparisonPlayer,
    centre: i64,
    texture: Option<(Side, TimeCode, egui::TextureHandle)>,
    _charges: Vec<LifetimeGuard>,
}

enum State {
    Loading(Receiver<Result<Monitor, String>>),
    Ready(Box<Monitor>),
    Failed(String),
}

pub(crate) struct Review {
    origin: Origin,
    sources: Sources,
    state: State,
    progress: Arc<AtomicUsize>,
    cancel: AgentCancel,
    centre: TimeCode,
    side: Side,
}

impl Drop for Review {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl KinewrightApp {
    pub(crate) fn compare_branch(
        &mut self,
        ctx: &egui::Context,
        thread: usize,
        branch: &BranchComparison,
    ) {
        let p = self.focused();
        let Some(media) = p.media().dialogue else {
            return;
        };
        let Some(candidate) = p
            .media_backend
            .scoped(
                Arc::clone(&branch.document),
                p.legacy_media(),
                p.studio.manual_inputs.clone(),
            )
            .dialogue
        else {
            return;
        };
        self.start_comparison(
            ctx,
            Sources {
                media: [media, candidate],
                labels: [
                    format!("Live edit · r{}", p.revision),
                    format!("Agent branch · r{}", branch.branch_revision),
                ],
                owners: None,
                fps: p.document.fps,
                duration: p.document.duration.max(branch.document.duration),
            },
            p.main_position(),
            Some((p.threads[thread].id, Arc::clone(&branch.document))),
        );
    }

    pub(crate) fn compare_versions(
        &mut self,
        ctx: &egui::Context,
        contexts: [&PresentationContext; 2],
        owners: [Arc<FrozenContext>; 2],
        labels: [String; 2],
        at: TimeCode,
    ) {
        let [a, b] = contexts.map(|c| c.inputs.document());
        self.start_comparison(
            ctx,
            Sources {
                media: contexts.map(|c| self.lut_publisher.certified_media(Arc::clone(&c.inputs))),
                labels,
                owners: Some(owners),
                fps: a.fps,
                duration: a.duration.max(b.duration),
            },
            at,
            None,
        );
    }

    fn start_comparison(
        &mut self,
        ctx: &egui::Context,
        sources: Sources,
        centre: TimeCode,
        branch: Option<(u64, Arc<Document>)>,
    ) {
        if self.comparison.is_some() {
            return;
        }
        if !matches!(self.recording, crate::recording::Recorder::Idle) {
            self.status = "Finish recording before starting A/B playback.".into();
            return;
        }
        let position = self.program_position();
        self.pending_resume = None;
        self.resume_after_scrub = false;
        self.playback.pause();
        self.playing = false;
        self.branch_review_generation += 1;
        let origin = Origin {
            project: self.focused().id,
            position,
            revision: self.focused().revision,
            timeline: self.focused().open_timeline(),
            epoch: self.playback.stamp().epoch,
            branch,
        };
        let mut review = Review {
            origin,
            sources,
            centre,
            side: Side::A,
            progress: Arc::default(),
            cancel: AgentCancel::default(),
            state: State::Failed(String::new()),
        };
        review.load(self, ctx, centre);
        self.comparison = Some(review);
        ctx.request_repaint();
    }

    pub(crate) fn close_comparison(&mut self) {
        if let Some(review) = self.comparison.take()
            && review.origin.current(self)
        {
            let position = review.origin.position;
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
    fn load(&mut self, app: &mut KinewrightApp, ctx: &egui::Context, centre: TimeCode) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.state = State::Loading(rx);
        self.centre = centre;
        self.progress.store(0, Ordering::Relaxed);
        let progress = Arc::clone(&self.progress);
        let media = self.sources.media.clone();
        let owners = self.sources.owners.clone();
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        if let Err(e) = app.spawn_media_worker("kinewright-ab-review", move || {
            let render = || {
                let mut charges = Vec::new();
                // Reserve both decoded windows before playback. Each side has
                // 48 MiB of pictures plus stereo PCM and monitor textures.
                for owner in owners.iter().flatten() {
                    charges.push(owner.reserve_frame(64 << 20).map_err(|e| e.to_string())?);
                }
                #[cfg(not(test))]
                let open = ComparisonPlayer::open;
                #[cfg(test)]
                let open = ComparisonPlayer::open_stepped;
                let player = open(media, centre, &cancel, || {
                    progress.fetch_add(1, Ordering::Relaxed);
                })
                .map_err(|e| e.to_string())?;
                let range = player.range();
                Ok(Monitor {
                    centre: range.start.0 + (range.end.0 - range.start.0) / 2,
                    player,
                    texture: None,
                    _charges: charges,
                })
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
                    monitor.player.toggle();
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
        if let State::Ready(monitor) = &mut self.state
            && let Err(e) = monitor.player.update()
        {
            self.state = State::Failed(e.to_string());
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
                        reload = monitor.show(ui, &self.sources);
                        self.side = monitor.player.side();
                    }
                }
            });
        if !close && let Some(at) = reload {
            self.load(app, ui.ctx(), at);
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
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - 164.0).max(60.0),
        );
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let shown = (p.side(), p.position());
        self.picture(ui, rect);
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
            if compact {
                time_display(ui, p.position(), fps);
                return;
            }
            ui.label(format!(
                "Loop   {}  –  {}",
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
                if ui
                    .add_enabled(
                        range.start.0 > 0,
                        egui::Button::new(if compact { "Previous" } else { "Previous loop" }),
                    )
                    .clicked()
                {
                    reload = Some(TimeCode(range.start.0 - (length + 1) / 2));
                }
                if ui
                    .add_enabled(
                        range.end < sources.duration,
                        egui::Button::new(if compact { "Next" } else { "Next loop" }),
                    )
                    .clicked()
                {
                    reload = Some(TimeCode(range.end.0.saturating_add(length / 2)));
                }
                if !compact {
                    ui.label("Centre on");
                }
                ui.spacing_mut().slider_width = (ui.available_width() - 100.0).clamp(60.0, 480.0);
                let response = ui.add(
                    egui::Slider::new(&mut self.centre, 0..=sources.duration.0 - 1)
                        .show_value(false)
                        .trailing_fill(true),
                );
                if response.drag_stopped() || (response.changed() && !response.dragged()) {
                    reload = Some(TimeCode(self.centre));
                }
                ui.label(format_timecode(TimeCode(self.centre), sources.fps));
            });
        }
        reload
    }

    fn picture(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let p = &self.player;
        ui.painter().rect_filled(rect, 4, color::LETTERBOX);
        let Some(frame) = p.picture() else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Beyond the end of this cut",
                theme::code_font(),
                color::TEXT_SECONDARY,
            );
            return;
        };
        if !matches!(&self.texture,Some((side,at,_)) if (*side,*at)==(p.side(),p.position())) {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            let texture = if let Some((_, _, mut texture)) = self.texture.take() {
                texture.set(image, egui::TextureOptions::LINEAR);
                texture
            } else {
                ui.ctx()
                    .load_texture("ab-review", image, egui::TextureOptions::LINEAR)
            };
            self.texture = Some((p.side(), p.position(), texture));
        }
        if let Some((_, _, texture)) = &self.texture {
            let size = texture.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            egui::Image::new((texture.id(), size * scale)).paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), size * scale),
            );
        }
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
    use std::time::Instant;

    fn click_play(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        draw: impl Fn(&mut KinewrightApp, &mut egui::Ui),
    ) {
        let mut panel = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(820.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| draw(app, ui),
            )
        };
        let output = panel(vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::Shape::Text(t) = &s.shape
                    && t.galley.text() == "Play A/B"
                {
                    return Some(s.shape.visual_bounding_rect().center());
                }
                None
            })
            .expect("the review panel offers A/B playback");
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
        click_play(&mut app, &ctx, KinewrightApp::studio_compare);
        assert_eq!(app.comparison.as_ref().unwrap().centre, TimeCode(4));
        wait(&mut app, &ctx);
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
        in1_shutdown(&mut app);
    }

    #[test]
    fn branch_review_is_read_only_and_an_obsolete_load_cannot_steal_a_seek() {
        use kinewright_media::test_support::{GeneratedMedia, single_clip_document};
        let file = GeneratedMedia::ffmpeg(
            "ab-branch",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=red:s=160x90:r=24:d=1",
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
        click_play(&mut app, &ctx, |app, ui| app.branch_review_panel(ui, 0, 0));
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
        app.compare_branch(&ctx, 0, &comparison);
        let cancel = app.comparison.as_ref().unwrap().cancel.clone();
        app.seek_to(TimeCode(17));
        paint(&mut app, &ctx, None);
        assert!(app.comparison.is_none());
        assert!(cancel.is_cancelled());
        assert_eq!(app.program_position(), TimeCode(17));
        in1_shutdown(&mut app);
    }
}
