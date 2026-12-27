use std::{cmp::Ordering, ops::RangeInclusive};

use eframe::egui::{self, emath::Numeric};
use kinewright_core::{
    AutomationCurve, ClipId, Effect, EffectId, Keyframe, KeyframeInterpolation,
    MAX_KEY_FRAME_OFFSET, Operation, TimeCode, ease_kernel, is_hold_only_parameter,
};

use super::{
    CurveWrite, InspectorEdits, KEYFRAME_INTERPOLATIONS, KeyframeRowAction,
    apply_keyframe_row_action, frame_in_clip, generated_section::DisplayUnit, intent_drag_value,
    interpolation_label, is_live_drag, motion_coalesce_key, motion_plus_key,
    relative_value_changed,
};
use crate::{
    curve_editor_widget::{CURVE_STROKE, HIT_RADIUS},
    theme::{self, color, radius, space, type_size},
};

const GRAPH_TOGGLE: &str = "Graph";
const NO_SELECTION_HINT: &str =
    "Drag a key to move it · click between keys to ease that segment · double-click adds a key";
const TOGGLE_HOVER: &str =
    "Show this curve on a graph: drag keys, change a segment's easing, shape it with handles.";
const CUSTOM_HOVER: &str = "Shape this segment yourself: drag its two handles on the graph.";
const KEY_HOVER: &str = "Type an exact frame and value in this key's row above.";
const FLAT_NOTE: &str = "flat: the easing shows once the values differ";
const OUTSIDE_NOTE: &str = "kept outside the clip";
const GRAPH_MIN_WIDTH: f32 = 140.0;
const GRAPH_MIN_HEIGHT: f32 = 96.0;
const GRAPH_MAX_HEIGHT: f32 = 136.0;
const GRAPH_ASPECT: f32 = 0.42;
const PLOT_INSET: f32 = HIT_RADIUS;
const FRAME_LABEL_STRIP: f32 = 12.0;
const VALUE_LABEL_WIDTH: f32 = 54.0;
const KEY_RADIUS: f32 = 4.5;
const HANDLE_RADIUS: f32 = 3.5;
const HOVER_GROWTH: f32 = 1.5;
const MIN_HANDLE_BOX: f32 = 28.0;
const MAX_SEGMENT_SAMPLES: u16 = 48;

pub(super) struct Graph<'row>(Option<Target<'row>>);

struct Target<'row> {
    unit: DisplayUnit,
    clip: ClipId,
    effect: EffectId,
    name: &'row str,
    curve: &'row AutomationCurve,
    range: RangeInclusive<i64>,
    playhead: TimeCode,
    clip_duration: TimeCode,
}

pub(crate) fn graph_has_focus(ctx: &egui::Context) -> bool {
    ctx.memory(egui::Memory::focused).is_some_and(|id| {
        ctx.data(|data| {
            data.get_temp::<egui::Id>(egui::Id::new("focused-motion-graph")) == Some(id)
        })
    })
}

impl<'row> Graph<'row> {
    pub(super) fn new(
        clip: ClipId,
        effect: &Effect,
        name: &'row str,
        curve: Option<&'row AutomationCurve>,
        range: RangeInclusive<i64>,
        at: TimeCode,
        clip_duration: TimeCode,
    ) -> Self {
        let graphable = name != "enabled" && !is_hold_only_parameter(&effect.name, name);
        Self(curve.filter(|_| graphable).map(|curve| Target {
            clip,
            effect: effect.id,
            unit: if super::generated_section::uses_display_units(&effect.name) {
                DisplayUnit::for_control(name)
            } else {
                DisplayUnit::Integer
            },
            name,
            curve,
            range,
            playhead: at,
            clip_duration,
        }))
    }

    pub(super) fn toggle(&self, ui: &mut egui::Ui) {
        let Some(target) = &self.0 else {
            return;
        };
        let id = target.id();
        let mut memory = load(ui, id);
        let button = ui
            .add(
                egui::Button::new(GRAPH_TOGGLE)
                    .small()
                    .selected(memory.open),
            )
            .on_hover_text(TOGGLE_HOVER);
        crate::mixer_ui::record_strip_rect("motion_graph_toggle", button.rect);
        if button.clicked() {
            memory.open = !memory.open;
            memory.drag = None;
        }
        if memory.open && target.curve.keyframes.len() > 1 {
            let fit = ui
                .add(
                    egui::Button::new("Fit keys")
                        .small()
                        .selected(memory.fit_keys),
                )
                .on_hover_text("Zoom to the animated frames. Click again for the whole clip.");
            crate::mixer_ui::record_strip_rect("motion_graph_fit", fit.rect);
            if fit.clicked() {
                memory.fit_keys = !memory.fit_keys;
            }
        }
        ui.data_mut(|data| data.insert_temp(id, memory));
    }

    pub(super) fn show(&self, ui: &mut egui::Ui, pending: &mut InspectorEdits) {
        let Some(target) = &self.0 else {
            return;
        };
        let id = target.id();
        let mut memory = load(ui, id);
        if !memory.open {
            return;
        }
        memory.reconcile(target.curve);
        let width = ui.available_width().max(GRAPH_MIN_WIDTH);
        let height = (width * GRAPH_ASPECT).clamp(GRAPH_MIN_HEIGHT, GRAPH_MAX_HEIGHT);
        let (_, rect) = ui.allocate_space(egui::vec2(width, height));
        let response = ui.interact(rect, id.with("plot"), egui::Sense::click_and_drag());
        if response.clicked() || response.drag_started() {
            response.request_focus();
            ui.data_mut(|data| {
                data.insert_temp(egui::Id::new("focused-motion-graph"), response.id)
            });
        }
        if response.has_focus() {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
        }
        let plot = plot_rect(rect, target.unit);
        crate::mixer_ui::record_strip_rect("motion_graph_plot", plot);
        interact(ui, &response, plot, target, &mut memory, pending);
        let curve = memory.shown(target.curve);
        let view = memory.view(curve, target);
        let selected = memory
            .selection
            .and_then(|selection| Some((selection, selection.resolve(curve)?)));
        let hover = response
            .hover_pos()
            .and_then(|pointer| hit(view, plot, curve, selected_segment(selected), pointer));
        let held = memory.held();
        set_cursor(ui, held, hover);
        paint(
            ui,
            &Scene {
                rect,
                plot,
                view,
                target,
                curve,
                selected,
                hover,
                held,
            },
        );
        caption(ui, target, curve, selected, pending);
        if response.drag_stopped() {
            if let Some(drag) = memory.drag.take()
                && drag.preview != drag.original
            {
                target.submit(pending, target.write(drag.preview));
            }
            ui.ctx().request_repaint();
        } else if !response.dragged() {
            memory.drag = None;
        }
        ui.data_mut(|data| data.insert_temp(id, memory));
    }
}

