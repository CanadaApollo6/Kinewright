use std::fmt::Write as _;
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
    self, Correction, GraphicPlan, Sample, SubjectPose, TrackGraphicArgs, TrackMotion,
    TrackingProgress, recovered_frames, shared,
};
use kinewright_core::{Analysis, ClipId, Document, Operation, TimeCode, TimelineRevision};

use super::Action;
use crate::theme::{self, color};

mod saved;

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
    Correct(Box<saved::CorrectKey>),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    New,
    Saved,
}

struct Staged {
    revision: TimelineRevision,
    operations: Vec<Operation>,
}

pub(super) struct Controls {
    revision: Option<TimelineRevision>,
    mode: Mode,
    sources: Vec<ClipId>,
    source: Option<ClipId>,
    first: TimeCode,
    last: TimeCode,
    frame: TimeCode,
    center: Option<[u16; 2]>,
    box_size: [u16; 2],
    motion: TrackMotion,
    step: u16,
    corrections: Vec<Correction>,
    replace: bool,
    save: bool,
    save_name: String,
    tracked: Option<Tracked>,
    saved: saved::Saved,
    staged: Option<Staged>,
    picture: Option<Picture>,
    preview_error: Option<(PreviewKey, String)>,
    error: Option<String>,
    worker: Option<Worker>,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            revision: None,
            mode: Mode::New,
            sources: Vec::new(),
            source: None,
            first: TimeCode::ZERO,
            last: TimeCode::ZERO,
            frame: TimeCode::ZERO,
            center: None,
            box_size: [1500; 2],
            motion: TrackMotion::default(),
            step: 1,
            corrections: Vec::new(),
            replace: false,
            save: false,
            save_name: String::new(),
            tracked: None,
            saved: saved::Saved::default(),
            staged: None,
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
        let opening = self.revision.is_none();
        if !self.sync(document, revision, graphic) {
            return Action::Cancel;
        }
        self.poll(ui.ctx(), graphic);
        let before = self.args(graphic);
        let previous = self.mode;
        self.mode_picker(ui);
        let height = (ui.ctx().content_rect().height() - 282.0).clamp(120.0, 578.0);
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("motion-track-controls")
            .max_height(height);
        if opening || self.mode != previous {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        let intent = scroll
            .show(ui, |ui| match self.mode {
                Mode::New => {
                    self.new_panel(ui, document, height);
                    None
                }
                Mode::Saved => self.saved_panel(ui, document, graphic, height),
            })
            .inner;
        if before != self.args(graphic) {
            self.error = None;
        }
        self.cancel_stale(graphic);
        let mut action = self.footer(ui, document, analysis, graphic);
        if let Some(intent) = intent {
            match self.resolve(document, graphic, &intent) {
                Ok(operations) => {
                    self.staged = Some(Staged {
                        revision,
                        operations,
                    });
                    action = if matches!(intent, saved::Intent::Detach(_)) {
                        Action::Detach
                    } else {
                        Action::Apply
                    };
                }
                Err(error) => {
                    self.error = Some(error);
                    ui.ctx().request_repaint();
                }
            }
        }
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
        self.staged = None;
        let correcting = self.has_correction() || self.correcting();
        if let Some(worker) = &self.worker {
            worker.progress.cancel();
        }
        self.refresh_saved(document, graphic);
        let opened = self.revision.is_none();
        if opened && self.sources.is_empty() && !self.saved.timeline_tracks.is_empty() {
            self.mode = Mode::Saved;
        }
        self.error = if opened {
            None
        } else {
            match self.mode {
                Mode::New => Some("Project changed. Track again before applying.".into()),
                Mode::Saved => correcting.then(|| {
                    "Project changed. Re-track before applying the correction.".to_owned()
                }),
            }
        };
        self.revision = Some(revision);
        true
    }

