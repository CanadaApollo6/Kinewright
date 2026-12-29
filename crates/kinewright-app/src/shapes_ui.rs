//! The Shape menu, and drawing a shape on the Program picture.

use std::{collections::BTreeMap, sync::Arc};

use eframe::egui;
use kinewright_core::{
    CompositeId, Document, Effect, EffectId, LineEnd, OpError, Operation, ParamValue, PastePlan,
    SHAPE_CORNER_RADIUS, SHAPE_EFFECT, SHAPE_HEIGHT, SHAPE_WIDTH, ShapeKind, TimeCode, TrackKind,
};

use crate::{
    app::KinewrightApp, mixer_ui::record_strip_rect, shape_handles::HandleDrag, theme::color,
};

/// What a frame is measured in: basis points.
pub(crate) const WHOLE: f32 = 10_000.0;
/// The size of a shape placed with a click.
const PLACED: i64 = 4_000;
/// The least a drawn side can be, so that a flat drag still shows something.
const LEAST: i64 = 50;
const ROUNDING: i64 = 600;
/// A drag shorter than this many points is a click that slipped.
const SLIP: f32 = 6.0;

/// A shape the menu offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShapeTool {
    Rectangle,
    RoundedRectangle,
    Ellipse,
    Line,
    Arrow,
    Polygon,
}

impl ShapeTool {
    const ALL: [Self; 6] = [
        Self::Rectangle,
        Self::RoundedRectangle,
        Self::Ellipse,
        Self::Line,
        Self::Arrow,
        Self::Polygon,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::RoundedRectangle => "Rounded rectangle",
            Self::Ellipse => "Ellipse",
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Polygon => "Polygon",
        }
    }

    const fn kind(self) -> ShapeKind {
        match self {
            Self::Rectangle | Self::RoundedRectangle => ShapeKind::Rectangle,
            Self::Ellipse => ShapeKind::Ellipse,
            Self::Line => ShapeKind::Line {
                start: LineEnd::Flat,
                end: LineEnd::Flat,
            },
            Self::Arrow => ShapeKind::ARROW,
            Self::Polygon => ShapeKind::Polygon { sides: 6 },
        }
    }
}

/// What the pointer is doing with shapes in one project.
#[derive(Default)]
pub(crate) struct Shapes {
    /// The shape the next drag on the picture draws.
    drawing: Option<Drawing>,
    /// The handle being dragged on a shape or particle clip.
    pub(crate) drag: Option<HandleDrag>,
    /// Whether there was a picture to work on since the last look.
    pictured: bool,
}

/// A shape being drawn, and the timeline it is for.
struct Drawing {
    tool: ShapeTool,
    timeline: CompositeId,
    press: Option<Press>,
}

/// Where the button went down, and the frame on screen then.
#[derive(Debug, Clone, Copy)]
struct Press {
    from: egui::Pos2,
    at: TimeCode,
}

impl Shapes {
    pub(crate) fn stop(&mut self) {
        self.drawing = None;
        self.drag = None;
    }

    const fn busy(&self) -> bool {
        self.drawing.is_some() || self.drag.is_some()
    }

    fn tool(&self) -> Option<ShapeTool> {
        self.drawing.as_ref().map(|drawing| drawing.tool)
    }

    /// Draw this shape next.
    fn take_up(&mut self, tool: ShapeTool, timeline: CompositeId) {
        self.stop();
        self.pictured = true;
        self.drawing = Some(Drawing {
            tool,
            timeline,
            press: None,
        });
    }

    const fn press(&mut self, press: Option<Press>) {
        if let Some(drawing) = &mut self.drawing {
            drawing.press = press;
        }
    }
}

/// Where a shape goes and how big it is, as its clip stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drawn {
    size: [i64; 2],
    /// From the middle of the frame, in basis points of its width and height.
    offset: [i64; 2],
    turn: i64,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "a picture on screen is far smaller than an i64"
)]
pub(crate) fn whole(value: f32) -> i64 {
    value.round() as i64
}

/// Screen pixels as a stored length on a picture this big.
pub(crate) fn length(pixels: f32, image: egui::Rect) -> i64 {
    whole(pixels / image.width().min(image.height()).max(1.0) * WHOLE)
}

/// Screen pixels as a stored position on a picture this big.
pub(crate) fn position(pixels: egui::Vec2, image: egui::Rect) -> [i64; 2] {
    let share = pixels / image.size().max(egui::Vec2::splat(1.0)) * WHOLE;
    [share.x, share.y].map(|value| whole(value).clamp(-10_000, 10_000))
}