impl Target<'_> {
    fn id(&self) -> egui::Id {
        egui::Id::new(("motion_graph", self.clip, self.effect, self.name))
    }

    fn submit(&self, edits: &mut InspectorEdits, operation: Operation) {
        edits.graph_edit = Some(self.clip);
        edits.push(operation);
    }

    fn write(&self, curve: AutomationCurve) -> Operation {
        Operation::SetEffectKeyframes {
            clip: self.clip,
            effect: self.effect,
            name: self.name.to_owned(),
            curve,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct GraphMemory {
    open: bool,
    fit_keys: bool,
    selection: Option<Selection>,
    drag: Option<Drag>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Key(TimeCode),
    Segment { starts_at: TimeCode },
}

#[derive(Clone, Debug)]
struct Drag {
    grab: Grab,
    original: AutomationCurve,
    preview: AutomationCurve,
    view_at_press: GraphView,
    pointer_at_press: egui::Pos2,
    mark_at_press: egui::Pos2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Key(usize),
    Handle { segment: usize, end: HandleEnd },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandleEnd {
    Out,
    In,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Grab(Grab),
    Segment { first_key: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GraphView {
    first: i64,
    last: i64,
    low: i64,
    high: i64,
}

fn load(ui: &egui::Ui, id: egui::Id) -> GraphMemory {
    ui.data(|data| data.get_temp::<GraphMemory>(id))
        .unwrap_or_default()
}

impl GraphMemory {
    fn reconcile(&mut self, curve: &AutomationCurve) {
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.original != *curve)
        {
            self.drag = None;
        }
        if self
            .selection
            .is_some_and(|selection| selection.resolve(self.shown(curve)).is_none())
        {
            self.selection = None;
        }
    }

    fn shown<'curve>(&'curve self, document: &'curve AutomationCurve) -> &'curve AutomationCurve {
        self.drag.as_ref().map_or(document, |drag| &drag.preview)
    }

    fn view(&self, shown: &AutomationCurve, target: &Target<'_>) -> GraphView {
        if let Some(drag) = &self.drag {
            return drag.view_at_press;
        }
        let mut view = GraphView::fit(shown, &target.range, target.clip_duration);
        if self.fit_keys {
            view.zoom_to_keys(shown);
        }
        view
    }

    fn held(&self) -> Option<Grab> {
        self.drag.as_ref().map(|drag| drag.grab)
    }
}

impl Selection {
    fn key(curve: &AutomationCurve, index: usize) -> Option<Self> {
        curve.keyframes.get(index).map(|key| Self::Key(key.at))
    }

    fn segment(curve: &AutomationCurve, index: usize) -> Option<Self> {
        curve
            .keyframes
            .get(index)
            .map(|key| Self::Segment { starts_at: key.at })
    }

    fn resolve(self, curve: &AutomationCurve) -> Option<usize> {
        let (at, needs_next) = match self {
            Self::Key(at) => (at, false),
            Self::Segment { starts_at } => (starts_at, true),
        };
        let index = curve.keyframes.iter().position(|key| key.at == at)?;
        (!needs_next || index + 1 < curve.keyframes.len()).then_some(index)
    }
}

const fn selected_segment(selected: Option<(Selection, usize)>) -> Option<usize> {
    match selected {
        Some((Selection::Segment { .. }, index)) => Some(index),
        Some((Selection::Key(_), _)) | None => None,
    }
}

const fn selected_key(selected: Option<(Selection, usize)>) -> Option<usize> {
    match selected {
        Some((Selection::Key(_), index)) => Some(index),
        Some((Selection::Segment { .. }, _)) | None => None,
    }
}

fn to_f64(value: i64) -> f64 {
    value.to_f64()
}

fn to_f32(value: f64) -> f32 {
    f32::from_f64(value)
}

fn round_i64(value: f64) -> i64 {
    i64::from_f64(value.round())
}

impl GraphView {
    fn fit(curve: &AutomationCurve, range: &RangeInclusive<i64>, clip_duration: TimeCode) -> Self {
        let (min, max) = (*range.start(), *range.end());
        let frames = curve.keyframes.iter().map(|key| key.at.0);
        let first = frames.clone().min().unwrap_or(0).min(0);
        let last = frames
            .max()
            .unwrap_or(0)
            .max(clip_duration.0.saturating_sub(1));
        let frame_pad = (last - first) / 24 + 1;
        let values = curve.keyframes.iter().map(|key| key.value);
        let lowest = values.clone().min().unwrap_or(min);
        let highest = values.max().unwrap_or(max);
        let value_pad = 1 + if highest > lowest {
            (highest - lowest) / 8
        } else {
            max.saturating_sub(min) / 16
        };
        let low = lowest.saturating_sub(value_pad).max(min);
        let high = highest
            .saturating_add(value_pad)
            .min(max)
            .max(low.saturating_add(1));
        Self {
            first: first - frame_pad,
            last: last + frame_pad,
            low,
            high,
        }
    }

    fn zoom_to_keys(&mut self, curve: &AutomationCurve) {
        if let [first, .., last] = curve.keyframes.as_slice() {
            let padding = (last.at.0 - first.at.0) / 16 + 1;
            self.first = first.at.0 - padding;
            self.last = last.at.0 + padding;
        }
    }

    fn x(self, plot: egui::Rect, frame: f64) -> f32 {
        let span = to_f64(self.last - self.first);
        plot.left() + to_f32((frame - to_f64(self.first)) / span) * plot.width()
    }

    fn y(self, plot: egui::Rect, value: f64) -> f32 {
        let span = to_f64(self.high - self.low);
        plot.bottom() - to_f32((value - to_f64(self.low)) / span) * plot.height()
    }

    fn point(self, plot: egui::Rect, frame: i64, value: i64) -> egui::Pos2 {
        egui::pos2(self.x(plot, to_f64(frame)), self.y(plot, to_f64(value)))
    }

    fn frame_exact(self, plot: egui::Rect, x: f32) -> f64 {
        let fraction = f64::from((x - plot.left()) / plot.width());
        to_f64(self.first) + fraction * to_f64(self.last - self.first)
    }

    fn frame_at(self, plot: egui::Rect, x: f32) -> i64 {
        round_i64(self.frame_exact(plot, x))
    }

    fn value_at(self, plot: egui::Rect, y: f32) -> i64 {
        let fraction = f64::from((plot.bottom() - y) / plot.height());
        round_i64(to_f64(self.low) + fraction * to_f64(self.high - self.low))
    }
}

fn plot_rect(rect: egui::Rect, unit: DisplayUnit) -> egui::Rect {
    let width = match unit {
        DisplayUnit::Percent("") => 60.0,
        DisplayUnit::Percent(_) => 80.0,
        _ => VALUE_LABEL_WIDTH,
    };
    egui::Rect::from_min_max(
        rect.min + egui::vec2(width + PLOT_INSET, PLOT_INSET),
        rect.max - egui::vec2(PLOT_INSET, PLOT_INSET + FRAME_LABEL_STRIP),
    )
}

fn segment_value(start: &Keyframe, end: &Keyframe, progress: f64) -> f64 {
    let scale = kinewright_core::CURVE_SCALE.to_f64();
    let elapsed = i64::from_f64((progress.clamp(0.0, 1.0) * scale).round());
    let eased = ease_kernel(elapsed, start.interpolation);
    to_f64(start.value) + to_f64(end.value - start.value) * to_f64(eased) / scale
}

fn segment_points(
    view: GraphView,
    plot: egui::Rect,
    start: &Keyframe,
    end: &Keyframe,
) -> Vec<egui::Pos2> {
    let from = view.point(plot, start.at.0, start.value);
    let to = view.point(plot, end.at.0, end.value);
    let steps = match start.interpolation {
        KeyframeInterpolation::Hold => return vec![from, egui::pos2(to.x, from.y)],
        KeyframeInterpolation::Linear => 1,
        _ => u16::from_f64(f64::from(((to.x - from.x) / 3.0).ceil())).clamp(4, MAX_SEGMENT_SAMPLES),
    };
    let span = to_f64(end.at.0 - start.at.0);
    (0..=steps)
        .map(|step| {
            let progress = f64::from(step) / f64::from(steps);
            let frame = to_f64(start.at.0) + progress * span;
            egui::pos2(
                view.x(plot, frame),
                view.y(plot, segment_value(start, end, progress)),
            )
        })
        .collect()
}

const fn bezier_handles(interpolation: KeyframeInterpolation) -> Option<[[u8; 2]; 2]> {
    if matches!(interpolation, KeyframeInterpolation::Hold) {
        return None;
    }
    match custom_from(interpolation) {
        KeyframeInterpolation::Bezier { x1, y1, x2, y2 } => Some([[x1, y1], [x2, y2]]),
        _ => unreachable!(),
    }
}

const fn bezier([x1, y1, x2, y2]: [u8; 4]) -> KeyframeInterpolation {
    KeyframeInterpolation::Bezier { x1, y1, x2, y2 }
}

const fn custom_from(interpolation: KeyframeInterpolation) -> KeyframeInterpolation {
    match interpolation {
        KeyframeInterpolation::Linear => bezier([85, 85, 170, 170]),
        KeyframeInterpolation::EaseIn => bezier([85, 0, 170, 85]),
        KeyframeInterpolation::EaseOut => bezier([85, 170, 170, u8::MAX]),
        KeyframeInterpolation::Hold | KeyframeInterpolation::EaseInOut => {
            bezier([85, 0, 170, u8::MAX])
        }
        custom @ KeyframeInterpolation::Bezier { .. } => custom,
    }
}

fn with_interpolation(
    curve: &AutomationCurve,
    segment: usize,
    interpolation: KeyframeInterpolation,
) -> AutomationCurve {
    let mut next = curve.clone();
    if let Some(key) = next.keyframes.get_mut(segment) {
        key.interpolation = interpolation;
    }
    next
}

fn move_key(
    curve: &AutomationCurve,
    index: usize,
    frame: i64,
    value: i64,
    range: &RangeInclusive<i64>,
) -> AutomationCurve {
    let Some(stored) = curve.keyframes.get(index) else {
        return curve.clone();
    };
    let action = KeyframeRowAction {
        edited: Some(Keyframe {
            at: TimeCode(frame.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET)),
            value,
            ..*stored
        }),
        ..KeyframeRowAction::default()
    };
    match apply_keyframe_row_action(curve, index, &action, range.clone(), -MAX_KEY_FRAME_OFFSET) {
        Some(CurveWrite::Set(moved)) => moved,
        Some(CurveWrite::Clear) | None => curve.clone(),
    }
}

#[derive(Clone, Copy, Debug)]
struct HandleFrame {
    origin: egui::Pos2,
    extent: egui::Vec2,
}

impl HandleFrame {
    fn new(view: GraphView, plot: egui::Rect, start: &Keyframe, end: &Keyframe) -> Option<Self> {
        let origin = view.point(plot, start.at.0, start.value);
        let mut extent = view.point(plot, end.at.0, end.value) - origin;
        if extent.x < 1.0 {
            return None;
        }
        if extent.y.abs() < MIN_HANDLE_BOX {
            let points_up = match end.value.cmp(&start.value) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => origin.y > plot.center().y,
            };
            extent.y = if points_up {
                -MIN_HANDLE_BOX
            } else {
                MIN_HANDLE_BOX
            };
        }
        Some(Self { origin, extent })
    }

    fn point(self, [x, y]: [u8; 2]) -> egui::Pos2 {
        self.origin
            + egui::vec2(
                f32::from(x) / f32::from(u8::MAX) * self.extent.x,
                f32::from(y) / f32::from(u8::MAX) * self.extent.y,
            )
    }

    fn handle_at(self, pointer: egui::Pos2) -> [u8; 2] {
        let local = pointer - self.origin;
        [
            unit_coordinate(local.x / self.extent.x),
            unit_coordinate(local.y / self.extent.y),
        ]
    }
}

fn unit_coordinate(fraction: f32) -> u8 {
    u8::from_f64(
        (f64::from(fraction) * f64::from(u8::MAX))
            .round()
            .clamp(0.0, f64::from(u8::MAX)),
    )
}

fn handle_points(
    view: GraphView,
    plot: egui::Rect,
    curve: &AutomationCurve,
    segment: usize,
) -> Option<[egui::Pos2; 2]> {
    let start = curve.keyframes.get(segment)?;
    let end = curve.keyframes.get(segment + 1)?;
    let [outgoing, incoming] = bezier_handles(start.interpolation)?;
    let frame = HandleFrame::new(view, plot, start, end)?;
    Some([frame.point(outgoing), frame.point(incoming)])
}

fn drag_handle(
    curve: &AutomationCurve,
    segment: usize,
    end: HandleEnd,
    view: GraphView,
    plot: egui::Rect,
    pointer: egui::Pos2,
) -> AutomationCurve {
    let (Some(start), Some(finish)) = (
        curve.keyframes.get(segment),
        curve.keyframes.get(segment + 1),
    ) else {
        return curve.clone();
    };
    let (Some([outgoing, incoming]), Some(frame)) = (
        bezier_handles(start.interpolation),
        HandleFrame::new(view, plot, start, finish),
    ) else {
        return curve.clone();
    };
    let moved = frame.handle_at(pointer);
    let [[x1, y1], [x2, y2]] = match end {
        HandleEnd::Out => [moved, incoming],
        HandleEnd::In => [outgoing, moved],
    };
    let handles = [x1, y1, x2, y2];
    with_interpolation(curve, segment, bezier(handles))
}

fn nearest<T>(marks: impl IntoIterator<Item = (T, egui::Pos2)>, pointer: egui::Pos2) -> Option<T> {
    marks
        .into_iter()
        .map(|(mark, at)| (mark, at.distance(pointer)))
        .filter(|(_, distance)| *distance <= HIT_RADIUS)
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(mark, _)| mark)
}

fn hit(
    view: GraphView,
    plot: egui::Rect,
    curve: &AutomationCurve,
    selected_segment: Option<usize>,
    pointer: egui::Pos2,
) -> Option<Hit> {
    if let Some(segment) = selected_segment
        && let Some([out, into]) = handle_points(view, plot, curve, segment)
        && let Some(end) = nearest([(HandleEnd::Out, out), (HandleEnd::In, into)], pointer)
    {
        return Some(Hit::Grab(Grab::Handle { segment, end }));
    }
    let keys = curve
        .keyframes
        .iter()
        .enumerate()
        .map(|(index, key)| (index, view.point(plot, key.at.0, key.value)));
    if let Some(index) = nearest(keys, pointer) {
        return Some(Hit::Grab(Grab::Key(index)));
    }
    if !plot.expand(HIT_RADIUS).contains(pointer) {
        return None;
    }
    let frame = view.frame_exact(plot, pointer.x);
    curve
        .keyframes
        .windows(2)
        .position(|pair| to_f64(pair[0].at.0) <= frame && frame < to_f64(pair[1].at.0))
        .map(|first_key| Hit::Segment { first_key })
}

impl Drag {
    fn begin(
        grab: Grab,
        curve: &AutomationCurve,
        view: GraphView,
        plot: egui::Rect,
        origin: egui::Pos2,
    ) -> Self {
        let anchor = match grab {
            Grab::Key(index) => curve
                .keyframes
                .get(index)
                .map(|key| view.point(plot, key.at.0, key.value)),
            Grab::Handle { segment, end } => handle_points(view, plot, curve, segment)
                .map(|[out, into]| if end == HandleEnd::Out { out } else { into }),
        };
        Self {
            grab,
            original: curve.clone(),
            preview: curve.clone(),
            view_at_press: view,
            pointer_at_press: origin,
            mark_at_press: anchor.unwrap_or(origin),
        }
    }

    fn follow(
        &mut self,
        plot: egui::Rect,
        pointer: egui::Pos2,
        lock_axis: bool,
        range: &RangeInclusive<i64>,
    ) {
        let moved = pointer - self.pointer_at_press;
        let target = self.mark_at_press + moved;
        self.preview = match self.grab {
            Grab::Key(index) => {
                let Some(stored) = self.original.keyframes.get(index) else {
                    return;
                };
                let sideways = moved.x.abs() >= moved.y.abs();
                let frame = if lock_axis && !sideways {
                    stored.at.0
                } else {
                    self.view_at_press.frame_at(plot, target.x)
                };
                let value = if lock_axis && sideways {
                    stored.value
                } else {
                    self.view_at_press.value_at(plot, target.y)
                };
                move_key(&self.original, index, frame, value, range)
            }
            Grab::Handle { segment, end } => drag_handle(
                &self.original,
                segment,
                end,
                self.view_at_press,
                plot,
                target,
            ),
        };
    }
}

fn interact(
    ui: &egui::Ui,
    response: &egui::Response,
    plot: egui::Rect,
    target: &Target<'_>,
    memory: &mut GraphMemory,
    pending: &mut InspectorEdits,
) {
    let curve = target.curve;
    if response.has_focus()
        && memory.held().is_none()
        && let Some(Selection::Key(at)) = memory.selection
        && ui.input_mut(|i| {
            i.modifiers.is_none()
                && [egui::Key::Delete, egui::Key::Backspace]
                    .into_iter()
                    .any(|key| i.consume_key(egui::Modifiers::NONE, key))
        })
    {
        target.submit(
            pending,
            Operation::RemoveEffectKeyframe {
                clip: target.clip,
                effect: target.effect,
                name: target.name.to_owned(),
                at,
            },
        );
        memory.selection = None;
        return;
    }
    let view = memory.view(curve, target);
    let segment = memory
        .selection
        .filter(|selection| matches!(selection, Selection::Segment { .. }))
        .and_then(|selection| selection.resolve(curve));
    if response.drag_started()
        && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        && let Some(Hit::Grab(grab)) = hit(view, plot, curve, segment, origin)
    {
        if let Grab::Key(index) = grab {
            memory.selection = Selection::key(curve, index);
        }
        memory.drag = Some(Drag::begin(grab, curve, view, plot, origin));
    }
    if is_live_drag(response)
        && let Some(pointer) = response.interact_pointer_pos()
        && let Some(drag) = &mut memory.drag
    {
        drag.follow(
            plot,
            pointer,
            ui.input(|input| input.modifiers.shift),
            &target.range,
        );
        if let Grab::Key(index) = drag.grab {
            memory.selection = Selection::key(&drag.preview, index);
        }
    }
    let Some(pointer) = response.interact_pointer_pos() else {
        return;
    };
    let under = hit(view, plot, curve, segment, pointer);
    if response.clicked() {
        match under {
            Some(Hit::Grab(Grab::Key(index))) => memory.selection = Selection::key(curve, index),
            Some(Hit::Segment { first_key: index }) => {
                memory.selection = Selection::segment(curve, index);
            }
            Some(Hit::Grab(Grab::Handle { .. })) => {}
            None => memory.selection = None,
        }
    }
    if response.double_clicked() && plot.contains(pointer) && !matches!(under, Some(Hit::Grab(_))) {
        let at = TimeCode(view.frame_at(plot, pointer.x));
        if frame_in_clip(at, target.clip_duration) {
            target.submit(
                pending,
                Operation::UpsertEffectKeyframe {
                    clip: target.clip,
                    effect: target.effect,
                    name: target.name.to_owned(),
                    key: motion_plus_key(Some(curve), at, 0, target.range.clone()),
                },
            );
            memory.selection = Some(Selection::Key(at));
        }
    }
}

fn set_cursor(ui: &egui::Ui, held: Option<Grab>, hover: Option<Hit>) {
    let icon = match (held, hover) {
        (Some(_), _) => egui::CursorIcon::Grabbing,
        (None, Some(Hit::Grab(_))) => egui::CursorIcon::Grab,
        (None, Some(Hit::Segment { .. })) => egui::CursorIcon::PointingHand,
        (None, None) => return,
    };
    ui.ctx().set_cursor_icon(icon);
}

struct Scene<'scene> {
    rect: egui::Rect,
    plot: egui::Rect,
    view: GraphView,
    target: &'scene Target<'scene>,
    curve: &'scene AutomationCurve,
    selected: Option<(Selection, usize)>,
    hover: Option<Hit>,
    held: Option<Grab>,
}

