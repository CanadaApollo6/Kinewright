//! A draft lives only on the displayed frame. Only Confirm sends an edit.
use eframe::egui::{self, emath::Numeric};
use kinewright_core::{Clip, ClipId, MatchedCamera, MediaError, ModelCamera};
use kinewright_media::{match_model_camera, model_camera_grid};

use super::ModelView;
use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    shapes_ui::{drag_sample, escaped_or_left, pressed_at},
    theme::color,
};

type Point = [f64; 2];
type Line = [Point; 2];

pub(super) struct Match {
    target: ModelView,
    clip: ClipId,
    epoch: u64,
    paused_frame: Option<u64>,
    lines: [Option<Line>; 4],
    active: usize,
    stroke: Option<Stroke>,
    center: Option<Point>,
    editing_center: Option<egui::Id>,
    fit: Option<Result<Fit, String>>,
}

// Escape clears egui focus before the app gets input. Remember whether a
// widget owned the keyboard so it gets to handle Escape before the guides.
#[derive(Default)]
struct KeyboardFocus(bool);

impl egui::plugin::Plugin for KeyboardFocus {
    fn debug_name(&self) -> &'static str {
        "Camera guide keyboard focus"
    }

    fn output_hook(&mut self, ctx: &egui::Context, _: &mut egui::FullOutput) {
        self.0 = ctx.egui_wants_keyboard_input();
    }
}

struct Fit {
    camera: MatchedCamera,
    grid: Vec<Line>,
}

enum Stroke {
    First(Point),
    Drag { fixed: Point, moving: Point },
}

struct Picture {
    image: egui::Rect,
    size: Point,
}

impl Picture {
    fn new(image: egui::Rect, (width, height): (u32, u32)) -> Self {
        Self {
            image,
            size: [f64::from(width), f64::from(height)],
        }
    }

    fn pixels(&self, point: egui::Pos2) -> Point {
        let relative = (self.image.clamp(point) - self.image.min) / self.image.size();
        [
            f64::from(relative.x) * self.size[0],
            f64::from(relative.y) * self.size[1],
        ]
    }

    fn display(&self, [x, y]: Point) -> egui::Pos2 {
        self.image.min
            + self.image.size()
                * egui::vec2(
                    f32::from_f64(x / self.size[0]),
                    f32::from_f64(y / self.size[1]),
                )
    }

    fn grid(&self, painter: &egui::Painter, lines: &[Line]) {
        for line in lines {
            let [a, b] = line.map(|p| self.display(p));
            painter.line_segment(
                [a, b],
                egui::Stroke::new(1., color::ACCENT.gamma_multiply(0.6)),
            );
            record_strip_rect("model_grid", egui::Rect::from_two_pos(a, b));
        }
    }
}

fn pair_color(index: usize) -> egui::Color32 {
    if index < 2 {
        color::ACCENT
    } else {
        color::STATUS_WARNING
    }
}

impl Match {
    fn current(&self, app: &KinewrightApp) -> bool {
        let session = app.focused();
        !app.playing
            && !app.drawing_a_shape()
            && session.viewer_tool.is_none()
            && !app.qc_mask.is_on()
            && self.target.current(session)
            && self.epoch == app.playback.stamp().epoch
            && app.program_picture().is_some()
            && (app.current_model_picture()
                || app.presenter.bound().is_some_and(|cell| {
                    self.paused_frame == Some(cell.frame_id)
                        && cell.at == self.target.at
                        && cell.context.is_none()
                }))
    }

    fn update(&mut self) {
        let [Some(a), Some(b), Some(c), Some(d)] = self.lines else {
            self.fit = None;
            return;
        };
        let doc = &self.target.view;
        let at = self.target.at;
        self.fit = Some(
            match_model_camera(doc, self.clip, at, self.center, [[a, b], [c, d]])
                .and_then(|solved| {
                    let camera = solved.camera;
                    let grid = model_camera_grid(doc, self.clip, at, camera)?;
                    if grid.is_empty() {
                        return Err(MediaError::Backend(
                            "The grid is outside the picture.".into(),
                        ));
                    }
                    Ok(Fit { camera, grid })
                })
                .map_err(|error| match error {
                    MediaError::Backend(reason) => reason,
                    _ => error.to_string(),
                }),
        );
    }

    fn press(&mut self, picture: &Picture, from: egui::Pos2) -> Point {
        if let Some(Stroke::First(point)) = self.stroke {
            return point;
        }
        // While laying out the rectangle, a new edge can start at an existing corner.
        if self.lines[self.active].is_some() {
            for i in (0..4).map(|n| (self.active + n) % 4) {
                if let Some(line) = self.lines[i] {
                    for (end, point) in line.iter().enumerate() {
                        if picture.display(*point).distance(from) <= 9. {
                            self.active = i;
                            return line[1 - end];
                        }
                    }
                }
            }
        }
        picture.pixels(from)
    }

