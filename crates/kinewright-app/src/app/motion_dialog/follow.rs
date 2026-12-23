use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

use eframe::egui::{self, emath::Numeric};
use kinewright_agent::tracked_graphics::{
    self, Correction, GraphicPlan, TrackGraphicArgs, TrackingProgress,
};
use kinewright_core::{Analysis, ClipId, Document, Operation, TimeCode, TimelineRevision};

use super::Action;
use crate::theme::{self, color};

static WORKER_RUNNING: AtomicBool = AtomicBool::new(false);

struct WorkerPermit;

impl WorkerPermit {
    fn acquire() -> Option<Self> {
        WORKER_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        WORKER_RUNNING.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewKey {
    revision: TimelineRevision,
    source: ClipId,
    frame: TimeCode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Preview(PreviewKey),
    Track(TrackGraphicArgs),
}

#[derive(Debug)]
enum Reply {
    Preview(Result<egui::ColorImage, String>),
    Track(Result<GraphicPlan, String>),
}

struct Worker {
    request: Request,
    progress: Arc<TrackingProgress>,
    receive: Receiver<Reply>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

struct Tracked {
    args: TrackGraphicArgs,
    plan: GraphicPlan,
}

struct Picture {
    key: PreviewKey,
    texture: egui::TextureHandle,
}

pub(super) struct Controls {
    revision: Option<TimelineRevision>,
    sources: Vec<ClipId>,
    source: Option<ClipId>,
    first: TimeCode,
    last: TimeCode,
    frame: TimeCode,
    center: Option<[u16; 2]>,
    box_size: [u16; 2],
    step: u16,
    corrections: Vec<Correction>,
    replace: bool,
    tracked: Option<Tracked>,
    picture: Option<Picture>,
    preview_error: Option<(PreviewKey, String)>,
    error: Option<String>,
    worker: Option<Worker>,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            revision: None,
            sources: Vec::new(),
            source: None,
            first: TimeCode::ZERO,
            last: TimeCode::ZERO,
            frame: TimeCode::ZERO,
            center: None,
            box_size: [1500; 2],
            step: 1,
            corrections: Vec::new(),
            replace: false,
            tracked: None,
            picture: None,
            preview_error: None,
            error: None,
            worker: None,
        }
    }
}

impl Controls {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        revision: TimelineRevision,
        analysis: &Arc<dyn Analysis>,
        graphic: ClipId,
    ) -> Action {
        if !self.sync(document, revision, graphic) {
            return Action::Cancel;
        }
        self.poll(ui.ctx(), graphic);
        let before = self.args(graphic);
        let height = (ui.ctx().content_rect().height() - 230.0).clamp(120.0, 610.0);
        egui::ScrollArea::vertical()
            .id_salt("motion-track-controls")
            .max_height(height)
            .show(ui, |ui| {
                self.source_picker(ui, document);
                if self.source.is_none() {
                    ui.label("Place a video clip beneath this graphic covering its entire span.");
                    return;
                }
                ui.set_min_height(height);
                self.scrubber(ui);
                self.picture(ui);
                self.box_controls(ui);
                self.correction_controls(ui);
                self.path_details(ui);
                ui.horizontal(|ui| {
                    ui.label("Frame step");
                    let step = ui.add(
                        egui::DragValue::new(&mut self.step)
                            .range(1..=120)
                            .suffix(" f"),
                    );
                    crate::mixer_ui::record_strip_rect("motion_track_step", step.rect);
                    ui.weak(format!("{} samples", self.sample_count()));
                });
                if self.sample_count() > 120 {
                    ui.colored_label(
                        color::STATUS_WARNING,
                        "Use a larger frame step or a shorter graphic to stay within 120 samples.",
                    );
                }
                ui.checkbox(
                    &mut self.replace,
                    "Replace existing fine Position X / Y keys",
                )
                .on_hover_text(
                    "Only the fine X/Y channels are replaced. Other animation stays in place.",
                );
                ui.weak(
                    "The graphic keeps its starting placement and follows the subject's movement.",
                );
            });
        if before != self.args(graphic) {
            self.error = None;
        }
        self.cancel_stale(graphic);
        let action = self.footer(ui, document, analysis, graphic);
        if matches!(action, Action::Stay) {
            self.ensure_preview(ui.ctx(), document, analysis);
        }
        if self.worker.is_some() || WORKER_RUNNING.load(Ordering::Acquire) {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        action
    }

    fn sync(&mut self, document: &Document, revision: TimelineRevision, graphic: ClipId) -> bool {
        if self.revision == Some(revision) {
            return true;
        }
        let Some(clip) = document.clip(graphic) else {
            return false;
        };
        let Ok(TimeCode(duration)) = document.clip_duration(clip) else {
            return false;
        };
        let Some(last) = duration
            .checked_sub(1)
            .filter(|delta| *delta >= 0)
            .and_then(|delta| clip.timeline_start.0.checked_add(delta))
        else {
            return false;
        };
        let span_changed = self.first != clip.timeline_start || self.last != TimeCode(last);
        self.first = clip.timeline_start;
        self.last = TimeCode(last);
        self.sources = tracked_graphics::sources(document, graphic);
        let previous = self.source;
        if !self
            .source
            .is_some_and(|source| self.sources.contains(&source))
        {
            self.source = self.sources.first().copied();
        }
        if self.revision.is_none() || span_changed || previous != self.source {
            self.reset_selection();
        }
        self.picture = None;
        self.preview_error = None;
        self.tracked = None;
        if let Some(worker) = &self.worker {
            worker.progress.cancel();
        }
        self.error = self
            .revision
            .map(|_| "Project changed. Track again before applying.".into());
        self.revision = Some(revision);
        true
    }

    fn reset_selection(&mut self) {
        self.frame = self.first;
        self.center = None;
        self.box_size = [1500; 2];
        self.step = default_step(self.last.0 - self.first.0 + 1);
        self.corrections.clear();
        self.replace = false;
        self.tracked = None;
        self.picture = None;
        self.preview_error = None;
        self.error = None;
    }

    fn args(&self, graphic: ClipId) -> Option<TrackGraphicArgs> {
        Some(TrackGraphicArgs {
            expected_revision: self.revision?,
            graphic_clip: graphic,
            source_clip: self.source?,
            center: self.center?,
            box_size: self.box_size,
            step_frames: self.step,
            corrections: self.corrections.clone(),
            replace: self.replace,
        })
    }

    fn preview_key(&self) -> Option<PreviewKey> {
        Some(PreviewKey {
            revision: self.revision?,
            source: self.source?,
            frame: self.frame,
        })
    }

    fn request_current(&self, request: &Request, graphic: ClipId) -> bool {
        match request {
            Request::Preview(key) => self.preview_key().as_ref() == Some(key),
            Request::Track(args) => self.args(graphic).as_ref() == Some(args),
        }
    }

    fn cancel_stale(&self, graphic: ClipId) {
        if let Some(worker) = &self.worker
            && !self.request_current(&worker.request, graphic)
        {
            worker.progress.cancel();
        }
    }

    fn poll(&mut self, ctx: &egui::Context, graphic: ClipId) {
        let Some(worker) = &self.worker else { return };
        let reply = match worker.receive.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        let worker = self.worker.take().expect("polled worker");
        if worker.progress.is_cancelled() || !self.request_current(&worker.request, graphic) {
            return;
        }
        match (&worker.request, reply) {
            (Request::Preview(key), Some(Reply::Preview(result))) => match result {
                Ok(image) => {
                    self.picture = Some(Picture {
                        key: key.clone(),
                        texture: ctx.load_texture(
                            "motion-track-source",
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                    });
                    self.preview_error = None;
                }
                Err(error) => self.preview_error = Some((key.clone(), error)),
            },
            (Request::Track(args), Some(Reply::Track(result))) => match result {
                Ok(plan) => {
                    self.tracked = Some(Tracked {
                        args: args.clone(),
                        plan,
                    });
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            },
            (Request::Preview(key), _) => {
                self.preview_error = Some((
                    key.clone(),
                    "Preview worker stopped. Retry the preview.".into(),
                ));
            }
            _ => self.error = Some("Tracking worker stopped. Try tracking again.".into()),
        }
    }

    fn launch(
        &mut self,
        request: Request,
        document: &Arc<Document>,
        analysis: &Arc<dyn Analysis>,
        ctx: &egui::Context,
    ) {
        if self.worker.is_some() {
            return;
        }
        let Some(permit) = WorkerPermit::acquire() else {
            return;
        };
        let progress = Arc::new(TrackingProgress::default());
        let tracking = Arc::clone(&progress);
        let (send, receive) = mpsc::sync_channel(1);
        let work = request.clone();
        let document = Arc::clone(document);
        let analysis = Arc::clone(analysis);
        let ctx = ctx.clone();
        match std::thread::Builder::new()
            .name("kinewright-graphic-track".into())
            .spawn(move || {
                let _permit = permit;
                if !tracking.is_cancelled() {
                    let reply = match work {
                        Request::Preview(key) => Reply::Preview(
                            tracked_graphics::preview(
                                &document,
                                analysis.as_ref(),
                                key.source,
                                key.frame,
                            )
                            .map(|image| color_image(&image)),
                        ),
                        Request::Track(args) => Reply::Track(tracked_graphics::plan(
                            &document,
                            args.expected_revision,
                            analysis.as_ref(),
                            &args,
                            &tracking,
                        )),
                    };
                    if !tracking.is_cancelled() {
                        let _ = send.send(reply);
                    }
                }
                ctx.request_repaint();
            }) {
            Ok(_) => {
                self.worker = Some(Worker {
                    request,
                    progress,
                    receive,
                });
            }
            Err(error) => {
                let error = format!("Could not start tracking worker: {error}");
                match request {
                    Request::Preview(key) => self.preview_error = Some((key, error)),
                    Request::Track(_) => self.error = Some(error),
                }
            }
        }
    }

    fn ensure_preview(
        &mut self,
        ctx: &egui::Context,
        document: &Arc<Document>,
        analysis: &Arc<dyn Analysis>,
    ) {
        let Some(key) = self.preview_key() else {
            return;
        };
        if self
            .picture
            .as_ref()
            .is_some_and(|picture| picture.key == key)
            || self
                .preview_error
                .as_ref()
                .is_some_and(|(failed, _)| failed == &key)
        {
            return;
        }
        self.launch(Request::Preview(key), document, analysis, ctx);
    }

    fn source_picker(&mut self, ui: &mut egui::Ui, document: &Document) {
        let previous = self.source;
        let label = |source| source_label(document, source);
        ui.horizontal(|ui| {
            ui.label("Follow in");
            let picker = egui::ComboBox::from_id_salt("motion_track_source")
                .width((ui.available_width() - 8.0).max(80.0))
                .selected_text(
                    self.source
                        .map_or_else(|| "No eligible video clip".into(), label),
                )
                .show_ui(ui, |ui| {
                    for &source in &self.sources {
                        ui.selectable_value(&mut self.source, Some(source), label(source));
                    }
                });
            crate::mixer_ui::record_strip_rect("motion_track_source", picker.response.rect);
        });
        if self.source != previous {
            self.reset_selection();
        }
    }

    fn scrubber(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.small_button("First frame").clicked() {
                self.frame = self.first;
            }
            ui.label("Project frame");
            ui.spacing_mut().slider_width = (ui.available_width() - 95.0).clamp(60.0, 480.0);
            let scrub = ui.add_enabled(
                self.center.is_some(),
                egui::Slider::new(&mut self.frame.0, self.first.0..=self.last.0),
            );
            crate::mixer_ui::record_strip_rect("motion_track_frame", scrub.rect);
        });
        if let Some(tracked) = &self.tracked {
            let held = || tracked.plan.samples.iter().filter(|sample| sample.held);
            if let Some(next) = held()
                .find(|sample| sample.frame > self.frame)
                .or_else(|| held().next())
            {
                let frame = next.frame;
                ui.horizontal(|ui| {
                    if ui.small_button("Next held frame").clicked() {
                        self.frame = frame;
                    }
                    ui.weak("Click the same feature to correct the track.");
                });
            }
        }
        ui.weak(if self.frame == self.first {
            "Click the subject to set its starting box. Drag to draw a box."
        } else {
            "Centre the box on the same feature. Click or drag to correct this frame."
        });
    }

    fn picture(&mut self, ui: &mut egui::Ui) {
        let key = self.preview_key();
        let height = (ui.ctx().content_rect().height() * 0.28).clamp(110.0, 230.0);
        let Some(picture) = self
            .picture
            .as_ref()
            .filter(|picture| Some(&picture.key) == key.as_ref())
        else {
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::hover(),
            );
            ui.painter().rect_filled(rect, 4, color::LETTERBOX);
            let failed = self
                .preview_error
                .as_ref()
                .is_some_and(|(failed, _)| Some(failed) == key.as_ref());
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if failed {
                    "Source preview unavailable"
                } else {
                    "Loading source frame…"
                },
                theme::code_font(),
                color::TEXT_MUTED,
            );
            if let Some((_, error)) = self
                .preview_error
                .as_ref()
                .filter(|(failed, _)| Some(failed) == key.as_ref())
            {
                ui.colored_label(color::STATUS_DANGER, error);
                if ui.small_button("Retry preview").clicked() {
                    self.preview_error = None;
                }
            }
            return;
        };
        let texture = picture.texture.id();
        let size = picture.texture.size_vec2();
        let scale = (ui.available_width() / size.x).min(height / size.y);
        let (well, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::click_and_drag(),
        );
        let image = egui::Rect::from_center_size(well.center(), size * scale);
        crate::mixer_ui::record_strip_rect("motion_track_preview", image);
        ui.painter().rect_filled(well, 4, color::LETTERBOX);
        ui.painter().image(
            texture,
            image,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        if let Some(pointer) = response.interact_pointer_pos()
            && (response.clicked() || response.dragged())
        {
            let origin = ui
                .input(|input| input.pointer.press_origin())
                .unwrap_or(pointer);
            if image.contains(origin) {
                let drag = (pointer - origin).abs();
                if self.frame == self.first && response.dragged() && drag.min_elem() >= 4.0 {
                    let (center, size) = selection_box(image, origin, pointer);
                    self.box_size = size;
                    self.set_center(center);
                } else {
                    self.set_center(normalized(image, pointer));
                }
            }
        }
        self.paint_overlay(ui, image);
    }