impl Scene<'_> {
    fn active(&self, grab: Grab) -> bool {
        self.held == Some(grab) || self.hover == Some(Hit::Grab(grab))
    }
}

fn paint(ui: &egui::Ui, scene: &Scene<'_>) {
    let painter = ui.painter_at(scene.rect);
    paint_backdrop(&painter, scene);
    paint_curve(&painter, scene);
    paint_handles(&painter, scene);
    paint_keys(&painter, scene);
}

fn paint_backdrop(painter: &egui::Painter, scene: &Scene<'_>) {
    let (rect, plot, view) = (scene.rect, scene.plot, scene.view);
    painter.rect_filled(rect, radius::SM, color::LETTERBOX);
    let clip_start = view.x(plot, 0.0);
    let clip_end = view.x(plot, to_f64(scene.target.clip_duration.0));
    let span = egui::Rect::from_x_y_ranges(
        clip_start.max(plot.left())..=clip_end.min(plot.right()),
        rect.top()..=plot.bottom(),
    );
    if span.is_positive() {
        painter.rect_filled(span, radius::NONE, color::PANEL);
    }
    theme::paint_inset_well(painter, rect, radius::px(radius::SM));
    let grid = egui::Stroke::new(1.0, color::BORDER_SUBTLE);
    painter.hline(plot.x_range(), plot.top(), grid);
    painter.hline(plot.x_range(), plot.bottom(), grid);
    let font = egui::FontId::monospace(type_size::MICRO);
    let label_x = plot.left() - PLOT_INSET;
    painter.text(
        egui::pos2(label_x, plot.top()),
        egui::Align2::RIGHT_CENTER,
        scene.target.unit.label(view.high),
        font.clone(),
        color::TEXT_MUTED,
    );
    painter.text(
        egui::pos2(label_x, plot.bottom()),
        egui::Align2::RIGHT_CENTER,
        scene.target.unit.label(view.low),
        font.clone(),
        color::TEXT_MUTED,
    );
    let left = view.first.max(0).min(view.last);
    let right = scene.target.clip_duration.0.min(view.last).max(left);
    for (x, label, align) in [
        (
            view.x(plot, to_f64(left)),
            left.to_string(),
            egui::Align2::LEFT_TOP,
        ),
        (
            view.x(plot, to_f64(right)),
            format!("{right} f"),
            egui::Align2::RIGHT_TOP,
        ),
    ] {
        if plot.x_range().contains(x) {
            painter.vline(
                x,
                plot.y_range(),
                egui::Stroke::new(1.0, color::BORDER_STRONG),
            );
            painter.text(
                egui::pos2(x, plot.bottom() + space::HALF),
                align,
                label,
                font.clone(),
                color::TEXT_MUTED,
            );
        }
    }
    if let Some(segment) = selected_segment(scene.selected)
        && let (Some(start), Some(end)) = (
            scene.curve.keyframes.get(segment),
            scene.curve.keyframes.get(segment + 1),
        )
    {
        let band = egui::Rect::from_x_y_ranges(
            view.x(plot, to_f64(start.at.0))..=view.x(plot, to_f64(end.at.0)),
            plot.y_range(),
        );
        painter.rect_filled(band, radius::NONE, color::ACCENT_WASH);
    }
    let playhead = view.x(plot, to_f64(scene.target.playhead.0));
    if plot.x_range().contains(playhead) {
        painter.vline(
            playhead,
            rect.y_range(),
            egui::Stroke::new(1.5, color::ACCENT),
        );
    }
}