/// Turn `along` to the nearest eighth of a circle, keeping its length.
pub(crate) fn snapped(along: egui::Vec2) -> egui::Vec2 {
    let eighth = std::f32::consts::FRAC_PI_4;
    egui::Vec2::angled((along.angle() / eighth).round() * eighth) * along.length()
}

pub(crate) fn centidegrees(radians: f32) -> i64 {
    whole(radians.to_degrees() * 100.0)
}

impl Drawn {
    fn placed(at: egui::Pos2, image: egui::Rect) -> Self {
        Self {
            size: [PLACED; 2],
            offset: position(at - image.center(), image),
            turn: 0,
        }
    }

    /// The shape a drag draws. `even` keeps the sides equal, or a line on an
    /// eighth of a circle.
    fn dragged(
        kind: ShapeKind,
        from: egui::Pos2,
        to: egui::Pos2,
        even: bool,
        image: egui::Rect,
    ) -> Self {
        let mut along = to - from;
        if kind.is_line() {
            if even {
                along = snapped(along);
            }
            return Self {
                size: [length(along.length(), image).max(LEAST), PLACED],
                offset: position(from + along / 2.0 - image.center(), image),
                turn: centidegrees(along.angle()),
            };
        }
        if even {
            let side = along.x.abs().max(along.y.abs());
            along = egui::vec2(side.copysign(along.x), side.copysign(along.y));
        }
        Self {
            size: [along.x, along.y].map(|side| length(side.abs(), image).max(LEAST)),
            offset: position(from + along / 2.0 - image.center(), image),
            turn: 0,
        }
    }
}

fn add_shape(
    document: &Document,
    tool: ShapeTool,
    drawn: Drawn,
    at: TimeCode,
) -> Result<PastePlan, OpError> {
    add_layer(document, at, |track, duration| Operation::AddShapeClip {
        track,
        timeline_start: at,
        duration,
        shape: tool.kind(),
        effects: starting_effects(tool, drawn),
    })
}

/// Place a two-second overlay on the top video track, adding a track if needed.
pub(crate) fn add_layer(
    document: &Document,
    at: TimeCode,
    clip: impl FnOnce(kinewright_core::TrackId, TimeCode) -> Operation,
) -> Result<PastePlan, OpError> {
    let fps = document.fps;
    let half = i64::from(fps.denominator()) / 2;
    let frames = (2 * i64::from(fps.numerator()) + half) / i64::from(fps.denominator()).max(1);
    let duration = TimeCode(frames.max(1));
    let span = at..at.checked_add(duration).ok_or(OpError::TimeOverflow)?;
    let top = (document.tracks.iter().rev())
        .find(|track| track.kind == TrackKind::Video)
        .filter(|track| document.timeline().has_room_for_a_layer(track, &span));
    let mut operations = Vec::new();
    let mut new_tracks = Vec::new();
    let track = if let Some(track) = top {
        track.id
    } else {
        let id = document.next_track_id()?;
        operations.push(Operation::AddTrack {
            track: crate::timeline_ui::empty_track(id, TrackKind::Video),
        });
        new_tracks.push(id);
        id
    };
    operations.push(clip(track, duration));
    Ok(PastePlan {
        operations,
        clips: vec![document.next_clip_id()?],
        new_tracks,
        duration,
    })
}