    fn paint_overlay(&self, ui: &egui::Ui, rect: egui::Rect) {
        let painter = ui.painter().with_clip_rect(rect);
        if let Some(tracked) = &self.tracked {
            for samples in tracked.plan.samples.windows(2) {
                let tint = if samples[1].held {
                    color::STATUS_WARNING
                } else {
                    color::ACCENT
                };
                painter.line_segment(
                    [
                        point(rect, samples[0].center),
                        point(rect, samples[1].center),
                    ],
                    egui::Stroke::new(1.5, tint),
                );
            }
            for sample in &tracked.plan.samples {
                let tint = if sample.held {
                    color::STATUS_WARNING
                } else {
                    color::ACCENT
                };
                painter.circle_filled(point(rect, sample.center), 2.5, tint);
            }
        }
        for correction in &self.corrections {
            painter.circle_stroke(
                point(rect, correction.center),
                5.0,
                egui::Stroke::new(2.0, color::STATUS_SUCCESS),
            );
        }
        let path = self
            .tracked
            .as_ref()
            .and_then(|track| track.plan.center_at(self.frame));
        let center = if self
            .tracked
            .as_ref()
            .is_some_and(|track| self.ready(track.args.graphic_clip))
        {
            path
        } else if self.frame == self.first {
            self.center
        } else {
            self.corrections
                .iter()
                .find(|correction| correction.frame == self.frame)
                .map(|correction| correction.center)
                .or(path)
        };
        if let Some(center) = center {
            let center = point(rect, center);
            let size = egui::vec2(
                rect.width() * f32::from(self.box_size[0]) / 10_000.0,
                rect.height() * f32::from(self.box_size[1]) / 10_000.0,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(center, size),
                0,
                egui::Stroke::new(2.0, color::STATUS_SUCCESS),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(center, 3.0, color::STATUS_SUCCESS);
        }
    }

    fn set_center(&mut self, center: [u16; 2]) {
        if self.frame == self.first {
            self.center = Some(center);
        } else if self.center.is_some() && self.first < self.frame && self.frame <= self.last {
            match self
                .corrections
                .binary_search_by_key(&self.frame, |correction| correction.frame)
            {
                Ok(index) => self.corrections[index].center = center,
                Err(index) if self.corrections.len() < 16 => self.corrections.insert(
                    index,
                    Correction {
                        frame: self.frame,
                        center,
                    },
                ),
                Err(_) => {
                    self.error = Some(
                        "Up to 16 corrections. Delete a correction before adding another.".into(),
                    );
                }
            }
        }
    }

    fn box_controls(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.center.is_some(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Box width");
                for (axis, label) in [(0, ""), (1, "Height")] {
                    if !label.is_empty() {
                        ui.label(label);
                    }
                    let mut percent = f64::from(self.box_size[axis]) / 100.0;
                    if ui
                        .add(
                            egui::DragValue::new(&mut percent)
                                .range(2.0..=50.0)
                                .speed(0.5)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.box_size[axis] = u16::from_f64((percent * 100.0).round());
                    }
                }
            });
        });
    }

    fn correction_controls(&mut self, ui: &mut egui::Ui) {
        if self.corrections.is_empty() {
            return;
        }
        ui.weak(format!(
            "Corrections ({}/16) · select a frame to inspect",
            self.corrections.len()
        ));
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("motion-track-corrections")
            .max_height(72.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (index, correction) in self.corrections.iter().enumerate() {
                        ui.push_id(correction.frame.0, |ui| {
                            if ui
                                .selectable_label(
                                    self.frame == correction.frame,
                                    format!("Frame {}", correction.frame.0),
                                )
                                .clicked()
                            {
                                self.frame = correction.frame;
                            }
                            if ui
                                .small_button("×")
                                .on_hover_text("Delete correction")
                                .clicked()
                            {
                                remove = Some(index);
                            }
                        });
                    }
                });
            });
        if let Some(index) = remove {
            self.corrections.remove(index);
        }
    }

    fn path_details(&mut self, ui: &mut egui::Ui) {
        let Some(tracked) = &self.tracked else { return };
        let held = tracked
            .plan
            .samples
            .iter()
            .filter(|sample| sample.held)
            .count();
        ui.colored_label(
            color::ACCENT,
            format!("{} samples · {held} held", tracked.plan.samples.len()),
        );
        if self.args(tracked.args.graphic_clip).as_ref() != Some(&tracked.args) {
            ui.weak("Previous path shown. Track again to include your changes.");
        }
        if held > 0 {
            ui.colored_label(color::STATUS_WARNING, "Yellow samples hold the last position. Select one and click the subject to correct it.");
        }
        ui.collapsing("Inspect samples", |ui| {
            egui::ScrollArea::vertical()
                .id_salt("motion-track-samples")
                .max_height(100.0)
                .show(ui, |ui| {
                    for sample in &tracked.plan.samples {
                        let status = if sample.held {
                            "held".into()
                        } else if sample.frame == self.first {
                            "starting box".into()
                        } else if tracked
                            .args
                            .corrections
                            .iter()
                            .any(|c| c.frame == sample.frame)
                        {
                            "correction".into()
                        } else {
                            format!("confidence {:.0}%", f64::from(sample.confidence) / 100.0)
                        };
                        if ui
                            .selectable_label(
                                self.frame == sample.frame,
                                format!("Frame {} · {status}", sample.frame.0),
                            )
                            .clicked()
                        {
                            self.frame = sample.frame;
                        }
                    }
                });
        });
    }

    fn sample_count(&self) -> usize {
        tracked_graphics::sample_count(self.first, self.last, self.step, &self.corrections)
    }

    fn ready(&self, graphic: ClipId) -> bool {
        self.tracked
            .as_ref()
            .is_some_and(|tracked| self.args(graphic).as_ref() == Some(&tracked.args))
    }

    fn footer(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        analysis: &Arc<dyn Analysis>,
        graphic: ClipId,
    ) -> Action {
        ui.separator();
        if let Some(error) = &self.error {
            egui::ScrollArea::vertical()
                .id_salt("motion-track-error")
                .max_height(54.0)
                .show(ui, |ui| {
                    ui.colored_label(color::STATUS_DANGER, error);
                });
        } else if self.ready(graphic) && self.worker.is_none() {
            ui.colored_label(color::STATUS_SUCCESS, "Ready to apply · one undo step");
        } else if self.worker.is_none() && !WORKER_RUNNING.load(Ordering::Acquire) {
            ui.weak("Review the path before applying the position keys.");
        }
        if let Some(worker) = &self.worker {
            ui.horizontal(|ui| {
                ui.spinner();
                let cancelled = worker.progress.is_cancelled();
                if cancelled {
                    ui.label("Cancelling…");
                } else if matches!(worker.request, Request::Track(_)) {
                    ui.label(format!(
                        "Tracking subject · {} of {} samples",
                        worker.progress.completed(),
                        self.sample_count()
                    ));
                    if ui.small_button("Stop tracking").clicked() {
                        worker.progress.cancel();
                    }
                } else {
                    ui.label("Loading source frame…");
                }
            });
        } else if WORKER_RUNNING.load(Ordering::Acquire) {
            ui.weak("Waiting for the previous worker to finish cancelling…");
        }
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let available = self.worker.is_none() && !WORKER_RUNNING.load(Ordering::Acquire);
            let start = ui.add_enabled(
                available && self.args(graphic).is_some() && self.sample_count() <= 120,
                egui::Button::new(if self.tracked.is_some() {
                    "Track again"
                } else {
                    "Track subject"
                }),
            );
            crate::mixer_ui::record_strip_rect("motion_track_start", start.rect);
            if start.clicked() {
                self.error = None;
                if let Some(args) = self.args(graphic) {
                    self.launch(Request::Track(args), document, analysis, ui.ctx());
                }
            }
            let apply = ui.add_enabled(
                self.ready(graphic) && self.worker.is_none(),
                egui::Button::new("Apply"),
            );
            crate::mixer_ui::record_strip_rect("motion_plan_apply", apply.rect);
            if apply.clicked() {
                action = Action::Apply;
            }
            if ui.button("Cancel").clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    pub(super) fn take_apply(
        &mut self,
        revision: TimelineRevision,
    ) -> Option<(TimelineRevision, Vec<Operation>)> {
        let tracked = self.tracked.as_ref()?;
        if self.revision != Some(revision)
            || self.worker.is_some()
            || !self.ready(tracked.args.graphic_clip)
        {
            return None;
        }
        let tracked = self.tracked.take()?;
        Some((tracked.args.expected_revision, tracked.plan.operations))
    }
}