fn paint_curve(painter: &egui::Painter, scene: &Scene<'_>) {
    let (plot, view, curve) = (scene.plot, scene.view, scene.curve);
    let (Some(first), Some(last)) = (curve.keyframes.first(), curve.keyframes.last()) else {
        return;
    };
    let tail = egui::Stroke::new(1.0, color::BORDER_STRONG);
    let head = view.point(plot, first.at.0, first.value);
    let end = view.point(plot, last.at.0, last.value);
    painter.hline(plot.left()..=head.x, head.y, tail);
    painter.hline(end.x..=plot.right(), end.y, tail);
    for (index, pair) in curve.keyframes.windows(2).enumerate() {
        let selected = selected_segment(scene.selected) == Some(index);
        let emphasis = selected || scene.hover == Some(Hit::Segment { first_key: index });
        let tint = if selected {
            color::ACCENT
        } else {
            color::TEXT_PRIMARY
        };
        let width = CURVE_STROKE + if emphasis { 0.6 } else { 0.0 };
        painter.add(egui::Shape::line(
            segment_points(view, plot, &pair[0], &pair[1]),
            egui::Stroke::new(width, tint),
        ));
        if pair[0].interpolation == KeyframeInterpolation::Hold {
            let step = view.x(plot, to_f64(pair[1].at.0));
            painter.extend(egui::Shape::dashed_line(
                &[
                    egui::pos2(step, view.y(plot, to_f64(pair[0].value))),
                    view.point(plot, pair[1].at.0, pair[1].value),
                ],
                egui::Stroke::new(1.0, tint),
                3.0,
                2.0,
            ));
        }
    }
}

