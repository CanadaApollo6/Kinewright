use eframe::egui::{self, emath::Numeric};
use kinewright_core::{
    Clip, EffectId, MODEL_EFFECT, ModelLook, TimeCode, effect_descriptor, model_effect,
};

use super::{
    Carrying, Handle, InspectorEdits, KinewrightApp, Placement, REACH, Write, color, pressed_at,
    whole,
};
use crate::mixer_ui::record_strip_rect;

const SCALE: &str = "scale_basis_points";

pub(super) struct Ring {
    center: egui::Pos2,
    previous: f32,
    angle: f32,
    effect: EffectId,
}

impl Ring {
    pub(super) fn turn(&mut self, pointer: egui::Pos2) {
        let arm = pointer - self.center;
        if arm.length() > REACH {
            // Screen Y points down. Unwrap each step so crossing ±π keeps turning.
            let delta = self.previous - arm.angle();
            self.angle += delta.sin().atan2(delta.cos());
            self.previous = arm.angle();
        }
    }

    pub(super) fn write(&self) -> Write {
        (
            self.effect,
            "rotation_z_tenths",
            whole(self.angle.to_degrees() * 10.0),
        )
    }
}

#[derive(Clone, Copy)]
struct Wheel {
    target: egui::Id,
    gesture: u64,
    // Allow readback to lag a burst, but discard it across undo or another edit.
    sent_through: u64,
    time: f64,
    scale: f64,
}

impl KinewrightApp {
    pub(super) fn model_handles(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        image: egui::Rect,
        clip: &Clip,
        at: TimeCode,
    ) {
        let Some(effect) = model_effect(clip) else {
            return;
        };
        let session = self.focused();
        let doc = session.view();
        let carrying = Carrying::of(doc, clip, session.position, image);
        let placement = Placement::of(clip, at, image, doc.resolution);
        let look = ModelLook::at(clip, at);
        let offset = placement.offset(look.x_basis_points, look.y_basis_points);
        let center = carrying.seen(placement.place(offset));
        if !center.is_finite() || carrying.own(center).is_none() || placement.area().abs() < 1e-6 {
            return;
        }
        let angle = (f32::from_f64(look.rotation_z_tenths.to_f64()) / 10.0).to_radians();
        let radius = (image.size().min_elem() * 0.16).clamp(34.0, 96.0);
        let painter = ui.painter_at(image.intersect(response.rect));
        let stroke = egui::Stroke::new(1.5, color::ACCENT);
        painter.circle_stroke(center, radius, egui::Stroke::new(3.0, color::LETTERBOX));
        painter.circle_stroke(center, radius, stroke);
        painter.circle(
            center + egui::Vec2::angled(-angle) * radius,
            4.0,
            color::LETTERBOX,
            stroke,
        );
        painter.circle(center, 6.0, color::LETTERBOX, stroke);
        painter.circle_filled(center, 2.0, color::ACCENT);
        record_strip_rect(
            "model_ring",
            egui::Rect::from_center_size(center, egui::Vec2::splat(radius * 2.0)),
        );

        let hit = |p: egui::Pos2| image.contains(p) && p.distance(center) <= radius + REACH;
        let on_ring = |p: egui::Pos2| p.distance(center) >= radius - REACH;
        if let Some(origin) = pressed_at(ui, response).filter(|p| hit(*p)) {
            let handle = if on_ring(origin) {
                Handle::Ring(Ring {
                    center,
                    previous: (origin - center).angle(),
                    angle,
                    effect: effect.id,
                })
            } else {
                Handle::Position {
                    placement,
                    carrying,
                }
            };
            self.grab_handle(clip, at, origin, handle);
        }
        if let Some(pointer) = response.hover_pos().filter(|p| hit(*p)) {
            ui.ctx().set_cursor_icon(if on_ring(pointer) {
                egui::CursorIcon::Grab
            } else {
                egui::CursorIcon::Move
            });
            if !ui.input(|i| i.pointer.any_down()) {
                self.model_wheel(ui, clip, effect.id, at, look.scale_basis_points);
            }
        }
    }

    fn model_wheel(
        &mut self,
        ui: &egui::Ui,
        clip: &Clip,
        effect: EffectId,
        at: TimeCode,
        scale: i64,
    ) {
        let (time, lines, start, end) = ui.input(|input| {
            let mut lines = 0.0;
            let mut start = false;
            let mut end = false;
            for event in &input.events {
                if let egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    phase,
                } = event
                    && modifiers.is_none()
                {
                    start |= *phase == egui::TouchPhase::Start;
                    end = matches!(phase, egui::TouchPhase::End | egui::TouchPhase::Cancel);
                    lines += f64::from(delta.y)
                        * match unit {
                            egui::MouseWheelUnit::Point => 1.0 / 40.0,
                            egui::MouseWheelUnit::Line => 1.0,
                            egui::MouseWheelUnit::Page => 10.0,
                        };
                }
            }
            (input.time, lines, start, end)
        });
        let id = egui::Id::new("model-wheel");
        if start || end && lines == 0.0 {
            ui.data_mut(|data| data.remove::<Wheel>(id));
        }
        if lines == 0.0 || !lines.is_finite() {
            return;
        }
        let session = self.focused();
        let target = egui::Id::new((session.id, session.open_timeline(), clip.id, at));
        let revision = session.revision.0;
        let previous = ui.data(|data| data.get_temp::<Wheel>(id)).filter(|wheel| {
            wheel.target == target
                && wheel.gesture == self.edit_gesture()
                && revision <= wheel.sent_through
                && time - wheel.time < 0.3
        });
        let limits = effect_descriptor(MODEL_EFFECT)
            .unwrap()
            .parameter(SCALE)
            .unwrap();
        let base = previous.map_or(scale.to_f64(), |wheel| wheel.scale);
        // Below 0.2%, a five-percent step is less than one stored unit.
        let step = base.max(20.0) * (1.05_f64.powf(lines) - 1.0);
        let next = (base + step).clamp(limits.min.to_f64(), limits.max.to_f64());
        let value = i64::from_f64(next.round());
        let changed = value != i64::from_f64(base.round());
        let sent_through = previous
            .map_or(revision, |wheel| wheel.sent_through)
            .saturating_add(u64::from(changed));
        self.hold_the_picture();
        let gesture = previous.map_or_else(|| self.begin_edit_gesture(), |wheel| wheel.gesture);
        ui.data_mut(|data| {
            if end {
                data.remove::<Wheel>(id);
            } else {
                data.insert_temp(
                    id,
                    Wheel {
                        target,
                        gesture,
                        sent_through,
                        time,
                        scale: next,
                    },
                );
            }
        });
        if changed {
            let mut edits = InspectorEdits::default();
            super::follow(clip, at, vec![(effect, SCALE, value)], &mut edits);
            self.submit_inspector_edits(edits);
        }
    }
}