fn starting_effects(tool: ShapeTool, drawn: Drawn) -> Vec<Effect> {
    let effect = |id, name: &str, values: &[(&str, i64)]| Effect {
        id: EffectId(id),
        name: name.to_owned(),
        parameters: (values.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    };
    let [width, height] = drawn.size;
    let mut look = vec![(SHAPE_WIDTH, width)];
    if !tool.kind().is_line() {
        look.push((SHAPE_HEIGHT, height));
    }
    if tool == ShapeTool::RoundedRectangle {
        look.push((SHAPE_CORNER_RADIUS, ROUNDING.min(width.min(height) / 2)));
    }
    let [x, y] = drawn.offset;
    let mut place = vec![("x_basis_points", x), ("y_basis_points", y)];
    if drawn.turn != 0 {
        place.push(("rotation_centidegrees", drawn.turn));
    }
    vec![
        effect(1, SHAPE_EFFECT, &look),
        effect(2, "transform", &place),
    ]
}

fn paint_sketch(
    painter: &egui::Painter,
    kind: ShapeKind,
    from: egui::Pos2,
    to: egui::Pos2,
    even: bool,
) {
    let stroke = egui::Stroke::new(1.5, color::ACCENT);
    let mut along = to - from;
    if let ShapeKind::Line { end, .. } = kind {
        if even {
            along = snapped(along);
        }
        if end == LineEnd::Arrow {
            painter.arrow(from, along, stroke);
        } else {
            painter.line_segment([from, from + along], stroke);
        }
        return;
    }
    if even {
        let side = along.x.abs().max(along.y.abs());
        along = egui::vec2(side.copysign(along.x), side.copysign(along.y));
    }
    let area = egui::Rect::from_two_pos(from, from + along);
    match kind {
        ShapeKind::Ellipse => {
            painter.add(egui::Shape::ellipse_stroke(
                area.center(),
                area.size() / 2.0,
                stroke,
            ));
        }
        ShapeKind::Polygon { sides } => {
            let corner = |index: u8| {
                let turn = std::f32::consts::TAU * f32::from(index) / f32::from(sides);
                area.center() + egui::vec2(turn.sin(), -turn.cos()) * area.size() / 2.0
            };
            painter.add(egui::Shape::closed_line(
                (0..sides).map(corner).collect(),
                stroke,
            ));
        }
        ShapeKind::Rectangle | ShapeKind::Line { .. } => {
            painter.rect_stroke(area, 0.0, stroke, egui::StrokeKind::Middle);
        }
    }
}

impl KinewrightApp {
    /// The toolbar's menu of shapes. Choosing one draws it with the next drag
    /// on the picture.
    pub(crate) fn shape_menu(&mut self, ui: &mut egui::Ui) {
        let chosen = self.focused().shapes.tool();
        let button = egui::Button::new("+ Shape").selected(chosen.is_some());
        let (response, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            for tool in ShapeTool::ALL {
                let item = ui.selectable_label(chosen == Some(tool), tool.label());
                record_strip_rect(tool.label(), item.rect);
                if item.clicked() {
                    self.choose_shape(tool);
                    ui.close();
                }
            }
        });
        record_strip_rect("timeline_add_shape", response.rect);
    }

    fn choose_shape(&mut self, tool: ShapeTool) {
        let session = self.focused_mut();
        if session.shapes.tool() == Some(tool) {
            session.shapes.stop();
            return;
        }
        let at = session.position;
        self.close_viewer_tool();
        if self.program_picture().is_none() {
            // Nothing to draw on, as in a project with no clips yet.
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(1.0));
            self.add_drawn_shape(tool, Drawn::placed(screen.center(), screen), at);
            return;
        }
        let timeline = self.focused().open_timeline();
        self.focused_mut().shapes.take_up(tool, timeline);
    }

    fn add_drawn_shape(&mut self, tool: ShapeTool, drawn: Drawn, at: TimeCode) {
        let document = Arc::clone(self.focused().view());
        let plan = add_shape(&document, tool, drawn, at);
        if self.send_paste(plan.map_err(Into::into), None) {
            self.status = format!("Adding {}…", tool.label().to_lowercase());
            self.focused_mut().shapes.stop();
        }
    }

    /// Whether the next drag on the picture draws a shape.
    pub(crate) fn drawing_a_shape(&self) -> bool {
        self.focused().shapes.drawing.is_some()
    }

    /// The one place that gives up drawing a shape or dragging a handle before
    /// the button is released.
    pub(crate) fn end_shape_gestures(&mut self, ctx: &egui::Context) {
        self.check_camera_match(ctx);
        let focused = self.focused_project;
        for (index, project) in self.projects.iter_mut().enumerate() {
            if index != focused {
                project.shapes.stop();
            }
        }
        let pictured = std::mem::take(&mut self.focused_mut().shapes.pictured);
        let session = self.focused();
        let shapes = &session.shapes;
        if !shapes.busy() {
            return;
        }
        let open = session.open_timeline();
        let elsewhere = (shapes.drawing.as_ref()).is_some_and(|drawing| drawing.timeline != open)
            || (shapes.drag.as_ref()).is_some_and(|drag| {
                drag.timeline != open
                    || session.selection.main() != Some(drag.clip.id)
                    || session.view().clip(drag.clip.id).is_none()
            });
        if escaped_or_left(ctx) || elsewhere || !pictured {
            self.focused_mut().shapes.stop();
        }
    }

    /// Note that the picture is there to draw on.
    pub(crate) fn shapes_have_a_picture(&mut self) {
        self.focused_mut().shapes.pictured = true;
    }

    /// Stop playback on the frame on screen, which is what the pointer is about
    /// to work on.
    pub(crate) fn hold_the_picture(&mut self) -> TimeCode {
        let at = self.focused().position;
        if self.playing {
            self.playback.pause();
            self.playing = false;
            self.seek_to(at);
        }
        at
    }

    /// Draw the chosen shape where the pointer drags on the picture, or at a
    /// plain size where it clicks.
    pub(crate) fn draw_shape_on_picture(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        image: egui::Rect,
    ) {
        let Some(tool) = self.focused().shapes.tool() else {
            return;
        };
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let held = self
            .focused()
            .shapes
            .drawing
            .as_ref()
            .is_some_and(|drawing| drawing.press.is_some());
        let release = primary_release(ui, response, held);
        let start = match release {
            Some(end) => end.from,
            None => pressed_at(ui, response),
        };
        if let Some(from) = start {
            let at = self.hold_the_picture();
            self.focused_mut().shapes.press(Some(Press { from, at }));
        }
        let press = (self.focused().shapes.drawing.as_ref()).and_then(|drawing| drawing.press);
        let Some(Press { from, at }) = press else {
            return;
        };
        if release.is_some() || !response.is_pointer_button_down_on() {
            self.focused_mut().shapes.press(None);
        }
        let (to, even) = if let Some(end) = release {
            (end.to, end.shift)
        } else {
            let Some(to) = response.interact_pointer_pos() else {
                return;
            };
            (to, ui.input(|input| input.modifiers.shift))
        };
        let slipped = from.distance(to) < SLIP;
        if release.is_some() && slipped {
            self.add_drawn_shape(tool, Drawn::placed(from, image), at);
            return;
        }
        if !slipped {
            paint_sketch(&ui.painter_at(response.rect), tool.kind(), from, to, even);
        }
        if release.is_some() {
            let drawn = Drawn::dragged(tool.kind(), from, to, even, image);
            self.add_drawn_shape(tool, drawn, at);
        }
    }
}