fn paint_handles(painter: &egui::Painter, scene: &Scene<'_>) {
    let Some(segment) = selected_segment(scene.selected) else {
        return;
    };
    let (Some(start), Some(end), Some(points)) = (
        scene.curve.keyframes.get(segment),
        scene.curve.keyframes.get(segment + 1),
        handle_points(scene.view, scene.plot, scene.curve, segment),
    ) else {
        return;
    };
    let custom = matches!(start.interpolation, KeyframeInterpolation::Bezier { .. });
    let (arm, mark) = if custom {
        (color::TEXT_SECONDARY, color::ACCENT)
    } else {
        (color::BORDER_STRONG, color::TEXT_MUTED)
    };
    let anchors = [start, end].map(|key| scene.view.point(scene.plot, key.at.0, key.value));
    for ((side, handle), anchor) in [HandleEnd::Out, HandleEnd::In]
        .into_iter()
        .zip(points)
        .zip(anchors)
    {
        painter.line_segment([anchor, handle], egui::Stroke::new(1.0, arm));
        let grown = if scene.active(Grab::Handle { segment, end: side }) {
            HOVER_GROWTH
        } else {
            0.0
        };
        if custom {
            painter.circle_filled(handle, HANDLE_RADIUS + grown, mark);
        } else {
            painter.circle_stroke(handle, HANDLE_RADIUS + grown, egui::Stroke::new(1.0, mark));
        }
    }
}

fn paint_keys(painter: &egui::Painter, scene: &Scene<'_>) {
    for (index, key) in scene.curve.keyframes.iter().enumerate() {
        let centre = scene.view.point(scene.plot, key.at.0, key.value);
        let selected = selected_key(scene.selected) == Some(index);
        let inside = frame_in_clip(key.at, scene.target.clip_duration);
        let fill = if selected {
            color::ACCENT
        } else if inside {
            color::TEXT_PRIMARY
        } else {
            color::TEXT_MUTED
        };
        let stroke = if selected {
            egui::Stroke::new(1.5, color::TEXT_PRIMARY)
        } else {
            egui::Stroke::new(1.0, color::LETTERBOX)
        };
        let reach = KEY_RADIUS
            + if scene.active(Grab::Key(index)) {
                HOVER_GROWTH
            } else {
                0.0
            };
        painter.add(egui::Shape::convex_polygon(
            theme::diamond(centre, reach),
            fill,
            stroke,
        ));
    }
}

fn caption_text(text: impl Into<String>, tint: egui::Color32) -> egui::RichText {
    egui::RichText::new(text)
        .size(type_size::CAPTION)
        .color(tint)
}

fn caption(
    ui: &mut egui::Ui,
    target: &Target<'_>,
    curve: &AutomationCurve,
    selected: Option<(Selection, usize)>,
    pending: &mut InspectorEdits,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = space::ONE;
        match selected {
            None => {
                ui.label(caption_text(NO_SELECTION_HINT, color::TEXT_MUTED));
            }
            Some((Selection::Key(_), index)) => key_caption(ui, target, curve, index),
            Some((Selection::Segment { .. }, index)) => {
                segment_caption(ui, target, curve, index, pending);
            }
        }
    });
}

fn key_caption(ui: &mut egui::Ui, target: &Target<'_>, curve: &AutomationCurve, index: usize) {
    let Some(key) = curve.keyframes.get(index) else {
        return;
    };
    ui.label(caption_text(
        format!("Key {} of {}", index + 1, curve.keyframes.len()),
        color::TEXT_PRIMARY,
    ))
    .on_hover_text(KEY_HOVER);
    ui.label(
        caption_text(
            format!("{} f · {}", key.at.0, target.unit.label(key.value)),
            color::TEXT_SECONDARY,
        )
        .monospace(),
    );
    if !frame_in_clip(key.at, target.clip_duration) {
        ui.label(caption_text(OUTSIDE_NOTE, color::TEXT_MUTED));
    }
}

fn segment_caption(
    ui: &mut egui::Ui,
    target: &Target<'_>,
    curve: &AutomationCurve,
    index: usize,
    pending: &mut InspectorEdits,
) {
    let (Some(start), Some(end)) = (curve.keyframes.get(index), curve.keyframes.get(index + 1))
    else {
        return;
    };
    ui.label(
        caption_text(
            format!("{} f → {} f", start.at.0, end.at.0),
            color::TEXT_PRIMARY,
        )
        .monospace(),
    );
    let mut choice = None;
    for option in KEYFRAME_INTERPOLATIONS {
        if ui
            .selectable_label(start.interpolation == option, interpolation_label(option))
            .clicked()
        {
            choice = Some(option);
        }
    }
    let custom = custom_from(start.interpolation);
    let chip = ui
        .selectable_label(
            matches!(start.interpolation, KeyframeInterpolation::Bezier { .. }),
            interpolation_label(custom),
        )
        .on_hover_text(CUSTOM_HOVER);
    crate::mixer_ui::record_strip_rect("motion_graph_custom", chip.rect);
    if chip.clicked() {
        choice = Some(custom);
    }
    if let Some(choice) = choice
        && choice != start.interpolation
    {
        target.submit(
            pending,
            target.write(with_interpolation(curve, index, choice)),
        );
    }
    if start.value == end.value {
        ui.label(caption_text(FLAT_NOTE, color::TEXT_MUTED));
    }
    if let KeyframeInterpolation::Bezier { x1, y1, x2, y2 } = start.interpolation {
        ui.end_row();
        handle_fields(ui, target, curve, index, [x1, y1, x2, y2], pending);
    }
}

fn handle_fields(
    ui: &mut egui::Ui,
    target: &Target<'_>,
    curve: &AutomationCurve,
    index: usize,
    before: [u8; 4],
    pending: &mut InspectorEdits,
) {
    let mut handles = before;
    let mut live = false;
    let mut changed = false;
    let [x1, y1, x2, y2] = &mut handles;
    for (handle, label, hover) in [
        (
            x1,
            "Out time",
            "Time through the segment at the outgoing handle",
        ),
        (y1, "value", "Change in value at the outgoing handle"),
        (
            x2,
            "In time",
            "Time through the segment at the incoming handle",
        ),
        (y2, "value", "Change in value at the incoming handle"),
    ] {
        ui.label(caption_text(label, color::TEXT_MUTED));
        let field = ui
            .add(intent_drag_value(handle, |field| {
                field
                    .range(u8::MIN..=u8::MAX)
                    .update_while_editing(false)
                    .custom_formatter(|value, _| format_percent(value))
                    .custom_parser(parse_percent)
            }))
            .on_hover_text(hover);
        if field.drag_started() {
            pending.begin_gesture();
        }
        live |= is_live_drag(&field);
        changed |= relative_value_changed(&field);
    }
    if !changed || handles == before {
        return;
    }
    let operation = target.write(with_interpolation(curve, index, bezier(handles)));
    if live {
        let key = format!(
            "{}:handles",
            motion_coalesce_key(target.clip, target.effect, target.name)
        );
        pending.push_live_value(operation, key, false);
    } else {
        target.submit(pending, operation);
    }
}

fn format_percent(value: f64) -> String {
    format!("{:.1}%", value * 100.0 / f64::from(u8::MAX))
}

