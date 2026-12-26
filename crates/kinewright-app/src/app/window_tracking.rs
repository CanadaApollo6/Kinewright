//! The Inspector owns a proposal until the person reviews and accepts it.
//! A worker can return pictures and keys, but never has an edit channel.

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

use eframe::egui;
use kinewright_agent::{
    matte_tracking::{self, Proposal, Range},
    tracked_graphics::TrackingProgress,
};
use kinewright_core::{Analysis, Document, MarkerId, Operation, TimeCode, TimelineRevision};

use super::{KinewrightApp, motion_dialog::WorkerPermit};
use crate::{
    inspector_ui::effect_display_name,
    matte_overlay_ui::{
        LayerTransform, MatteFrame, MatteTarget, window_centre_point, window_outline_points,
    },
    selection::Selection,
    theme::color,
};

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct Target {
    session: u64,
    revision: TimelineRevision,
    document: Arc<Document>,
    selection: Selection,
    marker: Option<MarkerId>,
    node: MatteTarget,
    window: u8,
}

impl Target {
    fn current(&self, live: &Self) -> bool {
        // The Arc identifies the open shot view too, even when IDs repeat.
        self.session == live.session
            && self.revision == live.revision
            && Arc::ptr_eq(&self.document, &live.document)
            && self.selection == live.selection
            && self.marker == live.marker
            && self.node == live.node
            && self.window == live.window
    }
}

impl KinewrightApp {
    fn window_target(&self) -> Option<Target> {
        let session = self.focused();
        let node = self.matte_overlay.colour_target()?;
        if session.selected_clip != Some(node.clip)
            || session.ja1_read_only()
            || session.history_pending()
            || session
                .ja1
                .as_ref()
                .is_some_and(crate::ja1_attachment::Ja1Attachment::manual_edits_pending)
            || (session.is_owned() && session.studio.manual_inputs.is_none())
        {
            return None;
        }
        let clip = session.view().clip(node.clip)?;
        let effect = clip
            .effects
            .iter()
            .find(|effect| effect.id == node.effect)?;
        // Off the clip the viewer has no overlay. Start from the same
        // first frame as the tracking range, without extending a held key.
        let duration = session.view().clip_duration(clip).ok()?;
        let local = session.position.checked_sub(clip.timeline_start)?;
        let local = if (TimeCode::ZERO..duration).contains(&local) {
            local
        } else {
            TimeCode::ZERO
        };
        let count =
            kinewright_core::MatteParams::from_effect(&effect.evaluated_at(local)).window_count;
        let window = u8::try_from(self.matte_overlay.selected_window(count)?).ok()?;
        Some(Target {
            session: session.id,
            revision: session.revision,
            document: Arc::clone(session.view()),
            selection: session.selection(),
            marker: session.selected_marker,
            node,
            window,
        })
    }

    pub(crate) fn open_window_tracking(&mut self, node: MatteTarget, window: usize) {
        let Some(target) = self
            .window_target()
            .filter(|target| target.node == node && usize::from(target.window) == window)
        else {
            self.status = self
                .manual_edit_refusal()
                .unwrap_or_else(|| "Window tracking unavailable.".into());
            return;
        };
        if Range::max_span(target.document.resolution) == 0 {
            self.status = "Picture size unavailable for tracking.".into();
            return;
        }
        self.window_tracking = Dialog::new(target, self.program_position());
        if self.window_tracking.is_none() {
            self.status = "Tracking needs at least two frames.".into();
        }
    }

    pub(super) fn show_window_tracking(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.window_tracking.take() else {
            return;
        };
        let Some(mut dialog) = dialog.for_target(self.window_target().as_ref()) else {
            return;
        };
        let mut action = Action::Stay;
        let target = &dialog.target;
        let id = egui::Id::new((
            "track-window",
            target.session,
            target.revision.0,
            target.node.clip.0,
            target.node.effect.0,
            target.window,
        ));
        egui::Window::new(&dialog.title)
            .id(id)
            .collapsible(false)
            .resizable(false)
            .default_width(410.0)
            .show(ctx, |ui| {
                action = dialog.show(ui, || self.focused().analysis());
            });
        match action {
            Action::Stay => self.window_tracking = Some(dialog),
            Action::Discard => {}
            Action::Apply(operations) => self.submit_motion(
                self.focused_project,
                dialog.target.node.clip,
                dialog.target.revision,
                operations,
            ),
        }
    }
}

pub(super) struct Dialog {
    title: String,
    target: Target,
    duration: TimeCode,
    range: Range,
    state: State,
}

enum State {
    Setup,
    Busy(Worker),
    Review(Review),
    Failed(String),
}

