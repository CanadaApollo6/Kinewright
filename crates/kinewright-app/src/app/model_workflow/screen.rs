use std::sync::{Arc, mpsc};

use eframe::egui::{self, emath::Numeric};
use kinewright_core::{
    Clip, Command, CompositeId, Document, IncidentSubject, LabelIncident, LegacyMediaGrant,
    MAIN_TIMELINE, MediaError, ModelScreen, Operation, TimeCode, TimelineRevision,
};
use kinewright_media::ModelPartPick;

use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    project::ProjectSession,
    selection::Selection,
    shapes_ui::pressed_at,
};

pub(super) struct Pick {
    session: u64,
    grant: LegacyMediaGrant,
    revision: TimelineRevision,
    view: Arc<Document>,
    selection: Selection,
    at: TimeCode,
    image: egui::Rect,
    state: State,
}

pub(super) type Worker = mpsc::Receiver<Result<Option<ModelPartPick>, MediaError>>;

enum State {
    Pressed,
    Queued((u32, u32)),
    Waiting,
    Selected(ModelPartPick),
}

impl Pick {
    fn press(session: &ProjectSession, image: egui::Rect) -> Option<Self> {
        let (_, grant) = session.model_access().ok()?;
        Some(Self {
            session: session.id,
            grant,
            revision: session.revision,
            view: Arc::clone(session.view()),
            selection: session.selection(),
            at: session.position,
            image,
            state: State::Pressed,
        })
    }

    fn current(&self, session: &ProjectSession) -> bool {
        // The immutable open view also fixes the timeline, resolution and model digest.
        self.session == session.id
            && self.revision == session.revision
            && Arc::ptr_eq(&self.view, session.view())
            && self.selection == session.selection()
            && self.at == session.position
            && !session.history_pending()
            && self.grant.check().is_ok()
            && session
                .model_access()
                .is_ok_and(|(_, grant)| grant == self.grant)
    }

    fn pixel(&self, pointer: egui::Pos2) -> Option<(u32, u32)> {
        if !self.image.is_positive() || !self.image.contains(pointer) {
            return None;
        }
        let relative = (pointer - self.image.min) / self.image.size();
        let pixel = |fraction: f32, span: u32| {
            u32::from_f64((f64::from(fraction) * f64::from(span)).floor())
                .min(span.saturating_sub(1))
        };
        let (width, height) = self.view.resolution;
        Some((pixel(relative.x, width), pixel(relative.y, height)))
    }
}

impl KinewrightApp {
    fn current_model_picture(&self) -> bool {
        self.presenter.bound().is_some_and(|cell| {
            !cell.stale
                && cell.context.is_none()
                && cell.at == self.focused().position
                && cell.stamp.epoch == self.playback.stamp().epoch
        })
    }

    pub(crate) fn model_part_gesture(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        image: egui::Rect,
    ) {
        if !response.enabled()
            || self.manual_edit_refusal().is_some()
            || crate::inspector_ui::is_live_drag(response)
        {
            self.focused_mut().models.cancel_pick();
            return;
        }
        // Check the playback epoch on press. Grabbing the handle can pause
        // and seek to this very frame before release, changing the epoch.
        // The release still checks the pinned view, revision and playhead.
        if let Some(Pick {
            state: State::Pressed,
            image: pressed,
            ..
        }) = &self.focused().models.pick
            && *pressed != image
        {
            self.focused_mut().models.cancel_pick();
        }
        if let Some(origin) = pressed_at(ui, response) {
            self.focused_mut().models.pick = if image.contains(origin)
                && ui.input(|i| i.modifiers.is_none())
                && self.current_model_picture()
            {
                Pick::press(self.focused(), image)
            } else {
                None
            };
        }
        if !response.clicked_by(egui::PointerButton::Primary) {
            return;
        }
        let Some(mut pick) = self.focused_mut().models.pick.take() else {
            return;
        };
        if !matches!(pick.state, State::Pressed) || !pick.current(self.focused()) {
            return;
        }
        let Some(pixel) = response
            .interact_pointer_pos()
            .and_then(|point| pick.pixel(point))
        else {
            return;
        };
        self.hold_the_picture();
        pick.state = State::Queued(pixel);
        self.focused_mut().models.pick = Some(pick);
        self.poll_model_pick(ui.ctx());
    }

