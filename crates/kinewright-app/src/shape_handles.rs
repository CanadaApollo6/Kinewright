//! The handles of a shape on the Program picture: its size, its corner radius,
//! a line's two ends, and its place.

use eframe::egui;
use kinewright_core::{
    Clip, CompositeId, Document, Effect, EffectId, SHAPE_CORNER_RADIUS, SHAPE_HEIGHT, SHAPE_WIDTH,
    ShapeKind, ShapeLook, TimeCode, shape_effect,
};

use crate::{
    app::KinewrightApp,
    inspector_ui::{
        InspectorEdits, effect_value_matches, gesture_value_changed, is_live_drag,
        motion_static_operation,
    },
    parent_ui::Carrying,
    preview_ui::transform_geometry,
    shapes_ui::{WHOLE, centidegrees, length, pressed_at, snapped, whole},
    theme::color,
};

const X: &str = "x_basis_points";
const Y: &str = "y_basis_points";
const TURN: &str = "rotation_centidegrees";
/// How near the pointer has to be to a handle, in points.
const REACH: f32 = 10.0;
/// How far inside its corner the radius handle of a sharp corner sits.
const RADIUS_INSET: f32 = 16.0;

/// What of a shape is being dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Grip {
    /// A side or a corner: which way it is from the middle, across and down.
    Side([f32; 2]),
    Radius,
    /// The end of a line: -1 for its start and 1 for its end.
    End(f32),
    Body,
}

/// Where a shape's own space lands on the picture. Its unit is a point on
/// screen of a frame that nothing moved, and its zero is the frame's middle.
#[derive(Debug, Clone, Copy)]
struct Placement {
    middle: egui::Pos2,
    across: egui::Vec2,
    down: egui::Vec2,
    pivot: egui::Pos2,
    image: egui::Rect,
}

impl Placement {
    #[allow(clippy::cast_possible_truncation, reason = "points on screen")]
    fn of(clip: &Clip, at: TimeCode, image: egui::Rect, frame: (u32, u32)) -> Self {
        let ([left_top, right_top, _, left_bottom], pivot) = transform_geometry(clip, at, image);
        let aspect = f64::from(frame.0) / f64::from(frame.1);
        let ([left, top], [width, height]) = clip.reframe_window(at, aspect);
        let across = (right_top - left_top) / width as f32;
        let down = (left_bottom - left_top) / height as f32;
        Self {
            middle: left_top + across * (0.5 - left) as f32 + down * (0.5 - top) as f32,
            across: across / image.width().max(1.0),
            down: down / image.height().max(1.0),
            pivot,
            image,
        }
    }

    fn place(&self, spot: egui::Vec2) -> egui::Pos2 {
        self.middle + self.turned(spot)
    }

    fn turned(&self, step: egui::Vec2) -> egui::Vec2 {
        self.across * step.x + self.down * step.y
    }

    /// The step in the shape's space that shows as `step` on screen.
    fn undone(&self, step: egui::Vec2) -> egui::Vec2 {
        let area = self.across.x * self.down.y - self.across.y * self.down.x;
        if area.abs() < 1e-6 {
            return egui::Vec2::ZERO;
        }
        egui::vec2(
            step.x * self.down.y - step.y * self.down.x,
            self.across.x * step.y - self.across.y * step.x,
        ) / area
    }
}

/// A shape at one frame of its clip, as it lies on the picture.
struct Layout {
    kind: ShapeKind,
    /// Half its width and height.
    half: egui::Vec2,
    radius: f32,
    placement: Placement,
    carrying: Carrying,
}