struct Worker {
    progress: Arc<TrackingProgress>,
    checking: bool,
    range: Range,
    receive: Receiver<Result<Reply, String>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

enum Reply {
    Review(Proposal),
    Apply(Vec<Operation>),
}

enum Action {
    Stay,
    Apply(Vec<Operation>),
    Discard,
}

impl Dialog {
    // Drop the worker and its private reply queue before polling even a
    // completed source check if the target changed or history is pending.
    fn for_target(self, live: Option<&Target>) -> Option<Self> {
        self.target.current(live?).then_some(self)
    }

    fn new(target: Target, at: TimeCode) -> Option<Self> {
        let clip = target.document.clip(target.node.clip)?;
        let effect = clip
            .effects
            .iter()
            .find(|effect| effect.id == target.node.effect)?;
        let duration = target.document.clip_duration(clip).ok()?;
        let range = Range::suggested(
            duration,
            at.checked_sub(clip.timeline_start)?,
            target.document.resolution,
        )?;
        let title = format!(
            "Track window · {} · W{}",
            effect_display_name(&effect.name),
            target.window
        );
        Some(Self {
            title,
            target,
            duration,
            range,
            state: State::Setup,
        })
    }

    fn launch(&self, analysis: Arc<dyn Analysis>, accepted: Option<Vec<Operation>>) -> State {
        let Some(permit) = WorkerPermit::acquire() else {
            return State::Failed("Another track is running.".into());
        };
        let document = Arc::clone(&self.target.document);
        let node = self.target.node;
        let window = self.target.window;
        let range = self.range;
        let checking = accepted.is_some();
        let progress = Arc::new(TrackingProgress::default());
        let tracking = Arc::clone(&progress);
        let (send, receive) = mpsc::sync_channel(1);
        let result = std::thread::Builder::new()
            .name("kinewright-track-window".into())
            .spawn(move || {
                let reply = if let Some(operations) = accepted {
                    matte_tracking::verify_source(&document, analysis.as_ref(), node.clip)
                        .map(|()| Reply::Apply(operations))
                } else {
                    matte_tracking::plan(
                        &document,
                        analysis.as_ref(),
                        node.clip,
                        node.effect,
                        window,
                        range,
                        &tracking,
                    )
                    .map(Reply::Review)
                };
                drop(permit);
                if !tracking.is_cancelled() {
                    let _ = send.send(reply);
                }
            });
        match result {
            Ok(_) => State::Busy(Worker {
                progress,
                checking,
                range,
                receive,
            }),
            Err(error) => State::Failed(format!("Could not start tracking. {error}")),
        }
    }

    fn poll(&mut self) -> Action {
        let State::Busy(worker) = &self.state else {
            return Action::Stay;
        };
        if self.range != worker.range || worker.progress.is_cancelled() {
            self.state = State::Setup;
            return Action::Stay;
        }
        self.state = match worker.receive.try_recv() {
            Err(TryRecvError::Empty) => return Action::Stay,
            Err(TryRecvError::Disconnected) => State::Failed("Tracking stopped.".into()),
            Ok(Err(reason)) => State::Failed(reason),
            Ok(Ok(Reply::Review(proposal))) => State::Review(Review {
                index: proposal.samples.len() - 1,
                proposal,
                texture: None,
                replace: false,
            }),
            Ok(Ok(Reply::Apply(operations))) => {
                self.state = State::Setup;
                return Action::Apply(operations);
            }
        };
        Action::Stay
    }