fn default_step(duration: i64) -> u16 {
    u16::try_from((duration.saturating_sub(2) / 100 + 1).clamp(1, 120)).expect("bounded step")
}

fn source_label(document: &Document, source: ClipId) -> String {
    document
        .clip(source)
        .and_then(|clip| document.asset(clip.asset))
        .map_or_else(
            || format!("Clip {source}"),
            |asset| {
                format!(
                    "{} · clip {source}",
                    crate::display_text::display_text(&[&asset.name], 44)
                )
            },
        )
}

fn color_image(image: &kinewright_core::RgbaImage) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied(
        [image.width as usize, image.height as usize],
        &image.pixels,
    )
}

fn normalized(rect: egui::Rect, pointer: egui::Pos2) -> [u16; 2] {
    let fraction = (pointer - rect.min) / rect.size();
    [fraction.x, fraction.y]
        .map(|value| u16::from_f64(f64::from(value.clamp(0.0, 1.0) * 10_000.0).round()))
}

fn point(rect: egui::Rect, center: [u16; 2]) -> egui::Pos2 {
    rect.min
        + rect.size()
            * egui::vec2(
                f32::from(center[0]) / 10_000.0,
                f32::from(center[1]) / 10_000.0,
            )
}

fn selection_box(
    rect: egui::Rect,
    origin: egui::Pos2,
    pointer: egui::Pos2,
) -> ([u16; 2], [u16; 2]) {
    let first = normalized(rect, origin);
    let last = normalized(rect, pointer);
    let center = [0, 1].map(|axis| first[axis].midpoint(last[axis]));
    let size = [0, 1].map(|axis| first[axis].abs_diff(last[axis]).clamp(200, 5000));
    (center, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_agent::tracked_graphics::Sample;
    use kinewright_core::TrackId;

    const GRAPHIC: ClipId = ClipId(1);
    const REVISION: TimelineRevision = TimelineRevision(9);

    fn controls() -> Controls {
        Controls {
            revision: Some(REVISION),
            source: Some(ClipId(2)),
            first: TimeCode(50),
            last: TimeCode(150),
            frame: TimeCode(50),
            center: Some([3000, 4000]),
            ..Controls::default()
        }
    }

    fn plan() -> GraphicPlan {
        GraphicPlan {
            samples: vec![Sample {
                frame: TimeCode(50),
                center: [3000, 4000],
                confidence: 10_000,
                held: false,
            }],
            operations: vec![Operation::MoveClip {
                clip: GRAPHIC,
                to_track: TrackId(3),
                to: TimeCode(50),
            }],
        }
    }

    fn pending(controls: &mut Controls, request: Request) -> mpsc::SyncSender<Reply> {
        let (send, receive) = mpsc::sync_channel(1);
        controls.worker = Some(Worker {
            request,
            progress: Arc::new(TrackingProgress::default()),
            receive,
        });
        send
    }

    #[test]
    fn corrections_use_unique_sorted_project_frames_and_can_be_replaced_at_capacity() {
        let mut controls = controls();
        controls.set_center([2000, 3000]);
        assert!(controls.corrections.is_empty());
        for frame in (51..=66).rev() {
            controls.frame = TimeCode(frame);
            controls.set_center([4000, 5000]);
        }
        assert_eq!(
            controls
                .corrections
                .iter()
                .map(|correction| correction.frame.0)
                .collect::<Vec<_>>(),
            (51..=66).collect::<Vec<_>>()
        );
        controls.frame = TimeCode(67);
        controls.set_center([6000, 7000]);
        assert_eq!(controls.corrections.len(), 16);
        controls.frame = TimeCode(66);
        controls.set_center([6000, 7000]);
        assert_eq!(controls.corrections[15].center, [6000, 7000]);
        for frame in [49, 151] {
            controls.frame = TimeCode(frame);
            controls.set_center([1000, 1000]);
        }
        assert_eq!(controls.corrections.len(), 16);
        controls.corrections.remove(0);
        controls.frame = TimeCode(67);
        controls.set_center([8000, 9000]);
        assert_eq!(controls.corrections.last().unwrap().frame, TimeCode(67));
        assert_eq!(controls.center, Some([2000, 3000]));
    }

    #[test]
    fn sampling_budget_counts_endpoint_and_off_grid_corrections() {
        assert_eq!(
            [1, 101, 102, 1001, 10_001, 12_001].map(default_step),
            [1, 1, 2, 10, 100, 120]
        );
        let mut controls = controls();
        controls.last = TimeCode(1050);
        controls.step = default_step(1001);
        assert_eq!(controls.sample_count(), 101);
        for frame in [51, 60, 1050] {
            controls.frame = TimeCode(frame);
            controls.set_center([5000, 5000]);
        }
        assert_eq!(controls.sample_count(), 102);
        controls.last = TimeCode(1051);
        assert_eq!(controls.sample_count(), 103);
        controls.frame = TimeCode(59);
        controls.set_center([5000, 5000]);
        assert_eq!(controls.sample_count(), 104);
        controls.step = 1;
        assert!(controls.sample_count() > 120);
    }

    #[test]
    fn apply_requires_current_settings_and_revision_and_consumes_the_plan_once() {
        let mut controls = controls();
        let args = controls.args(GRAPHIC).unwrap();
        let send = pending(&mut controls, Request::Track(args));
        send.send(Reply::Track(Ok(plan()))).unwrap();
        controls.poll(&egui::Context::default(), GRAPHIC);
        assert!(controls.ready(GRAPHIC));
        assert!(controls.take_apply(TimelineRevision(10)).is_none());
        controls.replace = true;
        assert!(controls.take_apply(REVISION).is_none());
        controls.replace = false;
        controls.frame = TimeCode(75);
        controls.set_center([6000, 7000]);
        assert!(controls.take_apply(REVISION).is_none());
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan: plan(),
        });
        assert_eq!(
            controls.take_apply(REVISION),
            Some((REVISION, plan().operations))
        );
        assert!(controls.take_apply(REVISION).is_none());
    }

    #[test]
    fn changed_requests_cancel_without_starting_another_worker_and_discard_late_results() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        let args = controls.args(GRAPHIC).unwrap();
        let send = pending(&mut controls, Request::Track(args));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        controls.frame = TimeCode(75);
        controls.set_center([6000, 7000]);
        controls.cancel_stale(GRAPHIC);
        assert!(progress.is_cancelled());
        assert!(controls.worker.is_some());
        send.send(Reply::Track(Ok(plan()))).unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(controls.worker.is_none());
        assert!(controls.tracked.is_none());
        assert!(controls.take_apply(REVISION).is_none());
    }

    #[test]
    fn old_source_frame_and_revision_results_are_never_shown_or_applied() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        let key = controls.preview_key().unwrap();
        let send = pending(&mut controls, Request::Preview(key));
        controls.frame = TimeCode(75);
        send.send(Reply::Preview(Ok(
            egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255; 4]),
        )))
        .unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(controls.picture.is_none());
        let args = controls.args(GRAPHIC).unwrap();
        let send = pending(&mut controls, Request::Track(args));
        controls.revision = Some(TimelineRevision(10));
        send.send(Reply::Track(Ok(plan()))).unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(controls.tracked.is_none());
        let key = controls.preview_key().unwrap();
        let send = pending(&mut controls, Request::Preview(key));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        drop(controls);
        assert!(progress.is_cancelled());
        assert!(send.send(Reply::Track(Ok(plan()))).is_err());
    }

    fn paint_picture(
        ctx: &egui::Context,
        controls: &mut Controls,
        events: Vec<egui::Event>,
    ) -> egui::Rect {
        let _ = crate::mixer_ui::take_strip_rects();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 720.0),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ui| {
                ui.set_width(400.0);
                controls.picture(ui);
            },
        );
        crate::mixer_ui::take_strip_rects()
            .into_iter()
            .find(|(name, _)| name == "motion_track_preview")
            .unwrap()
            .1
    }

    fn pointer(position: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(position),
            egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn preview_clicks_and_box_drags_use_the_picture_rect_and_later_clicks_add_corrections() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.center = None;
        controls.picture = Some(Picture {
            key: controls.preview_key().unwrap(),
            texture: ctx.load_texture(
                "tracking-test",
                egui::ColorImage::from_rgba_unmultiplied([2, 1], &[255; 8]),
                egui::TextureOptions::LINEAR,
            ),
        });
        let rect = paint_picture(&ctx, &mut controls, Vec::new());
        let click = rect.min + rect.size() * egui::vec2(0.25, 0.5);
        paint_picture(&ctx, &mut controls, pointer(click, true));
        paint_picture(&ctx, &mut controls, pointer(click, false));
        assert_eq!(controls.center, Some([2500, 5000]));
        let start = rect.min + rect.size() * 0.25;
        let end = rect.min + rect.size() * 0.75;
        paint_picture(&ctx, &mut controls, pointer(start, true));
        paint_picture(&ctx, &mut controls, vec![egui::Event::PointerMoved(end)]);
        paint_picture(&ctx, &mut controls, pointer(end, false));
        assert_eq!(controls.center, Some([5000, 5000]));
        assert_eq!(controls.box_size, [5000, 5000]);
        controls.frame = TimeCode(75);
        controls.picture.as_mut().unwrap().key.frame = TimeCode(75);
        let correction = rect.min + rect.size() * egui::vec2(0.75, 0.5);
        paint_picture(&ctx, &mut controls, pointer(correction, true));
        paint_picture(&ctx, &mut controls, pointer(correction, false));
        assert_eq!(
            controls.corrections,
            vec![Correction {
                frame: TimeCode(75),
                center: [7500, 5000]
            }]
        );
        assert_eq!(controls.center, Some([5000, 5000]));
    }
}