impl Layout {
    #[allow(
        clippy::cast_precision_loss,
        reason = "stored lengths stop at a hundred thousand"
    )]
    fn of(
        document: &Document,
        clip: &Clip,
        kind: ShapeKind,
        at: TimeCode,
        image: egui::Rect,
    ) -> Option<Self> {
        let frame = TimeCode(clip.timeline_start.0.saturating_add(at.0));
        let carrying = Carrying::of(document, clip, frame, image);
        carrying.own(image.center())?;
        let look = ShapeLook::at(clip, at);
        let unit = image.width().min(image.height()) / WHOLE;
        let height = if kind.is_line() { 0 } else { look.height };
        let half = egui::vec2(look.width as f32, height as f32) * unit / 2.0;
        Some(Self {
            kind,
            half,
            radius: (look.corner_radius as f32 * unit).min(largest_radius(kind, half)),
            placement: Placement::of(clip, at, image, document.resolution),
            carrying,
        })
    }

    fn seen(&self, spot: egui::Vec2) -> egui::Pos2 {
        self.carrying.seen(self.placement.place(spot))
    }

    /// Every handle and where it is on screen, the one on top first.
    fn grips(&self) -> Vec<(Grip, egui::Pos2)> {
        let at = |x: f32, y: f32| self.seen(egui::vec2(x, y));
        let half = self.half;
        if self.kind.is_line() {
            return [1.0, -1.0]
                .map(|end| (Grip::End(end), at(end * half.x, 0.0)))
                .to_vec();
        }
        let mut grips = Vec::new();
        let middle = at(0.0, 0.0);
        let on_screen = egui::vec2(
            middle.distance(at(half.x, 0.0)),
            middle.distance(at(0.0, half.y)),
        );
        if self.kind.has_corners() && on_screen.min_elem() > 2.0 * RADIUS_INSET {
            let inset = half * RADIUS_INSET / on_screen;
            let inside = inset.max(egui::Vec2::splat(self.radius)) - half;
            let x = match self.kind {
                ShapeKind::Rectangle => inside.x,
                _ => 0.0,
            };
            grips.push((Grip::Radius, at(x, inside.y)));
        }
        let sides = [
            [-1.0, -1.0],
            [1.0, -1.0],
            [1.0, 1.0],
            [-1.0, 1.0],
            [0.0, -1.0],
            [1.0, 0.0],
            [0.0, 1.0],
            [-1.0, 0.0],
        ];
        grips.extend(sides.map(|[x, y]| (Grip::Side([x, y]), at(x * half.x, y * half.y))));
        grips
    }

    fn grip_at(&self, pointer: egui::Pos2) -> Option<Grip> {
        let near = (self.grips().into_iter())
            .filter(|(_, spot)| spot.distance(pointer) <= REACH)
            .min_by(|(_, a), (_, b)| a.distance(pointer).total_cmp(&b.distance(pointer)));
        if let Some((grip, _)) = near {
            return Some(grip);
        }
        let on_it = if self.kind.is_line() {
            let middle = self.seen(egui::Vec2::ZERO);
            let half = self.seen(egui::vec2(self.half.x, 0.0)) - middle;
            let from = pointer - middle;
            let along = (from.dot(half) / half.length_sq().max(1e-6)).clamp(-1.0, 1.0);
            (from - half * along).length() <= REACH
        } else {
            let own = self.carrying.own(pointer)?;
            let inside = self.placement.undone(own - self.placement.middle);
            inside.x.abs() <= self.half.x && inside.y.abs() <= self.half.y
        };
        on_it.then_some(Grip::Body)
    }

    fn paint(&self, painter: &egui::Painter) {
        let stroke = egui::Stroke::new(1.0, color::ACCENT);
        let at = |x: f32, y: f32| self.seen(egui::vec2(x, y) * self.half);
        painter.add(egui::Shape::closed_line(
            vec![at(-1.0, -1.0), at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0)],
            stroke,
        ));
        for (grip, spot) in self.grips() {
            if grip == Grip::Radius {
                painter.circle(spot, 4.0, color::LETTERBOX, stroke);
            } else {
                let handle = egui::Rect::from_center_size(spot, egui::Vec2::splat(7.0));
                painter.rect_filled(handle, 0.0, color::ACCENT);
            }
        }
    }
}

/// The largest radius that is drawn on a shape with these half sides.
#[allow(clippy::cast_possible_truncation, reason = "points on screen")]
fn largest_radius(kind: ShapeKind, half: egui::Vec2) -> f32 {
    let size = [half.x, half.y].map(|half| f64::from(half) * 2.0);
    if half.min_elem() > 0.0 {
        kind.largest_corner_radius(size) as f32
    } else {
        0.0
    }
}

/// The longest side a shape can store, in points on a picture this big.
#[allow(
    clippy::cast_precision_loss,
    reason = "stored lengths stop at a hundred thousand"
)]
fn longest(image: egui::Rect) -> f32 {
    let most = kinewright_core::effect_descriptor(kinewright_core::SHAPE_EFFECT)
        .and_then(|look| look.parameter(SHAPE_WIDTH))
        .map_or(0, |width| width.max);
    most as f32 * image.width().min(image.height()) / WHOLE
}

/// One handle being dragged, and the shape as it was when the button went down.
pub(crate) struct ShapeDrag {
    pub(crate) timeline: CompositeId,
    pub(crate) clip: Clip,
    at: TimeCode,
    grip: Grip,
    origin: egui::Pos2,
    layout: Layout,
}