    fn reset_selection(&mut self) {
        self.frame = self.first;
        self.center = None;
        self.box_size = [1500; 2];
        self.motion = TrackMotion::default();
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
            motion: self.motion,
            step_frames: self.step,
            corrections: self.corrections.clone(),
            replace: self.replace,
        })
    }

    fn preview_key(&self) -> Option<PreviewKey> {
        match self.mode {
            Mode::New => Some(PreviewKey {
                revision: self.revision?,
                source: self.source?,
                frame: self.frame,
            }),
            Mode::Saved => self.saved_preview_key(),
        }
    }

    fn request_current(&self, request: &Request, graphic: ClipId) -> bool {
        match request {
            Request::Preview(key) => self.preview_key().as_ref() == Some(key),
            Request::Track(args) => {
                self.mode == Mode::New && self.args(graphic).as_ref() == Some(args)
            }
            Request::Correct(key) => self.mode == Mode::Saved && self.correct_current(key),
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
            (Request::Correct(key), Some(Reply::Track(result))) => match result {
                Ok(plan) => {
                    self.saved.set_corrected((**key).clone(), plan);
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
                        Request::Correct(key) => Reply::Track(shared::correct(
                            &document,
                            analysis.as_ref(),
                            &key.name,
                            &key.corrections,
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
                    Request::Track(_) | Request::Correct(_) => self.error = Some(error),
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

    fn mode_picker(&mut self, ui: &mut egui::Ui) {
        let previous = self.mode;
        let saved = format!("Saved tracks · {}", self.saved.timeline_tracks.len());
        ui.horizontal(|ui| {
            let new = ui.selectable_value(&mut self.mode, Mode::New, "New track");
            crate::mixer_ui::record_strip_rect("motion_track_mode_new", new.rect);
            let saved = ui.selectable_value(&mut self.mode, Mode::Saved, saved);
            crate::mixer_ui::record_strip_rect("motion_track_mode_saved", saved.rect);
            saved.on_hover_text(
                "Named paths in this timeline. Attach one to this clip without tracking again.",
            );
        });
        if self.mode != previous {
            self.error = None;
            self.staged = None;
        }
    }

    fn new_panel(&mut self, ui: &mut egui::Ui, document: &Document, height: f32) {
        self.source_picker(ui, document);
        if self.source.is_none() {
            ui.label("Place a video clip beneath this graphic covering its entire span.");
            if !self.saved.timeline_tracks.is_empty() {
                ui.weak("Or open Saved tracks to attach a path tracked earlier.");
            }
            return;
        }
        ui.set_min_height(height);
        self.motion_controls(ui);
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
        let replace = ui.checkbox(
            &mut self.replace,
            format!("Replace existing {} keys", motion_channels(self.motion)),
        );
        crate::mixer_ui::record_strip_rect("motion_track_replace", replace.rect);
        replace.on_hover_text(
            "Replace fine position keys and any selected fine scale and rotation keys, including their automatic timing.",
        );
        self.save_controls(ui, document);
        ui.weak(if self.motion == TrackMotion::Position {
            "The graphic keeps its starting placement and follows the subject's movement."
        } else {
            "Choose an asymmetric feature. The graphic and its offset follow changes from the first frame."
        });
    }

    fn save_controls(&mut self, ui: &mut egui::Ui, document: &Document) {
        ui.horizontal(|ui| {
            let save = ui.checkbox(&mut self.save, "Save as project track");
            crate::mixer_ui::record_strip_rect("motion_track_save", save.rect);
            if save.changed() {
                self.error = None;
                if self.save && self.save_name.trim().is_empty() {
                    self.save_name = saved::default_name(document);
                }
            }
            save.on_hover_text(
                "Keep this path in the project. Other clips, masks and colour windows can follow it later without tracking again.",
            );
            if self.save {
                let name = ui.add(
                    egui::TextEdit::singleline(&mut self.save_name)
                        .hint_text("Track name")
                        .desired_width(ui.available_width().max(80.0)),
                );
                if name.changed() {
                    self.error = None;
                }
                crate::mixer_ui::record_strip_rect("motion_track_save_name", name.rect);
            }
        });
    }

    fn checked_save_name(
        &self,
        document: &Document,
        graphic: ClipId,
    ) -> Result<Option<&str>, String> {
        if !self.save {
            return Ok(None);
        }
        let name = self.save_name.trim();
        shared::check_save(document, name, graphic, self.motion)?;
        Ok(Some(name))
    }

    fn source_picker(&mut self, ui: &mut egui::Ui, document: &Document) {
        let previous = self.source;
        let label = |source| clip_label(document, source);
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

    fn motion_controls(&mut self, ui: &mut egui::Ui) {
        let previous = self.motion;
        let mut scale = self.motion.scale();
        let mut rotation = self.motion.rotation();
        ui.horizontal_wrapped(|ui| {
            ui.label("Track position");
            let scale = ui.checkbox(&mut scale, "Scale");
            crate::mixer_ui::record_strip_rect("motion_track_scale", scale.rect);
            scale.on_hover_text("Follow changes in the subject's size from the first frame.");
            let rotation = ui.checkbox(&mut rotation, "Rotation");
            crate::mixer_ui::record_strip_rect("motion_track_rotation", rotation.rect);
            rotation
                .on_hover_text("Follow turns from the first frame. Positive angles are clockwise.");
        });
        self.motion = match (scale, rotation) {
            (false, false) => TrackMotion::Position,
            (true, false) => TrackMotion::PositionScale,
            (false, true) => TrackMotion::PositionRotation,
            (true, true) => TrackMotion::PositionScaleRotation,
        };
        if self.motion != previous {
            self.replace = false;
            self.error = None;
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
        if let Some(tracked) = self.review_track() {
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
        if let Some(tracked) = self.review_track() {
            let found = recovered_frames(&tracked.plan.samples, &tracked.args.corrections);
            recovery_button(ui, &found, &mut self.frame);
        }
        if let Some(tracked) = self.review_track()
            && let Some(pose) = tracked.plan.pose_at(self.frame)
        {
            let details = motion_details(self.motion, pose);
            if self.ready(tracked.args.graphic_clip) {
                ui.weak(details)
                    .on_hover_text("Relative to the starting box. Positive rotation is clockwise.");
            } else {
                ui.colored_label(color::STATUS_WARNING, format!("Previous path · {details}"));
            }
        }
        ui.weak(if self.frame == self.first && self.motion != TrackMotion::Position {
            "Click or drag a box inside a distinctive detail. Leave out the background."
        } else if self.frame == self.first {
            "Click the subject to set its starting box. Drag to draw a box."
        } else if self.motion.scale() || self.motion.rotation() {
            "Click or drag to correct the centre. Track again to re-estimate the selected motion."
        } else {
            "Centre the box on the same feature. Click or drag to correct this frame."
        });
    }

    fn picture(&mut self, ui: &mut egui::Ui) {
        let Some((image, response)) = self.picture_well(ui) else {
            return;
        };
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

    fn picture_well(&mut self, ui: &mut egui::Ui) -> Option<(egui::Rect, egui::Response)> {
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
            return None;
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
        Some((image, response))
    }

    fn paint_overlay(&self, ui: &egui::Ui, rect: egui::Rect) {
        let painter = ui.painter().with_clip_rect(rect);
        if let Some(tracked) = self.review_track() {
            paint_path(&painter, rect, &tracked.plan.samples);
            paint_recoveries(
                &painter,
                rect,
                &tracked.plan.samples,
                &tracked.args.corrections,
            );
        }
        paint_corrections(&painter, rect, &self.corrections);
        if let Some(pose) = self.box_at() {
            let arrow = self.motion.rotation()
                && (self.frame == self.first || self.review_track().is_some());
            paint_box(&painter, rect, pose, self.box_size, arrow);
        }
    }

    fn review_track(&self) -> Option<&Tracked> {
        let track = self.tracked.as_ref()?;
        let args = &track.args;
        (self.revision == Some(args.expected_revision)
            && self.source == Some(args.source_clip)
            && self.center == Some(args.center)
            && self.box_size == args.box_size
            && self.motion == args.motion)
            .then_some(track)
    }

    fn box_at(&self) -> Option<SubjectPose> {
        if let Some(track) = self.review_track() {
            let mut pose = track.plan.pose_at(self.frame)?;
            if self.corrections != track.args.corrections
                && let Some(pick) = self.corrections.iter().find(|c| c.frame == self.frame)
                && !track.args.corrections.contains(pick)
            {
                pose.center = pick.center;
            }
            return Some(pose);
        }
        let center = if self.frame == self.first {
            self.center
        } else {
            self.corrections
                .iter()
                .find(|correction| correction.frame == self.frame)
                .map(|correction| correction.center)
        }?;
        Some(SubjectPose::initial(center))
    }

    fn set_center(&mut self, center: [u16; 2]) {
        if self.frame == self.first {
            self.center = Some(center);
        } else if self.center.is_some()
            && self.first < self.frame
            && self.frame <= self.last
            && let Err(error) = insert_correction(&mut self.corrections, self.frame, center)
        {
            self.error = Some(error);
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
        correction_chips(
            ui,
            &mut self.corrections,
            &mut self.frame,
            "motion-track-corrections",
        );
    }

    fn path_details(&mut self, ui: &mut egui::Ui) {
        let Some(tracked) = self.review_track() else {
            if self.tracked.is_some() {
                ui.weak("Settings changed. Track again to review the updated motion.");
            }
            return;
        };
        if !self.ready(tracked.args.graphic_clip) {
            ui.weak("Previous path shown. Track again to include your changes.");
        }
        let carried = tracked
            .plan
            .samples
            .iter()
            .filter(|s| s.pose_carried)
            .map(|s| s.frame.0.to_string())
            .collect::<Vec<_>>();
        if !carried.is_empty() {
            let unit = if carried.len() == 1 {
                "frame"
            } else {
                "frames"
            };
            ui.colored_label(
                color::STATUS_WARNING,
                format!(
                    "Size and angle carried over at {unit} {}. Centre the box on the same detail or shrink it to exclude the background, then track again.",
                    carried.join(", ")
                ),
            );
        }
        let held = tracked
            .plan
            .samples
            .iter()
            .filter(|sample| sample.held)
            .count();
        let found = recovered_frames(&tracked.plan.samples, &tracked.args.corrections).len();
        ui.colored_label(
            color::ACCENT,
            format!(
                "{} samples · {held} held{}",
                tracked.plan.samples.len(),
                found_again(found)
            ),
        );
        if held > 0 {
            ui.colored_label(color::STATUS_WARNING, "Yellow samples hold the last trusted motion. Select one and click the subject to correct it.");
        }
        self.frame = sample_list(
            ui,
            "motion-track-samples",
            &tracked.plan.samples,
            &tracked.args.corrections,
            tracked.args.motion,
            self.first,
            self.frame,
        );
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
        ui.scope(|ui| {
            ui.set_min_height(ui.text_style_height(&egui::TextStyle::Body) * 2.0);
            if let Some(error) = &self.error {
                egui::ScrollArea::vertical()
                    .id_salt("motion-track-error")
                    .max_height(54.0)
                    .show(ui, |ui| {
                        ui.colored_label(color::STATUS_DANGER, error);
                    });
            } else if self.worker.is_none() {
                match self.mode {
                    Mode::New => self.new_status(ui, document, graphic),
                    Mode::Saved => self.saved_status(ui),
                }
            }
            self.progress(ui);
        });
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let available = self.worker.is_none() && !WORKER_RUNNING.load(Ordering::Acquire);
            let apply = match self.mode {
                Mode::New => self.new_buttons(ui, document, analysis, graphic, available),
                Mode::Saved => self.saved_buttons(ui, document, analysis, available),
            };
            if apply {
                action = Action::Apply;
            }
            if ui.button("Cancel").clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    fn new_status(&self, ui: &mut egui::Ui, document: &Document, graphic: ClipId) {
        let save_name = self.checked_save_name(document, graphic);
        if let Err(error) = save_name {
            ui.colored_label(color::STATUS_WARNING, error);
        } else if let Some(tracked) = &self.tracked
            && self.ready(graphic)
        {
            if tracked
                .plan
                .samples
                .iter()
                .any(|sample| sample.pose_carried)
            {
                ui.colored_label(
                    color::STATUS_WARNING,
                    "Review the flagged corrections before applying.",
                );
            } else if let Ok(Some(name)) = save_name {
                ui.colored_label(
                    color::STATUS_SUCCESS,
                    format!(
                        "Ready to apply and save “{}” · one undo step",
                        saved::display_name(name)
                    ),
                );
            } else {
                ui.colored_label(color::STATUS_SUCCESS, "Ready to apply · one undo step");
            }
        } else if !WORKER_RUNNING.load(Ordering::Acquire) {
            ui.weak("Review the track before applying editable motion keys.");
        }
    }

    fn progress(&self, ui: &mut egui::Ui) {
        let Some(worker) = &self.worker else {
            if WORKER_RUNNING.load(Ordering::Acquire) {
                ui.weak("Waiting for the previous worker to finish cancelling…");
            }
            return;
        };
        ui.horizontal(|ui| {
            ui.spinner();
            let (label, total) = match &worker.request {
                _ if worker.progress.is_cancelled() => {
                    ui.label("Cancelling…");
                    return;
                }
                Request::Preview(_) => {
                    ui.label("Loading source frame…");
                    return;
                }
                Request::Track(_) => ("Tracking subject", self.sample_count()),
                Request::Correct(key) => ("Re-tracking saved path", saved::correct_samples(key)),
            };
            ui.label(format!(
                "{label} · {} of {total} samples",
                worker.progress.completed()
            ));
            if ui.small_button("Stop tracking").clicked() {
                worker.progress.cancel();
            }
        });
    }

    fn new_buttons(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        analysis: &Arc<dyn Analysis>,
        graphic: ClipId,
        available: bool,
    ) -> bool {
        let save_error = self.checked_save_name(document, graphic).err();
        let can_save = save_error.is_none();
        let start = ui.add_enabled(
            available && can_save && self.args(graphic).is_some() && self.sample_count() <= 120,
            egui::Button::new(if self.tracked.is_some() {
                "Track again"
            } else {
                "Track subject"
            }),
        );
        crate::mixer_ui::record_strip_rect("motion_track_start", start.rect);
        if let Some(reason) = save_error {
            start.on_disabled_hover_text(reason);
        } else if start.clicked() {
            self.error = None;
            if let Some(args) = self.args(graphic) {
                self.launch(Request::Track(args), document, analysis, ui.ctx());
            }
        }
        let apply = ui.add_enabled(
            self.ready(graphic) && self.worker.is_none() && can_save,
            egui::Button::new("Apply"),
        );
        crate::mixer_ui::record_strip_rect("motion_plan_apply", apply.rect);
        if !apply.clicked() {
            return false;
        }
        match self.stage_new(document, graphic) {
            Ok(staged) => {
                self.staged = Some(staged);
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn stage_new(&self, document: &Document, graphic: ClipId) -> Result<Staged, String> {
        let tracked = self
            .tracked
            .as_ref()
            .filter(|_| self.ready(graphic) && self.worker.is_none())
            .ok_or("Track again before applying.")?;
        let operations = match self.checked_save_name(document, graphic)? {
            None => tracked.plan.operations.clone(),
            Some(name) => shared::save(
                document,
                tracked.args.expected_revision,
                name,
                &tracked.args,
                &tracked.plan,
            )?,
        };
        Ok(Staged {
            revision: tracked.args.expected_revision,
            operations,
        })
    }

    pub(super) fn take_apply(
        &mut self,
        revision: TimelineRevision,
    ) -> Option<(TimelineRevision, Vec<Operation>)> {
        let staged = self.staged.take()?;
        (self.revision == Some(revision) && staged.revision == revision)
            .then_some((staged.revision, staged.operations))
    }
}

fn insert_correction(
    corrections: &mut Vec<Correction>,
    frame: TimeCode,
    center: [u16; 2],
) -> Result<(), String> {
    match corrections.binary_search_by_key(&frame, |correction| correction.frame) {
        Ok(index) => corrections[index].center = center,
        Err(index) if corrections.len() < 16 => {
            corrections.insert(index, Correction { frame, center });
        }
        Err(_) => {
            return Err("Up to 16 corrections. Delete a correction before adding another.".into());
        }
    }
    Ok(())
}

fn correction_chips(
    ui: &mut egui::Ui,
    corrections: &mut Vec<Correction>,
    frame: &mut TimeCode,
    salt: &str,
) {
    if corrections.is_empty() {
        return;
    }
    ui.weak(format!(
        "Corrections ({}/16) · select a frame to inspect",
        corrections.len()
    ));
    let mut remove = None;
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .max_height(72.0)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (index, correction) in corrections.iter().enumerate() {
                    ui.push_id(correction.frame.0, |ui| {
                        if ui
                            .selectable_label(
                                *frame == correction.frame,
                                format!("Frame {}", correction.frame.0),
                            )
                            .clicked()
                        {
                            *frame = correction.frame;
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
        corrections.remove(index);
    }
}

fn next_frame(frames: &[TimeCode], after: TimeCode) -> Option<TimeCode> {
    frames
        .iter()
        .find(|&&frame| frame > after)
        .or(frames.first())
        .copied()
}

/// Jump between the frames where the tracker found the subject by itself.
fn recovery_button(ui: &mut egui::Ui, found: &[TimeCode], frame: &mut TimeCode) {
    let Some(next) = next_frame(found, *frame) else {
        return;
    };
    let button = ui.small_button("Next recovery");
    crate::mixer_ui::record_strip_rect("motion_track_next_recovery", button.rect);
    if button.clicked() {
        *frame = next;
    }
}

fn found_again(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => " · found again once".into(),
        _ => format!(" · found again {count} times"),
    }
}

fn sample_list(
    ui: &mut egui::Ui,
    salt: &str,
    samples: &[Sample],
    corrections: &[Correction],
    motion: TrackMotion,
    first: TimeCode,
    mut frame: TimeCode,
) -> TimeCode {
    let found = recovered_frames(samples, corrections);
    ui.collapsing("Inspect samples", |ui| {
        egui::ScrollArea::vertical()
            .id_salt(salt)
            .max_height(100.0)
            .show(ui, |ui| {
                for sample in samples {
                    let confidence = f64::from(sample.confidence) / 100.0;
                    let corrected = corrections.iter().any(|c| c.frame == sample.frame);
                    let status = if sample.held {
                        "held".into()
                    } else if sample.frame == first {
                        "starting box".into()
                    } else if sample.pose_carried {
                        format!("correction · carried over · {confidence:.0}% match")
                    } else if corrected && motion == TrackMotion::Position {
                        "correction".into()
                    } else if corrected {
                        format!("correction · {confidence:.0}% match")
                    } else if found.contains(&sample.frame) {
                        format!("found again · {confidence:.0}% match")
                    } else {
                        format!("confidence {confidence:.0}%")
                    };
                    if ui
                        .selectable_label(
                            frame == sample.frame,
                            format!(
                                "Frame {} · {} · {status}",
                                sample.frame.0,
                                motion_details(motion, sample.into()),
                            ),
                        )
                        .clicked()
                    {
                        frame = sample.frame;
                    }
                }
            });
    });
    frame
}

fn paint_path(painter: &egui::Painter, rect: egui::Rect, samples: &[Sample]) {
    let tint = |sample: &Sample| {
        if sample.held {
            color::STATUS_WARNING
        } else {
            color::ACCENT
        }
    };
    for pair in samples.windows(2) {
        painter.line_segment(
            [point(rect, pair[0].center), point(rect, pair[1].center)],
            egui::Stroke::new(1.5, tint(&pair[1])),
        );
    }
    for sample in samples {
        painter.circle_filled(point(rect, sample.center), 2.5, tint(sample));
    }
}

fn paint_recoveries(
    painter: &egui::Painter,
    rect: egui::Rect,
    samples: &[Sample],
    corrections: &[Correction],
) {
    let found = recovered_frames(samples, corrections);
    for sample in samples.iter().filter(|s| found.contains(&s.frame)) {
        painter.circle_stroke(
            point(rect, sample.center),
            5.0,
            egui::Stroke::new(2.0, color::ACCENT),
        );
    }
}

fn paint_corrections(painter: &egui::Painter, rect: egui::Rect, corrections: &[Correction]) {
    for correction in corrections {
        painter.circle_stroke(
            point(rect, correction.center),
            5.0,
            egui::Stroke::new(2.0, color::STATUS_SUCCESS),
        );
    }
}

fn paint_box(
    painter: &egui::Painter,
    rect: egui::Rect,
    pose: SubjectPose,
    box_size: [u16; 2],
    arrow: bool,
) {
    let center = point(rect, pose.center);
    let size = egui::vec2(
        rect.width() * f32::from(box_size[0]) / 10_000.0,
        rect.height() * f32::from(box_size[1]) / 10_000.0,
    ) * (f32::from_f64(f64::from(pose.scale_basis_points)) / 10_000.0);
    let rotation = egui::emath::Rot2::from_angle(
        (f32::from_f64(f64::from(pose.rotation_centidegrees)) / 100.0).to_radians(),
    );
    let corners = [
        egui::vec2(-0.5, -0.5),
        egui::vec2(0.5, -0.5),
        egui::vec2(0.5, 0.5),
        egui::vec2(-0.5, 0.5),
    ]
    .map(|corner| center + rotation * (size * corner));
    let stroke = egui::Stroke::new(2.0, color::STATUS_SUCCESS);
    painter.add(egui::Shape::closed_line(corners.to_vec(), stroke));
    if arrow {
        painter.arrow(center, rotation * egui::vec2(0.0, -size.y * 0.5), stroke);
    }
    painter.circle_filled(center, 3.0, color::STATUS_SUCCESS);
}

fn motion_channels(motion: TrackMotion) -> &'static str {
    match motion {
        TrackMotion::Position => "Position X / Y",
        TrackMotion::PositionScale => "Position X / Y and Scale",
        TrackMotion::PositionRotation => "Position X / Y and Rotation",
        TrackMotion::PositionScaleRotation => "Position X / Y, Scale and Rotation",
    }
}

fn motion_details(motion: TrackMotion, pose: SubjectPose) -> String {
    let SubjectPose {
        center,
        scale_basis_points: scale,
        rotation_centidegrees: rotation,
    } = pose;
    let mut details = format!(
        "Position {:.2}% / {:.2}%",
        f64::from(center[0]) / 100.0,
        f64::from(center[1]) / 100.0,
    );
    if motion.scale() {
        let _ = write!(details, " · Scale {:.2}%", f64::from(scale) / 100.0);
    }
    if motion.rotation() {
        let _ = write!(details, " · Rotation {:+.2}°", f64::from(rotation) / 100.0);
    }
    details
}

fn default_step(duration: i64) -> u16 {
    u16::try_from((duration.saturating_sub(2) / 100 + 1).clamp(1, 120)).expect("bounded step")
}

fn clip_label(document: &Document, clip: ClipId) -> String {
    document
        .clip(clip)
        .and_then(|clip| document.asset(clip.asset))
        .map_or_else(
            || format!("Clip {clip}"),
            |asset| {
                format!(
                    "{} · clip {clip}",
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
    let size = [0, 1].map(|axis| first[axis].abs_diff(last[axis]).clamp(200, 5000));
    let center = [0, 1].map(|axis| {
        let half = size[axis].div_ceil(2);
        first[axis].midpoint(last[axis]).clamp(half, 10_000 - half)
    });
    (center, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_agent::tracked_graphics::Sample;
    use kinewright_core::{CompositeId, MotionFollower, MotionTrack, TrackId};

    pub(super) const GRAPHIC: ClipId = ClipId(1);
    pub(super) const REVISION: TimelineRevision = TimelineRevision(9);

    #[test]
    fn dragging_to_an_edge_keeps_the_rounded_box_inside_the_picture() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(384.0, 216.0));
        let start = egui::pos2(65.0, 65.0);
        for (a, b) in [(start, rect.min), (rect.min, start)] {
            assert_eq!(selection_box(rect, a, b), ([847, 1505], [1693, 3009]));
        }
    }

    pub(super) fn controls() -> Controls {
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

    pub(super) fn sample(frame: i64, held: bool, pose_carried: bool) -> Sample {
        Sample {
            frame: TimeCode(frame),
            center: [3000, 4000],
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
            confidence: 9000,
            held,
            pose_carried,
        }
    }

    pub(super) fn track_with_hold_and_carry(followers: Vec<MotionFollower>) -> MotionTrack {
        MotionTrack {
            timeline: CompositeId(0),
            source_clip: Some(ClipId(2)),
            source_signature: "0".repeat(64),
            center: [3000, 4000],
            box_size: [1500; 2],
            step_frames: 50,
            corrections: Vec::new(),
            motion: TrackMotion::PositionScale,
            samples: vec![
                sample(50, false, false),
                sample(100, true, false),
                sample(150, false, true),
            ],
            followers,
        }
    }

    pub(super) fn plan() -> GraphicPlan {
        GraphicPlan {
            samples: vec![Sample {
                frame: TimeCode(50),
                center: [3000, 4000],
                scale_basis_points: 10_000,
                rotation_centidegrees: 0,
                confidence: 10_000,
                held: false,
                pose_carried: false,
            }],
            operations: vec![Operation::MoveClip {
                clip: GRAPHIC,
                to_track: TrackId(3),
                to: TimeCode(50),
            }],
        }
    }

    fn posed_plan() -> GraphicPlan {
        let mut plan = plan();
        plan.samples.push(Sample {
            frame: TimeCode(150),
            center: [5000, 5000],
            scale_basis_points: 20_000,
            rotation_centidegrees: 9000,
            confidence: 9500,
            held: false,
            pose_carried: false,
        });
        plan
    }

    pub(super) fn pending(controls: &mut Controls, request: Request) -> mpsc::SyncSender<Reply> {
        let (send, receive) = mpsc::sync_channel(1);
        controls.worker = Some(Worker {
            request,
            progress: Arc::new(TrackingProgress::default()),
            receive,
        });
        send
    }

    fn apply(
        controls: &mut Controls,
        revision: TimelineRevision,
    ) -> Option<(TimelineRevision, Vec<Operation>)> {
        if let Ok(staged) = controls.stage_new(&Document::default(), GRAPHIC) {
            controls.staged = Some(staged);
        }
        controls.take_apply(revision)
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
        assert!(apply(&mut controls, TimelineRevision(10)).is_none());
        controls.replace = true;
        assert!(controls.review_track().is_some());
        assert!(apply(&mut controls, REVISION).is_none());
        controls.replace = false;
        controls.step += 1;
        assert!(controls.review_track().is_some());
        assert!(apply(&mut controls, REVISION).is_none());
        controls.step -= 1;
        controls.frame = TimeCode(75);
        controls.set_center([6000, 7000]);
        assert!(apply(&mut controls, REVISION).is_none());
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan: plan(),
        });
        assert_eq!(
            apply(&mut controls, REVISION),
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
        assert!(apply(&mut controls, REVISION).is_none());
    }

    #[test]
    fn motion_changes_reject_pending_results_and_applied_plans() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        let args = controls.args(GRAPHIC).unwrap();
        controls.tracked = Some(Tracked {
            args: args.clone(),
            plan: posed_plan(),
        });
        let send = pending(&mut controls, Request::Track(args));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        controls.motion = TrackMotion::PositionScaleRotation;
        controls.frame = TimeCode(100);
        assert!(!controls.ready(GRAPHIC));
        assert!(controls.box_at().is_none());
        controls.cancel_stale(GRAPHIC);
        assert!(progress.is_cancelled());
        send.send(Reply::Track(Ok(posed_plan()))).unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(apply(&mut controls, REVISION).is_none());
    }

    #[test]
    fn pending_corrections_keep_the_review_path_and_box_orientation_but_block_apply() {
        let mut controls = controls();
        controls.motion = TrackMotion::PositionScaleRotation;
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan: posed_plan(),
        });
        controls.frame = TimeCode(100);
        assert_eq!(
            controls.box_at(),
            Some(SubjectPose {
                center: [4000, 4500],
                scale_basis_points: 15_000,
                rotation_centidegrees: 4500
            })
        );
        controls.set_center([6000, 7000]);
        assert_eq!(
            controls.box_at(),
            Some(SubjectPose {
                center: [6000, 7000],
                scale_basis_points: 15_000,
                rotation_centidegrees: 4500
            })
        );
        assert!(apply(&mut controls, REVISION).is_none());
        controls.frame = TimeCode(125);
        assert_eq!(controls.box_at(), posed_plan().pose_at(controls.frame));
        controls.set_center([5800, 6800]);
        assert!(controls.review_track().is_some());
        assert!(!controls.ready(GRAPHIC));
        controls.frame = controls.first;
        assert_eq!(controls.box_at(), Some(SubjectPose::initial([3000, 4000])));
        assert_eq!(controls.box_size, [1500; 2]);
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

    pub(super) fn paint_ui(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut paint: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        ctx.run_ui(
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
                paint(ui);
            },
        )
    }

    fn paint_picture(
        ctx: &egui::Context,
        controls: &mut Controls,
        events: Vec<egui::Event>,
    ) -> egui::Rect {
        let _ = crate::mixer_ui::take_strip_rects();
        let _ = paint_ui(ctx, events, |ui| controls.picture(ui));
        crate::mixer_ui::take_strip_rects()
            .into_iter()
            .find(|(name, _)| name == "motion_track_preview")
            .unwrap()
            .1
    }

    pub(super) fn pointer(position: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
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
    fn motion_toggles_select_each_channel_combination_and_reset_replace_consent() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        assert_eq!(
            controls.args(GRAPHIC).unwrap().motion,
            TrackMotion::Position
        );
        for (name, expected) in [
            ("motion_track_scale", TrackMotion::PositionScale),
            ("motion_track_rotation", TrackMotion::PositionScaleRotation),
            ("motion_track_scale", TrackMotion::PositionRotation),
            ("motion_track_rotation", TrackMotion::Position),
        ] {
            controls.replace = true;
            let _ = crate::mixer_ui::take_strip_rects();
            let _ = paint_ui(&ctx, Vec::new(), |ui| controls.motion_controls(ui));
            assert!(controls.replace);
            let rect = crate::mixer_ui::take_strip_rects()
                .into_iter()
                .find(|(id, _)| id == name)
                .unwrap()
                .1;
            for pressed in [true, false] {
                let _ = paint_ui(&ctx, pointer(rect.center(), pressed), |ui| {
                    controls.motion_controls(ui);
                });
            }
            assert_eq!(controls.args(GRAPHIC).unwrap().motion, expected);
            assert!(!controls.replace);
        }
        controls.motion = TrackMotion::PositionScaleRotation;
        controls.reset_selection();
        assert_eq!(controls.motion, TrackMotion::Position);
    }

    #[test]
    fn correcting_position_keeps_held_frames_available_until_retracking() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        let mut plan = plan();
        plan.samples.push(Sample {
            frame: controls.last,
            held: true,
            confidence: 0,
            ..plan.samples[0].clone()
        });
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan,
        });
        controls.frame = TimeCode(100);
        controls.set_center([5000, 5000]);
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.scrubber(ui));
        let next = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Next held frame" => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        for pressed in [true, false] {
            let _ = paint_ui(&ctx, pointer(next, pressed), |ui| controls.scrubber(ui));
        }
        assert_eq!(controls.frame, controls.last);
        assert!(apply(&mut controls, REVISION).is_none());
    }

    #[test]
    fn scrub_readout_uses_interpolated_pose_and_only_selected_channels() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.frame = TimeCode(100);
        for (motion, expected) in [
            (TrackMotion::Position, "Position 40.00% / 45.00%"),
            (
                TrackMotion::PositionScale,
                "Position 40.00% / 45.00% · Scale 150.00%",
            ),
            (
                TrackMotion::PositionRotation,
                "Position 40.00% / 45.00% · Rotation +45.00°",
            ),
            (
                TrackMotion::PositionScaleRotation,
                "Position 40.00% / 45.00% · Scale 150.00% · Rotation +45.00°",
            ),
        ] {
            controls.motion = motion;
            controls.tracked = Some(Tracked {
                args: controls.args(GRAPHIC).unwrap(),
                plan: posed_plan(),
            });
            let output = paint_ui(&ctx, Vec::new(), |ui| controls.scrubber(ui));
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == expected)
            }));
        }
        controls.step = 2;
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.scrubber(ui));
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.starts_with("Previous path · Position "))
        }));
    }

    #[test]
    fn preview_rotates_scaled_box_clockwise_in_picture_pixels_and_points_its_top() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.motion = TrackMotion::PositionScaleRotation;
        controls.frame = TimeCode(150);
        controls.box_size = [2000, 1000];
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan: posed_plan(),
        });
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0));
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.paint_overlay(ui, rect));
        let corners = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Path(path) if path.closed => Some(&path.points),
                _ => None,
            })
            .unwrap();
        assert_eq!(corners.len(), 4);
        for (actual, expected) in corners.iter().zip([
            egui::pos2(220.0, 20.0),
            egui::pos2(220.0, 180.0),
            egui::pos2(180.0, 180.0),
            egui::pos2(180.0, 20.0),
        ]) {
            assert!(actual.distance(expected) < 0.001);
        }
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::LineSegment { points, .. }
                if points[0].distance(egui::pos2(200.0, 100.0)) < 0.001
                    && points[1].distance(egui::pos2(220.0, 100.0)) < 0.001)
        }));
        controls.step = 2;
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.paint_overlay(ui, rect));
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Path(path) if path.closed && path.points == *corners)
        }));
        controls.motion = TrackMotion::Position;
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.paint_overlay(ui, rect));
        assert!(
            !output
                .shapes
                .iter()
                .any(|shape| { matches!(&shape.shape, egui::Shape::Path(path) if path.closed) })
        );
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

    pub(super) fn click(
        ctx: &egui::Context,
        name: &str,
        mut paint: impl FnMut(&mut egui::Ui),
    ) -> bool {
        let _ = crate::mixer_ui::take_strip_rects();
        let _ = paint_ui(ctx, Vec::new(), &mut paint);
        let Some((_, rect)) = crate::mixer_ui::take_strip_rects()
            .into_iter()
            .find(|(id, _)| id == name)
        else {
            return false;
        };
        for pressed in [true, false] {
            let _ = paint_ui(ctx, pointer(rect.center(), pressed), &mut paint);
        }
        true
    }

    pub(super) fn painted(output: &egui::FullOutput, wanted: impl Fn(&str) -> bool) -> bool {
        output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if wanted(&text.galley.job.text))
        })
    }

    #[test]
    fn next_recovery_visits_only_places_the_tracker_found_and_wraps() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.corrections = vec![Correction {
            frame: TimeCode(80),
            center: [3000, 4000],
        }];
        let mut plan = plan();
        plan.samples = [
            (50, false),
            (60, true),
            (70, false),
            (75, true),
            (80, false),
            (90, true),
            (100, false),
        ]
        .map(|(frame, held)| sample(frame, held, false))
        .into();
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan,
        });
        for expected in [70, 100, 70] {
            assert!(click(&ctx, "motion_track_next_recovery", |ui| {
                controls.scrubber(ui);
            }));
            assert_eq!(controls.frame, TimeCode(expected));
        }
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.path_details(ui));
        assert!(painted(&output, |text| {
            text == "7 samples · 3 held · found again 2 times"
        }));
    }

    #[test]
    fn saved_tracks_stay_reachable_without_an_eligible_source() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.source = None;
        controls.saved.timeline_tracks =
            vec![("Face".into(), track_with_hold_and_carry(Vec::new()))];
        let output = paint_ui(&ctx, Vec::new(), |ui| {
            controls.mode_picker(ui);
            controls.new_panel(ui, &Document::default(), 120.0);
        });
        assert!(painted(&output, |text| text == "Saved tracks · 1"));
        assert!(painted(&output, |text| text.starts_with("Or open Saved tracks")));
        controls.error = Some("old".into());
        assert!(click(&ctx, "motion_track_mode_saved", |ui| controls
            .mode_picker(ui)));
        assert_eq!(controls.mode, Mode::Saved);
        assert!(controls.error.is_none());
    }

    #[test]
    fn mode_switches_stop_the_other_modes_track_request() {
        let mut controls = controls();
        let args = controls.args(GRAPHIC).unwrap();
        let _send = pending(&mut controls, Request::Track(args));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        controls.cancel_stale(GRAPHIC);
        assert!(!progress.is_cancelled());
        controls.mode = Mode::Saved;
        controls.cancel_stale(GRAPHIC);
        assert!(progress.is_cancelled());
    }

    #[test]
    fn save_reports_an_existing_link_or_full_project_before_tracking() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        controls.save = true;
        controls.save_name = "New track".into();
        let mut document = Document::default();
        let link = MotionFollower {
            clip: GRAPHIC,
            effect: kinewright_core::EffectId(1),
            target: kinewright_core::MotionTarget::Graphic {
                motion: TrackMotion::Position,
            },
            signature: "1".repeat(64),
        };
        document
            .motion_tracks
            .insert("Face".into(), track_with_hold_and_carry(vec![link]));
        let status =
            |doc: &Document| paint_ui(&ctx, Vec::new(), |ui| controls.new_status(ui, doc, GRAPHIC));
        assert!(painted(&status(&document), |text| text.contains("already follows")));
        document.motion_tracks = (0..MotionTrack::PROJECT_LIMIT)
            .map(|i| (format!("Track {i}"), track_with_hold_and_carry(Vec::new())))
            .collect();
        assert!(painted(&status(&document), |text| text.contains("project is full")));
        controls.save = false;
        assert_eq!(controls.checked_save_name(&document, GRAPHIC), Ok(None));
    }

    #[test]
    fn saving_needs_a_valid_new_name_and_keeps_the_reviewed_path() {
        let ctx = egui::Context::default();
        let mut controls = controls();
        let mut document = Document::default();
        document
            .motion_tracks
            .insert("Track 1".into(), track_with_hold_and_carry(Vec::new()));
        controls.error = Some("old".into());
        controls.tracked = Some(Tracked {
            args: controls.args(GRAPHIC).unwrap(),
            plan: plan(),
        });
        assert!(click(&ctx, "motion_track_save", |ui| controls
            .save_controls(ui, &document)));
        assert!(controls.save);
        assert!(controls.error.is_none());
        assert_eq!(controls.save_name, "Track 2");
        assert!(controls.ready(GRAPHIC));
        for (name, error) in [
            ("   ", "Name the saved track."),
            (
                " Track 1 ",
                "A motion track named ‘Track 1’ already exists.",
            ),
            (
                "bad\tname",
                "Remove control characters from the track name.",
            ),
        ] {
            controls.save_name = name.into();
            assert_eq!(
                controls.stage_new(&document, GRAPHIC).err(),
                Some(error.into())
            );
            let output = paint_ui(&ctx, Vec::new(), |ui| {
                controls.new_status(ui, &document, GRAPHIC);
            });
            assert!(painted(&output, |text| text == error));
        }
        controls.save = false;
        assert_eq!(
            apply(&mut controls, REVISION),
            Some((REVISION, plan().operations))
        );
    }
}