#[derive(Clone, Copy)]
struct Release {
    /// egui forgets the origin when a whole stroke arrives in one frame.
    from: Option<egui::Pos2>,
    to: egui::Pos2,
    shift: bool,
}

/// The pointer and Shift may have changed again by the end of the frame.
fn primary_release(ui: &egui::Ui, response: &egui::Response, held: bool) -> Option<Release> {
    let events = ui.input(|input| {
        if !input.pointer.primary_released() {
            return Vec::new();
        }
        let mut from = None;
        let mut releases = Vec::new();
        for event in &input.events {
            if let egui::Event::PointerButton {
                button: egui::PointerButton::Primary,
                pos,
                pressed,
                modifiers,
            } = event
            {
                if *pressed {
                    from = Some(*pos);
                } else {
                    releases.push(Release {
                        from: from.take(),
                        to: *pos,
                        shift: modifiers.shift,
                    });
                }
            }
        }
        releases
    });
    let on_picture = |pos| {
        response.interact_rect.contains(pos) && ui.ctx().layer_id_at(pos) == Some(response.layer_id)
    };
    events.into_iter().find(|end| {
        end.from
            .map_or(held, |from| on_picture(from) && on_picture(end.to))
    })
}

/// A held handle follows the pointer up to the release that ends its drag.
pub(crate) fn drag_sample(ui: &egui::Ui, response: &egui::Response) -> Option<(egui::Pos2, bool)> {
    if let Some(end) = primary_release(ui, response, true) {
        return Some((end.to, end.shift));
    }
    Some((
        response.interact_pointer_pos()?,
        ui.input(|input| input.modifiers.shift),
    ))
}

/// Where the button went down on this widget, in the frame it did.
pub(crate) fn pressed_at(ui: &egui::Ui, response: &egui::Response) -> Option<egui::Pos2> {
    if !ui.input(|input| input.pointer.primary_pressed()) {
        return None;
    }
    if response.clicked() {
        // egui clears the press origin on release, even in the same frame.
        return response.interact_pointer_pos();
    }
    if response.is_pointer_button_down_on() {
        return ui.input(|input| input.pointer.press_origin());
    }
    None
}

/// Whether Escape was pressed, with any other key held, or the window left.
pub(crate) fn escaped_or_left(ctx: &egui::Context) -> bool {
    ctx.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::Escape,
                    pressed: true,
                    ..
                }
            )
        });
        input.events.len() != before || input.events.contains(&egui::Event::WindowFocused(false))
    })
}

#[cfg(test)]
#[path = "shapes_ui_tests.rs"]
pub(crate) mod tests;