    fn range_controls(&mut self, ui: &mut egui::Ui) {
        let range = &mut self.range;
        let before = *range;
        ui.horizontal_wrapped(|ui| {
            ui.label("Clip frames");
            ui.add(egui::DragValue::new(&mut range.first).range(0..=self.duration.0 - 2));
            ui.label("to");
            let last = (range.first + 1)
                ..=self.duration.0.saturating_sub(1).min(
                    range
                        .first
                        .saturating_add(Range::max_span(self.target.document.resolution)),
                );
            range.last = range.last.clamp(*last.start(), *last.end());
            ui.add(egui::DragValue::new(&mut range.last).range(last));
            ui.label("Step");
            let minimum = range.minimum_step(self.target.document.resolution);
            range.step = range.step.max(minimum);
            ui.add(egui::DragValue::new(&mut range.step).range(minimum..=Range::MAX_STEP));
        });
        if before != *range {
            self.state = State::Setup;
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, analysis: impl FnOnce() -> Arc<dyn Analysis>) -> Action {
        ui.add_enabled_ui(!matches!(self.state, State::Busy(_)), |ui| {
            self.range_controls(ui);
        });
        match &mut self.state {
            State::Busy(worker) => {
                ui.ctx().request_repaint_after(Duration::from_millis(60));
                let cancel = ui
                    .horizontal(|ui| {
                        ui.spinner();
                        if worker.checking {
                            ui.label("Checking source…");
                        } else {
                            ui.label(format!(
                                "Tracking {} / {}",
                                worker.progress.completed(),
                                self.range.samples()
                            ));
                        }
                        ui.button("Cancel").clicked()
                    })
                    .inner;
                if cancel {
                    return Action::Discard;
                }
                return self.poll();
            }
            State::Review(review) => {
                review.preview(ui, self.target.document.resolution);
                let count = review.proposal.replaced_keys;
                if count > 0 {
                    let keys = if count == 1 { "key" } else { "keys" };
                    ui.checkbox(
                        &mut review.replace,
                        format!("Replace {count} centre {keys}"),
                    );
                }
                let confirmed = count == 0 || review.replace;
                let (apply, discard) = ui
                    .horizontal(|ui| {
                        (
                            ui.add_enabled(confirmed, egui::Button::new("Apply"))
                                .clicked(),
                            ui.button("Discard").clicked(),
                        )
                    })
                    .inner;
                if discard {
                    return Action::Discard;
                }
                if apply {
                    let operations = std::mem::take(&mut review.proposal.operations);
                    self.state = self.launch(analysis(), Some(operations));
                    ui.ctx().request_repaint();
                }
            }
            State::Failed(_) | State::Setup => {
                if let State::Failed(message) = &self.state {
                    ui.colored_label(color::STATUS_WARNING, message);
                }
                let (start, cancel) = ui
                    .horizontal(|ui| {
                        let start = ui.button("Start tracking").clicked();
                        let cancel = ui.button("Cancel").clicked();
                        ui.colored_label(
                            color::TEXT_MUTED,
                            format!("{} samples", self.range.samples()),
                        );
                        (start, cancel)
                    })
                    .inner;
                if cancel {
                    return Action::Discard;
                }
                if start {
                    self.state = self.launch(analysis(), None);
                    ui.ctx().request_repaint();
                }
            }
        }
        Action::Stay
    }
}

struct Review {
    index: usize,
    proposal: Proposal,
    texture: Option<(usize, egui::TextureHandle)>,
    replace: bool,
}

impl Review {
    #[allow(clippy::cast_precision_loss)]
    fn preview(&mut self, ui: &mut egui::Ui, (width, height): (u32, u32)) {
        let samples = &self.proposal.samples;
        let skipped = samples.iter().filter(|s| s.skipped).count();
        ui.scope(|ui| {
            ui.spacing_mut().slider_width = ui.available_width().min(410.0);
            ui.add(egui::Slider::new(&mut self.index, 0..=samples.len() - 1).show_value(false));
        });
        ui.horizontal_wrapped(|ui| {
            let sample = &samples[self.index];
            ui.label(format!(
                "Frame {} · {:.1}% confidence",
                sample.local,
                f64::from(sample.confidence) / 100.0
            ));
            if sample.skipped {
                ui.colored_label(color::STATUS_WARNING, "Skipped");
            } else if skipped > 0 {
                ui.colored_label(color::STATUS_WARNING, format!("{skipped} skipped"));
            }
        });
        let sample = &samples[self.index];
        let picture = &sample.picture;
        let image = || {
            egui::ColorImage::from_rgba_unmultiplied(
                [picture.width as usize, picture.height as usize],
                &picture.pixels,
            )
        };
        let (index, texture) = self.texture.get_or_insert_with(|| {
            (
                self.index,
                ui.ctx()
                    .load_texture("tracked-window", image(), egui::TextureOptions::LINEAR),
            )
        });
        if *index != self.index {
            texture.set(image(), egui::TextureOptions::LINEAR);
            *index = self.index;
        }
        let aspect = f64::from(width) / f64::from(height);
        let max_height = (ui.ctx().content_rect().height() - 210.0).clamp(90.0, 330.0);
        let size = egui::vec2(width as f32, height as f32);
        let scale = (ui.available_width().min(410.0) / size.x).min(max_height / size.y);
        let rect = ui.image((texture.id(), size * scale)).rect;
        let frame = MatteFrame::new(
            aspect,
            rect,
            LayerTransform {
                scale_x: self.proposal.scale,
                scale_y: self.proposal.scale,
                offset_x: self.proposal.offset[0],
                offset_y: self.proposal.offset[1],
                ..LayerTransform::IDENTITY
            },
        );
        let painter = ui.painter_at(rect);
        let path = samples
            .iter()
            .map(|s| window_centre_point(&s.window, frame))
            .collect();
        painter.add(egui::Shape::line(
            path,
            egui::Stroke::new(1.0, color::TEXT_PRIMARY_64),
        ));
        let tint = if sample.skipped {
            color::STATUS_WARNING
        } else {
            color::ACCENT
        };
        let points = window_outline_points(&sample.window, frame);
        painter.add(egui::Shape::closed_line(
            points,
            egui::Stroke::new(2.0, tint),
        ));
        painter.circle_filled(window_centre_point(&sample.window, frame), 2.5, tint);
    }
}