fn parse_percent(text: &str) -> Option<f64> {
    text.trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|percent| percent.is_finite())
        .map(|percent| (percent * f64::from(u8::MAX) / 100.0).round())
}

#[cfg(test)]
mod tests {
    use kinewright_core::{AssetId, Clip, Document};
    use kinewright_project::operation_actor::Core;

    use super::*;
    use crate::inspector_ui::{
        mo2_parity::mo2_document,
        review_c2_inspector::{param_row_frame, route, undo},
        tests::{media_clip, motion_opacity_effect},
    };

    const RANGE: RangeInclusive<i64> = 0..=100;

    fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
        Keyframe {
            at: TimeCode(at),
            value,
            interpolation,
            tangent_in: 0,
            tangent_out: 0,
        }
    }

    fn curve(keys: &[Keyframe]) -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: keys.to_vec(),
        }
    }

    fn plot() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(300.0, 100.0))
    }

    fn percent(effect: &Effect) -> &AutomationCurve {
        effect.keyframes.get("percent").expect("a keyed percent")
    }

    fn with_percent(curve: AutomationCurve) -> Effect {
        let mut effect = motion_opacity_effect();
        effect.keyframes.insert("percent".to_owned(), curve);
        effect
    }

    #[test]
    fn the_view_holds_every_key_and_the_clip_and_never_collapses() {
        let effect = motion_opacity_effect();
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        assert!(view.first <= -20 && view.last >= 29, "{view:?}");
        assert_eq!((view.low, view.high), (0, 100), "padding stays in range");

        let flat = curve(&[
            key(0, 40, KeyframeInterpolation::Linear),
            key(10, 40, KeyframeInterpolation::Linear),
        ]);
        let view = GraphView::fit(&flat, &RANGE, TimeCode(30));
        assert!(
            view.low < 40 && 40 < view.high,
            "a flat curve sits inside a band: {view:?}"
        );

        let pinned = curve(&[key(5, 100, KeyframeInterpolation::Linear)]);
        let view = GraphView::fit(&pinned, &RANGE, TimeCode(0));
        assert!(view.high > view.low && view.high == 100, "{view:?}");
        assert!(view.first < 5 && view.last > 5, "{view:?}");
    }

    #[test]
    fn fitting_a_short_exit_on_a_long_clip_separates_its_handles() {
        let exit = curve(&[
            key(7190, 100, KeyframeInterpolation::EaseInOut),
            key(7199, 0, KeyframeInterpolation::Linear),
        ]);
        let mut view = GraphView::fit(&exit, &RANGE, TimeCode(7200));
        view.zoom_to_keys(&exit);
        let [out, into] = handle_points(view, plot(), &exit, 0).unwrap();
        assert!(into.x - out.x > 70.0);
        for point in [out, into] {
            assert!(matches!(
                hit(view, plot(), &exit, Some(0), point),
                Some(Hit::Grab(Grab::Handle { .. }))
            ));
        }
        assert_eq!(view.frame_at(plot(), view.x(plot(), 7194.0)), 7194);
    }

    #[test]
    fn plot_positions_map_back_to_the_same_frame_and_value() {
        let view = GraphView {
            first: -22,
            last: 31,
            low: 0,
            high: 100,
        };
        for (frame, value) in [(-20, 0), (0, 50), (15, 100), (29, 73)] {
            let point = view.point(plot(), frame, value);
            assert_eq!(view.frame_at(plot(), point.x), frame);
            assert_eq!(view.value_at(plot(), point.y), value);
        }
    }

    #[test]
    fn a_preset_turns_custom_without_changing_its_shape() {
        for preset in [
            KeyframeInterpolation::Linear,
            KeyframeInterpolation::EaseIn,
            KeyframeInterpolation::EaseOut,
            KeyframeInterpolation::EaseInOut,
        ] {
            let custom = custom_from(preset);
            assert!(matches!(custom, KeyframeInterpolation::Bezier { .. }));
            for step in 0..=20 {
                let elapsed = step * 50_000;
                let drift = (ease_kernel(elapsed, custom) - ease_kernel(elapsed, preset)).abs();
                assert!(drift <= 5_000, "{preset:?} at {elapsed}: {drift}");
            }
        }
        assert_eq!(
            custom_from(KeyframeInterpolation::Hold),
            custom_from(KeyframeInterpolation::EaseInOut)
        );
        assert_eq!(bezier_handles(KeyframeInterpolation::Hold), None);
        let custom = bezier([10, 20, 30, 40]);
        assert_eq!(
            custom_from(custom),
            custom,
            "a custom segment keeps its handles"
        );
        assert_eq!(interpolation_label(custom), "Bézier");
    }

    #[test]
    fn the_drawn_curve_is_the_curve_that_plays() {
        for interpolation in [
            KeyframeInterpolation::Linear,
            KeyframeInterpolation::EaseIn,
            KeyframeInterpolation::EaseOut,
            KeyframeInterpolation::EaseInOut,
            bezier([200, 10, 40, 250]),
        ] {
            let keys = curve(&[
                key(0, -40, interpolation),
                key(30, 60, KeyframeInterpolation::Linear),
            ]);
            let (start, end) = (&keys.keyframes[0], &keys.keyframes[1]);
            for frame in 0..=30_i32 {
                let drawn = round_i64(segment_value(start, end, f64::from(frame) / 30.0));
                let plays = keys.value_at(TimeCode(i64::from(frame))).expect("keyed");
                assert!(
                    (drawn - plays).abs() <= 1,
                    "{interpolation:?} at {frame}: {drawn} vs {plays}"
                );
            }
        }
        let held = curve(&[
            key(0, 10, KeyframeInterpolation::Hold),
            key(30, 60, KeyframeInterpolation::Linear),
        ]);
        let view = GraphView::fit(&held, &RANGE, TimeCode(30));
        let run = segment_points(view, plot(), &held.keyframes[0], &held.keyframes[1]);
        assert_eq!(run.len(), 2, "a hold is one flat run");
        assert!((run[0].y - run[1].y).abs() < f32::EPSILON);
    }

    #[test]
    fn a_dragged_key_stays_between_its_neighbours_and_in_range() {
        let effect = motion_opacity_effect();
        let curve = percent(&effect);
        let early = move_key(curve, 1, -500, 50, &RANGE);
        assert_eq!(
            early.keyframes[1].at,
            TimeCode(-19),
            "stops after the kept key"
        );
        let late = move_key(curve, 1, 400, 500, &RANGE);
        assert_eq!(
            (late.keyframes[1].at, late.keyframes[1].value),
            (TimeCode(14), 100)
        );
        for moved in [&early, &late] {
            assert_eq!(
                moved.keyframes[0], curve.keyframes[0],
                "the kept key is untouched"
            );
            assert_eq!(moved.keyframes[2], curve.keyframes[2]);
            assert_eq!(
                moved.keyframes[1].interpolation,
                curve.keyframes[1].interpolation
            );
            assert!(moved.validate_ordered().is_ok());
        }
    }

    #[test]
    fn handles_stay_in_their_segment_and_flat_segments_keep_room() {
        let view = GraphView {
            first: 0,
            last: 10,
            low: 0,
            high: 100,
        };
        let start = key(0, 40, KeyframeInterpolation::Linear);
        let end = key(10, 40, KeyframeInterpolation::Linear);
        let frame = HandleFrame::new(view, plot(), &start, &end).expect("room for handles");
        assert!(frame.extent.y.abs() >= MIN_HANDLE_BOX, "{frame:?}");
        let far = frame.origin + frame.extent * 3.0;
        assert_eq!(frame.handle_at(far), [255, 255]);
        assert_eq!(frame.handle_at(frame.origin - frame.extent), [0, 0]);
        let middle = frame.point([128, 64]);
        assert_eq!(frame.handle_at(middle), [128, 64]);
    }

    #[test]
    fn a_selection_lets_go_when_its_key_is_gone() {
        let effect = motion_opacity_effect();
        let curve = percent(&effect);
        assert_eq!(Selection::Key(TimeCode(15)).resolve(curve), Some(2));
        assert_eq!(
            Selection::Segment {
                starts_at: TimeCode(0)
            }
            .resolve(curve),
            Some(1)
        );
        assert_eq!(
            Selection::Segment {
                starts_at: TimeCode(15)
            }
            .resolve(curve),
            None,
            "last key starts nothing"
        );
        assert_eq!(Selection::Key(TimeCode(7)).resolve(curve), None);
    }

    /// One animated parameter on its own context, with a clock that only
    /// moves forward so separate presses never read as a double click.
    struct Bench {
        param: &'static str,
        ctx: egui::Context,
        time: f64,
    }

    struct Frame {
        output: egui::FullOutput,
        pending: InspectorEdits,
        rects: Vec<(String, egui::Rect)>,
    }

    impl Frame {
        fn rect(&self, name: &str) -> Option<egui::Rect> {
            self.rects
                .iter()
                .find(|(recorded, _)| recorded == name)
                .map(|(_, rect)| *rect)
        }

        fn diamonds(&self) -> Vec<egui::Pos2> {
            fn collect(shape: &egui::Shape, into: &mut Vec<egui::Pos2>) {
                match shape {
                    egui::Shape::Path(path) if path.closed && path.points.len() == 4 => {
                        into.push(egui::Rect::from_points(&path.points).center());
                    }
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, into);
                        }
                    }
                    _ => {}
                }
            }
            let mut found = Vec::new();
            for clipped in &self.output.shapes {
                collect(&clipped.shape, &mut found);
            }
            found
        }
    }

    fn press_events(at: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    impl Bench {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            Self {
                ctx,
                time: 0.0,
                param: "percent",
            }
        }

        fn frame(&mut self, effect: &Effect, events: Vec<egui::Event>) -> Frame {
            self.time += 0.1;
            let _ = crate::mixer_ui::take_strip_rects();
            let (output, pending) = param_row_frame(
                &self.ctx,
                ClipId(1),
                effect,
                self.param,
                9,
                events,
                self.time,
            );
            Frame {
                output,
                pending,
                rects: crate::mixer_ui::take_strip_rects(),
            }
        }

        fn click(&mut self, effect: &Effect, at: egui::Pos2) -> Frame {
            let _ = self.frame(effect, press_events(at, true));
            let released = self.frame(effect, press_events(at, false));
            self.time += 0.5;
            released
        }

        fn press(&mut self, effect: &Effect, name: &str) -> Frame {
            let at = self
                .frame(effect, Vec::new())
                .rect(name)
                .unwrap_or_else(|| panic!("`{name}` is laid out"))
                .center();
            self.click(effect, at)
        }

        fn open(&mut self, effect: &Effect) -> egui::Rect {
            let _ = self.press(effect, "motion_graph_toggle");
            self.frame(effect, Vec::new())
                .rect("motion_graph_plot")
                .expect("the graph opens under its row")
        }

        fn drag(
            &mut self,
            on_press: &Effect,
            on_release: &Effect,
            from: egui::Pos2,
            to: egui::Pos2,
        ) -> Vec<Frame> {
            let halfway = from.lerp(to, 0.5);
            let mut frames = vec![self.frame(on_press, press_events(from, true))];
            frames.push(self.frame(on_press, vec![egui::Event::PointerMoved(halfway)]));
            frames.push(self.frame(on_release, vec![egui::Event::PointerMoved(to)]));
            frames.push(self.frame(on_release, press_events(to, false)));
            frames
        }
    }

    fn written(frame: &Frame) -> Vec<&AutomationCurve> {
        frame
            .pending
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::SetEffectKeyframes { name, curve, .. } if name == "percent" => {
                    Some(curve)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_graph_opens_from_keyed_numeric_rows_only() {
        let mut bench = Bench::new();
        let keyed = motion_opacity_effect();
        let closed = bench.frame(&keyed, Vec::new());
        assert!(closed.rect("motion_graph_toggle").is_some());
        assert!(
            closed.rect("motion_graph_plot").is_none(),
            "closed until asked"
        );
        let plot = bench.open(&keyed);
        assert!(plot.width() > 100.0 && plot.height() > 50.0, "{plot:?}");
        let painted = theme::painted_text(&bench.frame(&keyed, Vec::new()).output);
        assert!(
            painted.iter().any(|text| text == NO_SELECTION_HINT),
            "{painted:?}"
        );

        let mut unkeyed = motion_opacity_effect();
        unkeyed.keyframes.clear();
        assert!(
            bench
                .frame(&unkeyed, Vec::new())
                .rect("motion_graph_toggle")
                .is_none()
        );

        let graph = Graph::new(
            ClipId(1),
            &keyed,
            "enabled",
            Some(percent(&keyed)),
            0..=1,
            TimeCode(9),
            TimeCode(30),
        );
        assert!(
            graph.0.is_none(),
            "the enabled sibling is a switch, not a graph"
        );
    }

    #[test]
    fn model_graph_labels_and_selected_keys_use_inspector_units() {
        for (name, from, to, low, high, caption) in [
            (
                "rotation_y_tenths",
                -120,
                -40,
                "-13.1°",
                "-2.9°",
                "5 f · -12.0°",
            ),
            (
                "scale_basis_points",
                10125,
                10205,
                "101.14 %",
                "102.16 %",
                "5 f · 101.25 %",
            ),
            ("lens_mm", 50, 130, "39 mm", "141 mm", "5 f · 50 mm"),
        ] {
            let mut effect = motion_opacity_effect();
            effect.name = kinewright_core::MODEL_EFFECT.to_owned();
            effect.parameters = kinewright_core::ModelLook::default().parameters();
            check_graph_units(effect, name, from, to, [caption, low, high]);
        }
    }

    #[test]
    fn model_floor_graph_and_selected_keys_use_inspector_units() {
        for (name, from, to, labels) in [
            (
                "tilt_tenths",
                -120,
                -40,
                ["5 f · -12.0°", "-13.1°", "-2.9°"],
            ),
            (
                "height_basis_points",
                125,
                205,
                ["5 f · 1.25 %", "1.14 %", "2.16 %"],
            ),
            (
                "opacity_basis_points",
                125,
                205,
                ["5 f · 1.25 %", "1.14 %", "2.16 %"],
            ),
            (
                "softness_basis_points",
                125,
                205,
                ["5 f · 1.25 %", "1.14 %", "2.16 %"],
            ),
        ] {
            let mut effect = motion_opacity_effect();
            effect.name = kinewright_core::MODEL_FLOOR_EFFECT.to_owned();
            effect.parameters = kinewright_core::ModelFloorLook::default().parameters();
            check_graph_units(effect, name, from, to, labels);
        }
    }

    #[test]
    fn particle_graph_labels_and_selected_keys_use_inspector_units() {
        use kinewright_core::{PARTICLE_EFFECT, ParticlePreset};
        for (name, from, to, low, high, caption) in [
            (
                "direction_tenths",
                120,
                200,
                "10.9°",
                "21.1°",
                "5 f · 12.0°",
            ),
            (
                "size_basis_points",
                125,
                205,
                "1.14 %",
                "2.16 %",
                "5 f · 1.25 %",
            ),
            (
                "gravity_basis_points",
                -2000,
                -1200,
                "-21.01 %/s²",
                "-10.99 %/s²",
                "5 f · -20 %/s²",
            ),
            (
                "lifetime_ms",
                1000,
                1800,
                "899 ms",
                "1901 ms",
                "5 f · 1000 ms",
            ),
        ] {
            let mut effect = motion_opacity_effect();
            effect.name = PARTICLE_EFFECT.to_owned();
            effect.parameters = ParticlePreset::Sparks.look().parameters();
            check_graph_units(effect, name, from, to, [caption, low, high]);
        }
    }

    fn check_graph_units(
        mut effect: Effect,
        name: &'static str,
        from: i64,
        to: i64,
        labels: [&str; 3],
    ) {
        let mut bench = Bench {
            param: name,
            ..Bench::new()
        };
        effect.keyframes = [(
            name.to_owned(),
            curve(&[
                key(5, from, KeyframeInterpolation::Linear),
                key(15, to, KeyframeInterpolation::Linear),
            ]),
        )]
        .into();
        let plot = bench.open(&effect);
        let view = GraphView::fit(&effect.keyframes[name], &(-40_000..=40_000), TimeCode(30));
        let frame = bench.click(&effect, view.point(plot, 5, from));
        let painted = theme::painted_text(&frame.output);
        for label in labels {
            assert!(
                painted.iter().any(|text| text == label),
                "missing {label} for {name}: {painted:?}"
            );
        }
        assert!(frame.pending.operations.is_empty());
    }

    #[test]
    fn delete_in_the_graph_removes_only_the_selected_key() {
        let effect = motion_opacity_effect();
        let mut bench = Bench::new();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        bench.click(&effect, view.point(plot, 15, 100));
        assert!(graph_has_focus(&bench.ctx));
        let delete = egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let frame = bench.frame(&effect, vec![delete.clone()]);
        assert!(matches!(
            frame.pending.operations.as_slice(),
            [Operation::RemoveEffectKeyframe {
                at: TimeCode(15),
                ..
            }]
        ));
        assert!(
            bench
                .frame(&effect, vec![delete])
                .pending
                .operations
                .is_empty()
        );
    }

    #[test]
    fn every_handle_coordinate_survives_percent_entry() {
        for coordinate in u8::MIN..=u8::MAX {
            let value = f64::from(coordinate);
            assert_eq!(parse_percent(&format_percent(value)), Some(value));
        }
        assert_eq!(parse_percent("50%"), Some(128.0));
        assert_eq!(parse_percent("NaN"), None);
    }

    #[test]
    fn an_unapplied_drag_does_not_block_the_next_drag() {
        let effect = motion_opacity_effect();
        let mut bench = Bench::new();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        let from = view.point(plot, 15, 100);
        for distance in [20.0, 30.0] {
            let frames = bench.drag(&effect, &effect, from, from + egui::vec2(0.0, distance));
            assert_eq!(frames[3].pending.graph_edit, Some(ClipId(1)));
            assert_eq!(written(&frames[3]).len(), 1);
        }
    }

    #[test]
    fn a_key_drag_previews_live_and_writes_one_undoable_edit_on_release() {
        let effect = motion_opacity_effect();
        let mut document_clip: Clip = media_clip(ClipId(1), AssetId(1), None);
        document_clip.effects = vec![effect.clone()];
        let document: Document = mo2_document(document_clip);
        let core = Core::for_test(document.clone()).expect("a test core");

        let mut bench = Bench::new();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        let from = view.point(plot, 15, 100);
        let to = from + egui::vec2(-25.0, 30.0);
        let frames = bench.drag(&effect, &effect, from, to);

        let moving = &frames[2];
        assert!(
            written(moving).is_empty(),
            "a drag writes nothing while it moves"
        );
        let snapped = view.point(plot, view.frame_at(plot, to.x), view.value_at(plot, to.y));
        assert!(
            moving
                .diamonds()
                .iter()
                .any(|centre| centre.distance(snapped) < 1.0),
            "the held key is painted where the pointer put it: {snapped:?} in {:?}",
            moving.diamonds()
        );
        let release = &frames[3];
        let [moved] = written(release)[..] else {
            panic!("one edit on release: {:?}", release.pending.operations);
        };
        assert_eq!(release.pending.coalesce_key, None, "a discrete edit");
        let original = percent(&effect);
        assert_eq!(
            moved.keyframes[0], original.keyframes[0],
            "the kept key stays"
        );
        assert_eq!(moved.keyframes[1], original.keyframes[1]);
        assert!(moved.keyframes[2].at < TimeCode(15) && moved.keyframes[2].at > TimeCode(0));
        assert!(moved.keyframes[2].value < 100);

        let moved = moved.clone();
        let curve_of = |document: &Document| {
            document.tracks[0].clips[0].effects[0]
                .keyframes
                .get("percent")
                .cloned()
        };
        let edited = route(
            &core,
            frames.into_iter().map(|frame| frame.pending).collect(),
        );
        assert_eq!(curve_of(&edited), Some(moved));
        assert_eq!(
            curve_of(&undo(&core)),
            Some(original.clone()),
            "one undo restores the pre-drag curve"
        );
    }

    #[test]
    fn a_segment_turns_custom_and_its_handles_drag() {
        let mut bench = Bench::new();
        let effect = motion_opacity_effect();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        let inside = egui::pos2(view.x(plot, 7.0), plot.center().y + 20.0);
        let _ = bench.click(&effect, inside);
        let painted = theme::painted_text(&bench.frame(&effect, Vec::new()).output);
        assert!(
            painted.iter().any(|text| text == "0 f → 15 f"),
            "{painted:?}"
        );

        let chosen = bench.press(&effect, "motion_graph_custom");
        let [custom] = written(&chosen)[..] else {
            panic!("one edit: {:?}", chosen.pending.operations);
        };
        assert_eq!(
            custom.keyframes[1].interpolation,
            custom_from(KeyframeInterpolation::Linear),
            "Bézier starts from the shape the segment had"
        );

        let custom = with_percent(custom.clone());
        let curve = percent(&custom);
        let [out, _] = handle_points(view, plot, curve, 1).expect("the selected segment's handles");
        let frames = bench.drag(&custom, &custom, out, out + egui::vec2(30.0, 20.0));
        assert!(frames[..3].iter().all(|frame| written(frame).is_empty()));
        let [shaped] = written(&frames[3])[..] else {
            panic!("one edit on release: {:?}", frames[3].pending.operations);
        };
        let KeyframeInterpolation::Bezier { x1, y1, x2, y2 } = shaped.keyframes[1].interpolation
        else {
            panic!("still custom: {shaped:?}");
        };
        assert!(
            x1 > 85 && y1 < 85,
            "the out handle followed the pointer: {x1} {y1}"
        );
        assert_eq!((x2, y2), (170, 170), "the in handle stayed put");
        assert_eq!(shaped.keyframes[2], curve.keyframes[2]);
    }

    #[test]
    fn a_document_change_mid_drag_cancels_it_without_writing() {
        let mut bench = Bench::new();
        let effect = motion_opacity_effect();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        let from = view.point(plot, 0, 50);
        let mut agent_edit = percent(&effect).clone();
        agent_edit.keyframes[2].value = 90;
        let changed = with_percent(agent_edit);
        let frames = bench.drag(&effect, &changed, from, from + egui::vec2(20.0, -20.0));
        assert!(
            frames.iter().all(|frame| written(frame).is_empty()),
            "a cancelled drag writes nothing"
        );
    }

    #[test]
    fn a_double_click_adds_a_key_on_the_curve_inside_the_clip() {
        let mut bench = Bench::new();
        let effect = motion_opacity_effect();
        let plot = bench.open(&effect);
        let view = GraphView::fit(percent(&effect), &RANGE, TimeCode(30));
        let at = egui::pos2(view.x(plot, 22.0), plot.center().y);
        let _ = bench.frame(&effect, press_events(at, true));
        let _ = bench.frame(&effect, press_events(at, false));
        let _ = bench.frame(&effect, press_events(at, true));
        let second = bench.frame(&effect, press_events(at, false));
        let added: Vec<_> = second
            .pending
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::UpsertEffectKeyframe { key, .. } => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 1, "{:?}", second.pending.operations);
        assert_eq!(added[0].at, TimeCode(22));
        assert_eq!(added[0].value, 100, "it holds the curve's value there");
    }
}