/// A value a drag gives one of the clip's effects.
type Write = (EffectId, &'static str, i64);

impl ShapeDrag {
    fn placing(&self) -> Option<&Effect> {
        placing(&self.clip, self.at)
    }

    /// The values that keep a shape where it is while its other side moves, or
    /// none when that would move it on frames the drag does not change: some of
    /// these take keys and the rest do not.
    fn held(&self, sizes: &[&str], places: &[&str]) -> Option<&Effect> {
        let look = shape_effect(&self.clip)?;
        let place = self.placing()?;
        let mut keyed = (sizes.iter().map(|name| look.keyframes.contains_key(*name))).chain(
            places
                .iter()
                .map(|name| place.keyframes.contains_key(*name)),
        );
        let first = keyed.next()?;
        keyed.all(|other| other == first).then_some(place)
    }

    fn moved(&self, place: &Effect, by: egui::Vec2) -> [Write; 2] {
        let size = self.layout.placement.image.size();
        let delta = by / size.max(egui::Vec2::splat(1.0)) * WHOLE;
        [(X, delta.x), (Y, delta.y)].map(|(name, change)| {
            let from = place.integer_parameter_at(name, self.at).unwrap_or(0);
            let to = from.saturating_add(whole(change));
            (place.id, name, to.clamp(-10_000, 10_000))
        })
    }

    /// What the clip stores with the pointer here. `even` keeps the shape's
    /// proportions, or a line on an eighth of a circle.
    fn writes(&self, pointer: egui::Pos2, even: bool) -> Vec<Write> {
        let Some(look) = shape_effect(&self.clip) else {
            return Vec::new();
        };
        let step = pointer - self.origin;
        match self.grip {
            Grip::Body => (self.placing())
                .map(|place| self.moved(place, step).to_vec())
                .unwrap_or_default(),
            Grip::Radius => {
                let inside = self.layout.placement.undone(step);
                let by = match self.layout.kind {
                    ShapeKind::Rectangle => f32::midpoint(inside.x, inside.y),
                    _ => inside.y,
                };
                let largest = largest_radius(self.layout.kind, self.layout.half);
                let radius = (self.layout.radius + by).clamp(0.0, largest);
                let radius = length(radius, self.layout.placement.image);
                vec![(look.id, SHAPE_CORNER_RADIUS, radius)]
            }
            Grip::Side(side) => self.resized(look, side, step, even),
            Grip::End(end) => self.stretched(look, end, step, even),
        }
    }

    fn resized(&self, look: &Effect, [x, y]: [f32; 2], step: egui::Vec2, even: bool) -> Vec<Write> {
        let names: Vec<_> = [(x, SHAPE_WIDTH), (y, SHAPE_HEIGHT)]
            .into_iter()
            .filter_map(|(way, name)| (way != 0.0).then_some(name))
            .collect();
        let held = self.held(&names, &[X, Y]);
        let placement = &self.layout.placement;
        // From the middle, both sides move.
        let share = if held.is_some() { 1.0 } else { 2.0 };
        let old = self.layout.half * 2.0;
        let pulled = placement.undone(step) * egui::vec2(x, y) * share;
        let longest = longest(placement.image);
        let mut new = (old + pulled).clamp(egui::Vec2::ZERO, egui::Vec2::splat(longest));
        if even && x != 0.0 && y != 0.0 && old.min_elem() > 0.0 {
            let grown = (new / old).max_elem();
            new = old * grown.min(longest / old.max_elem());
        }
        let size = [new.x, new.y].map(|side| length(side, placement.image));
        let mut writes: Vec<_> = (names.iter())
            .map(|name| (look.id, *name, size[usize::from(*name == SHAPE_HEIGHT)]))
            .collect();
        if let Some(place) = held {
            let shift = (new - old) * egui::vec2(x, y) / 2.0;
            writes.extend(self.moved(place, placement.turned(shift)));
        }
        writes
    }

    fn stretched(&self, look: &Effect, end: f32, step: egui::Vec2, even: bool) -> Vec<Write> {
        let placement = &self.layout.placement;
        let half = self.layout.half.x;
        let Some(place) = self.held(&[SHAPE_WIDTH], &[X, Y, TURN]) else {
            let width = 2.0 * (half + placement.undone(step).x * end).max(0.0);
            return vec![(look.id, SHAPE_WIDTH, length(width, placement.image))];
        };
        let fixed = placement.place(egui::vec2(-end * half, 0.0));
        let target = placement.place(egui::vec2(end * half, 0.0)) + step;
        let mut reach = if even {
            let carrying = &self.layout.carrying;
            let start = carrying.seen(fixed);
            let direction = snapped(carrying.seen(target) - start);
            let Some(point) = carrying.own(start + direction) else {
                return Vec::new();
            };
            point - fixed
        } else {
            target - fixed
        };
        let longest = longest(placement.image) * placement.across.length();
        if reach.length() > longest {
            reach *= longest / reach.length();
        }
        // The line runs from its start to its end, whichever is dragged.
        let along = reach * end;
        let turn = if along.length() < 1.0 {
            0.0
        } else {
            let turn = along.angle() - placement.across.angle();
            turn.sin().atan2(turn.cos())
        };
        let width = along.length() / placement.across.length().max(1e-3);
        // Turning is about the clip's anchor, which may not be its middle.
        let arm = placement.middle - placement.pivot;
        let landed = placement.pivot + egui::emath::Rot2::from_angle(turn) * arm;
        let from = place.integer_parameter_at(TURN, self.at).unwrap_or(0);
        let mut turned = from + centidegrees(turn);
        if turned.abs() > 36_000 {
            turned -= 36_000 * turned.signum();
        }
        let mut writes = vec![
            (look.id, SHAPE_WIDTH, length(width, placement.image)),
            (place.id, TURN, turned),
        ];
        writes.extend(self.moved(place, fixed + reach / 2.0 - landed));
        writes
    }
}

/// The effect that says where a clip is.
fn placing(clip: &Clip, at: TimeCode) -> Option<&Effect> {
    (clip.effects.iter()).find(|effect| effect.name == "transform" && effect.is_enabled_at(at))
}

fn grip_cursor(grip: Grip, can_move: bool) -> Option<egui::CursorIcon> {
    match grip {
        Grip::Body => can_move.then_some(egui::CursorIcon::Move),
        Grip::Side(_) | Grip::End(_) | Grip::Radius => Some(egui::CursorIcon::PointingHand),
    }
}

impl KinewrightApp {
    /// The selected shape, when it is on the picture.
    pub(crate) fn shape_on_picture(&self) -> Option<(Clip, ShapeKind, TimeCode)> {
        let (clip, at) = self.clip_on_picture()?;
        let kinewright_core::ClipContent::Shape(kind) = clip.content else {
            return None;
        };
        Some((clip.clone(), kind, at))
    }

    /// Show the selected shape's handles and follow a drag on them. A drag is
    /// one step to undo.
    pub(crate) fn handle_shape_drag(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        image: egui::Rect,
        (clip, kind, at): &(Clip, ShapeKind, TimeCode),
    ) {
        let Some(layout) = Layout::of(self.focused().view(), clip, *kind, *at, image) else {
            self.focused_mut().shapes.drag = None;
            return;
        };
        layout.paint(&ui.painter_at(response.rect));
        let timeline = self.focused().open_timeline();
        let can_move = placing(clip, *at).is_some();
        if let Some(pointer) = response.hover_pos()
            && let Some(icon) =
                (layout.grip_at(pointer)).and_then(|grip| grip_cursor(grip, can_move))
        {
            ui.ctx().set_cursor_icon(icon);
        }
        if let Some(origin) = pressed_at(ui, response)
            && let Some(grip) = layout.grip_at(origin)
            && let Some(origin) = layout.carrying.own(origin)
        {
            self.hold_the_picture();
            self.focused_mut().shapes.drag = Some(ShapeDrag {
                timeline,
                clip: clip.clone(),
                at: *at,
                grip,
                origin,
                layout,
            });
        }
        let mut pending = InspectorEdits::default();
        if response.drag_started() {
            pending.begin_gesture();
        }
        if is_live_drag(response)
            && gesture_value_changed(response)
            && let Some(pointer) = response.interact_pointer_pos()
            && let Some(drag) = &self.focused().shapes.drag
            && (drag.timeline, drag.clip.id) == (timeline, clip.id)
            && let Some(pointer) = drag.layout.carrying.own(pointer)
        {
            let even = ui.input(|input| input.modifiers.shift);
            drag.follow(clip, drag.writes(pointer, even), &mut pending);
        }
        if !response.is_pointer_button_down_on() {
            self.focused_mut().shapes.drag = None;
        }
        self.submit_inspector_edits(pending);
    }
}

impl ShapeDrag {
    /// Give `clip`, as the project has it now, these values.
    fn follow(&self, clip: &Clip, writes: Vec<Write>, pending: &mut InspectorEdits) {
        let mut unchanged = true;
        let operations: Vec<_> = writes
            .into_iter()
            .filter_map(|(effect, name, value)| {
                let effect = clip.effects.iter().find(|stored| stored.id == effect)?;
                let limits = kinewright_core::effect_descriptor(&effect.name)?.parameter(name)?;
                let operation = motion_static_operation(
                    clip.id,
                    effect.id,
                    name,
                    value.clamp(limits.min, limits.max),
                    effect.keyframes.get(name),
                    self.at,
                    limits.min..=limits.max,
                );
                unchanged &= effect_value_matches(effect, &operation, self.at);
                Some(operation)
            })
            .collect();
        pending.extend_live_value(operations, format!("shape:{}", clip.id.0), unchanged);
    }
}

#[cfg(test)]
#[path = "shape_handles_tests.rs"]
pub(crate) mod tests;