    pub(in crate::app) fn poll_model_pick(&mut self, ctx: &egui::Context) {
        let session = self.focused_mut();
        if session
            .models
            .pick
            .as_ref()
            .is_some_and(|pick| !pick.current(session))
        {
            session.models.cancel_pick();
        }
        // A new click replaces the queued request. Finish at most one GPU readback at a time.
        if let Some(rx) = &session.models.picking {
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(250));
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(MediaError::Backend("Model selection stopped.".into()))
                }
                Ok(result) => result,
            };
            session.models.picking = None;
            if let Some(pick) = &mut session.models.pick
                && matches!(pick.state, State::Waiting)
            {
                match result {
                    Ok(Some(part)) => pick.state = State::Selected(part),
                    Ok(None) => session.models.cancel_pick(),
                    Err(error) => {
                        let subject = session
                            .selected_clip
                            .map_or(IncidentSubject::Project, IncidentSubject::Clip);
                        session.models.cancel_pick();
                        self.note_label(LabelIncident::Media, subject, error.to_string());
                    }
                }
                return;
            }
        }
        let Some(pick) = &mut session.models.pick else {
            return;
        };
        let State::Queued(pixel) = pick.state else {
            return;
        };
        let Some(clip) = pick.selection.main else {
            return;
        };
        let view = Arc::clone(&pick.view);
        let at = pick.at;
        pick.state = State::Waiting;
        let Some(media) = session.media().session else {
            session.models.cancel_pick();
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        match self.spawn_media_worker("kinewright-model-pick", move || {
            let _ = tx.send(media.pick_model_part(&view, at, clip, pixel));
            ctx.request_repaint();
        }) {
            Ok(()) => self.focused_mut().models.picking = Some(rx),
            Err(error) => {
                self.focused_mut().models.cancel_pick();
                self.status = error.to_string();
            }
        }
    }

    pub(crate) fn model_screen_controls(&mut self, ui: &mut egui::Ui, clip: &Clip) {
        let session = self.focused();
        let current = clip.content.model_screen();
        if let Some(screen) = current {
            let clear = ui.horizontal_wrapped(|ui| {
                let name = session
                    .document
                    .composite_name(screen.shot)
                    .unwrap_or_default();
                ui.label(format!("{} · {name}", super::part_name(&screen.part)));
                let clear = ui.add_enabled(
                    session.model_access().is_ok(),
                    egui::Button::new("Clear screen").small(),
                );
                record_strip_rect("model_clear", clear.rect);
                clear.clicked()
            });
            if clear.inner {
                self.set_model_screen(clip, None);
                return;
            }
        }
        let Some(pick) = session
            .models
            .pick
            .as_ref()
            .filter(|pick| pick.current(session))
        else {
            return;
        };
        let State::Selected(part) = &pick.state else {
            return;
        };
        let open = session.open_timeline();
        let mut choices = session
            .document
            .composites
            .iter()
            .filter(|shot| {
                open == MAIN_TIMELINE || !session.document.composite_shows(shot.id, open)
            })
            .peekable();
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            if current.is_none_or(|screen| screen.part != part.part) {
                ui.label(super::part_name(&part.part));
            }
            ui.add_enabled_ui(choices.peek().is_some(), |ui| {
                let combo =
                    egui::ComboBox::from_id_salt(("model-shot", session.id, clip.id, &part.part))
                        .selected_text("Show on this part")
                        .show_ui(ui, |ui| {
                            for shot in choices {
                                let selected = current
                                    .is_some_and(|s| s.shot == shot.id && s.part == part.part);
                                let option = ui.selectable_label(selected, &shot.name);
                                record_keyed_rect("model_shot", shot.id.0, option.rect);
                                if option.clicked() && !selected {
                                    chosen = Some(shot.id);
                                }
                            }
                        });
                record_strip_rect("model_show", combo.response.rect);
            });
        });
        if let Some(shot) = chosen {
            self.set_model_screen(clip, Some(shot));
        }
    }

    fn set_model_screen(&mut self, clip: &Clip, shot: Option<CompositeId>) {
        let session = self.focused_mut();
        let mut operations = Vec::new();
        let picked = session.models.pick.take();
        let screen = if let Some(shot) = shot {
            let Some(pick) = picked.filter(|pick| pick.current(session)) else {
                return;
            };
            let State::Selected(part) = pick.state else {
                return;
            };
            if let Some(parts) = part.parts {
                let Some(mut asset) = clip
                    .content
                    .model_asset()
                    .and_then(|id| pick.view.model_asset(id))
                    .cloned()
                else {
                    return;
                };
                asset.parts = Some(parts);
                operations.push(Operation::UpdateModelAsset { asset });
            }
            Some(ModelScreen {
                part: part.part,
                shot,
            })
        } else {
            None
        };
        // Registration belongs to the project. Only the placement belongs to the open shot.
        operations.push(
            Operation::SetModelScreen {
                clip: clip.id,
                screen,
            }
            .inside(session.open_timeline()),
        );
        let command = Command::DoBatchIfRevision {
            expected: session.revision,
            operations,
        };
        if let Err(error) = session.send_manual_to(MAIN_TIMELINE, command, None) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Clip(clip.id),
                "Core stopped while changing the model screen",
            );
        }
    }
}