    fn interact(&mut self, ui: &egui::Ui, response: &egui::Response, picture: &Picture) {
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if let Some(from) = pressed_at(ui, response).filter(|p| picture.image.contains(*p)) {
            let fixed = self.press(picture, from);
            self.stroke = Some(Stroke::Drag {
                fixed,
                moving: picture.pixels(from),
            });
        }
        let Some(Stroke::Drag { fixed, .. }) = self.stroke else {
            return;
        };
        if let Some((pointer, _)) = drag_sample(ui, response) {
            let moving = picture.pixels(pointer);
            if ui.input(|input| input.pointer.primary_released()) {
                if picture.display(fixed).distance(picture.display(moving)) < 1. {
                    self.stroke = Some(Stroke::First(fixed));
                } else {
                    self.lines[self.active] = Some([fixed, moving]);
                    self.stroke = None;
                    if let Some(next) = self.lines.iter().position(Option::is_none) {
                        self.active = next;
                    }
                    self.update();
                }
            } else if response.is_pointer_button_down_on() {
                self.stroke = Some(Stroke::Drag { fixed, moving });
            } else {
                self.stroke = None;
            }
        } else if !response.is_pointer_button_down_on() {
            self.stroke = None;
        }
    }

    fn paint(&self, painter: &egui::Painter, picture: &Picture) {
        if self.stroke.is_none()
            && let Some(Ok(fit)) = &self.fit
        {
            picture.grid(painter, &fit.grid);
        }
        for (i, &line) in self.lines.iter().enumerate() {
            let line = if i == self.active {
                match self.stroke {
                    Some(Stroke::First(point)) => Some([point, point]),
                    Some(Stroke::Drag { fixed, moving }) => Some([fixed, moving]),
                    None => line,
                }
            } else {
                line
            };
            let Some(line) = line else { continue };
            let points = line.map(|p| picture.display(p));
            record_strip_rect(
                "model_guide",
                egui::Rect::from_two_pos(points[0], points[1]),
            );
            let color = pair_color(i);
            painter.line_segment(points, egui::Stroke::new(4., color::LETTERBOX));
            painter.line_segment(points, egui::Stroke::new(2., color));
            for p in points {
                painter.circle(
                    p,
                    if self.active == i { 5. } else { 3. },
                    color::LETTERBOX,
                    egui::Stroke::new(2., color),
                );
            }
        }
        if let Some(p) = self
            .center
            .map(|c| picture.display(c))
            .filter(|p| picture.image.contains(*p))
        {
            for direction in [egui::Vec2::X, egui::Vec2::Y] {
                painter.line_segment(
                    [p - direction * 7., p + direction * 7.],
                    egui::Stroke::new(1.5, egui::Color32::WHITE),
                );
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        ui.horizontal_wrapped(|ui| {
            for (index, name) in ["A1", "A2", "B1", "B2"].into_iter().enumerate() {
                let text = egui::RichText::new(name).color(pair_color(index));
                let button = ui.selectable_label(self.active == index, text);
                record_keyed_rect("model_line", u64::try_from(index).unwrap(), button.rect);
                if button.clicked() {
                    self.active = index;
                    self.stroke = None;
                }
            }
        });
        let mut manual = self.center.is_some();
        let toggle = ui.checkbox(&mut manual, "Optical centre");
        record_strip_rect("model_optical", toggle.rect);
        if toggle.changed() {
            let (width, height) = self.target.view.resolution;
            self.center = manual.then_some([f64::from(width) / 2., f64::from(height) / 2.]);
            self.update();
        }
        self.editing_center = None;
        if let Some(center) = &mut self.center {
            let mut changed = false;
            ui.horizontal_wrapped(|ui| {
                for (name, value) in ["X", "Y"].into_iter().zip(center) {
                    ui.label(name);
                    let field = ui.add(
                        egui::DragValue::new(value)
                            .speed(0.5)
                            .suffix(" px")
                            .update_while_editing(false),
                    );
                    record_strip_rect(
                        if name == "X" {
                            "model_optical_x"
                        } else {
                            "model_optical_y"
                        },
                        field.rect,
                    );
                    // DragValue keeps editing across a window switch.
                    if ui.memory(|memory| memory.has_focus(field.id)) {
                        self.editing_center = Some(field.id);
                    }
                    changed |= field.changed();
                }
            });
            if changed {
                self.update();
            }
        }
        let camera = match (&self.fit, &self.stroke) {
            (Some(Err(error)), None) => {
                ui.colored_label(color::STATUS_WARNING, error);
                None
            }
            (Some(Ok(fit)), None) => Some(fit.camera),
            _ => None,
        };
        ui.horizontal(|ui| {
            let confirm = ui.add_enabled(camera.is_some(), egui::Button::new("Confirm"));
            record_strip_rect("model_confirm", confirm.rect);
            let cancel = ui.button("Cancel");
            record_strip_rect("model_cancel", cancel.rect);
            if cancel.clicked() {
                Some(Action::Cancel)
            } else if confirm.clicked() {
                camera.map(Action::Confirm)
            } else {
                None
            }
        })
        .inner
    }
}

enum Action {
    Confirm(MatchedCamera),
    Cancel,
}

impl KinewrightApp {
    pub(super) fn can_match_camera(&self) -> bool {
        self.clip_on_picture().is_some()
            && !self.qc_mask.is_on()
            && !self.matte_overlay.matte_view()
            && self.program_picture().is_some()
            && self.current_model_picture()
    }

    pub(super) fn start_camera_match(&mut self, clip: ClipId) {
        let Some(target) = ModelView::capture(self.focused()) else {
            return;
        };
        if !self.can_match_camera() || !target.current(self.focused()) {
            return;
        }
        // A pause issues a seek. The frame already on screen stays usable until
        // the paused frame at the same position arrives.
        let paused_frame = self
            .presenter
            .bound()
            .filter(|_| self.playing)
            .map(|cell| cell.frame_id);
        self.hold_the_picture();
        self.close_viewer_tool();
        let epoch = self.playback.stamp().epoch;
        let session = self.focused_mut();
        session.shapes.stop();
        session.models.cancel_pick();
        session.models.matching = Some(Match {
            target,
            clip,
            epoch,
            paused_frame,
            lines: [None; 4],
            active: 0,
            center: None,
            editing_center: None,
            stroke: None,
            fit: None,
        });
    }

    pub(crate) fn check_camera_match(&mut self, ctx: &egui::Context) {
        let Some(draft) = &self.focused().models.matching else {
            return;
        };
        let had_focus = ctx.plugin_or_default::<KeyboardFocus>().lock().0;
        if !draft.current(self) {
            self.focused_mut().models.matching = None;
            "Camera match cancelled. The picture changed.".clone_into(&mut self.status);
            return;
        }
        if let Some(field) = draft.editing_center
            && ctx.memory(|m| m.had_focus_last_frame(field) && !m.has_focus(field))
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            // Discard the pending text before another panel can take Escape,
            // even if we also lost window focus in this frame.
            ctx.data_mut(|data| data.remove_temp::<String>(field));
        }
        if ctx.input(|input| input.events.contains(&egui::Event::WindowFocused(false))) {
            // Only a stroke in progress needs to be abandoned on focus loss.
            if let Some(draft) = &mut self.focused_mut().models.matching {
                draft.stroke = None;
            }
        } else if !ctx.egui_wants_keyboard_input()
            && !had_focus
            && escaped_or_left(ctx)
            && let Some(draft) = &mut self.focused_mut().models.matching
            && draft.stroke.take().is_none()
        {
            self.focused_mut().models.matching = None;
        }
    }

    pub(crate) fn camera_match_controls(&mut self, ui: &mut egui::Ui, clip: &Clip) -> bool {
        self.check_camera_match(ui.ctx());
        let Some(draft) = &mut self.focused_mut().models.matching else {
            return false;
        };
        ui.label("Match perspective");
        if let Some(action) = draft.controls(ui) {
            self.focused_mut().models.matching = None;
            if let Action::Confirm(camera) = action {
                self.set_model_camera(clip, Some(ModelCamera::Matched(camera)));
            }
        }
        true
    }

    pub(crate) fn camera_overlay(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        image: egui::Rect,
        clip: &Clip,
    ) -> bool {
        self.check_camera_match(ui.ctx());
        let session = self.focused();
        let picture = Picture::new(image, session.view().resolution);
        let painter = ui.painter_at(image.intersect(response.rect));
        if let Some(draft) = &mut self.focused_mut().models.matching {
            if response.enabled() {
                draft.interact(ui, response, &picture);
            }
            draft.paint(&painter, &picture);
            return true;
        }
        let session = self.focused();
        if let Some(ModelCamera::Matched(camera)) = clip.content.model_camera()
            && !self.playing
            && self.current_model_picture()
            && let Ok(lines) = model_camera_grid(session.view(), clip.id, session.position, *camera)
        {
            picture.grid(&painter, &lines);
        }
        false
    }
}
