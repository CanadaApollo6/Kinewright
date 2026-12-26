use std::ops::Range;

use eframe::egui::{
    self, Key, PointerButton, Pos2, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2,
};
use kinewright_media::spectral::Spectrogram;

use crate::theme::color;
use axes::{Axes, Point, frequency};
use density::Density;
use gesture::Drag;

mod axes;
mod density;
mod gesture;
#[cfg(test)]
mod tests;

const NYQUIST: u32 = 24_000;

/// Half-open absolute 48 kHz source frames and band edges in Hz.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SpectralSelection {
    pub frames: Range<u64>,
    pub band_hz: Range<u32>,
}

pub(crate) struct SpectralPlot {
    graph: Spectrogram,
    density: Option<Density>,
    drag: Option<Drag>,
}

impl SpectralPlot {
    /// Replace the plot when a fresh analysis arrives, including after zoom.
    pub(crate) fn new(graph: Spectrogram) -> Self {
        Self {
            graph,
            density: None,
            drag: None,
        }
    }

    /// Uses the available width. The response covers the data area and marks
    /// a change only when the user commits or clears a selection.
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        height: f32,
        selection: &mut Option<SpectralSelection>,
    ) -> Response {
        let (id, bounds) = ui.allocate_space(vec2(ui.available_width(), height.max(0.)));
        let mut rect = bounds;
        if bounds.width() >= 130. && bounds.height() >= 64. {
            rect.min += vec2(46., 8.);
            rect.max.y -= 20.;
        }
        let mut response = ui.interact(rect, id, Sense::drag());
        if !rect.is_positive() || self.graph.frames.is_empty() || self.graph.columns.is_empty() {
            self.drag = None;
            return response;
        }
        let axes = Axes {
            rect,
            view: &self.graph.frames,
        };
        let preview = interact(&mut response, &axes, &mut self.drag, selection);
        if ui.is_rect_visible(bounds) {
            Density::paint(&mut self.density, ui, rect, &self.graph);
            axes.paint(&ui.painter_at(bounds), bounds);
            if let Some(area) = preview.as_ref().and_then(|s| axes.selection_rect(s)) {
                paint_selection(&ui.painter_at(rect), area);
            }
        }
        response
    }
}

fn interact(
    response: &mut Response,
    axes: &Axes<'_>,
    drag: &mut Option<Drag>,
    selection: &mut Option<SpectralSelection>,
) -> Option<SpectralSelection> {
    let ctx = &response.ctx;
    if !response.enabled() || !ctx.input(|i| i.focused) {
        *drag = None;
        return selection.clone();
    }
    if (drag.is_some() || (selection.is_some() && (response.has_focus() || response.lost_focus())))
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
    {
        if drag.take().is_none() && selection.take().is_some() {
            response.mark_changed();
        }
        return selection.clone();
    }

    let to_local = |p: Pos2| {
        ctx.layer_transform_from_global(response.layer_id)
            .map_or(p, |t| t * p)
    };
    let mut event_start = 0;
    if response.drag_started_by(PointerButton::Primary)
        && let Some(origin) = ctx.input(|i| i.pointer.press_origin()).map(to_local)
        && axes.rect.contains(origin)
    {
        event_start = ctx.input(|i| {
            i.events
                .iter()
                .rposition(|event| {
                    matches!(
                        event,
                        egui::Event::PointerButton {
                            button: PointerButton::Primary,
                            pressed: true,
                            ..
                        }
                    )
                })
                .map_or(0, |at| at + 1)
        });
        response.request_focus();
        *drag = Some(Drag::begin(axes, origin, selection.as_ref()));
    }
    let Some(active) = drag.as_ref() else {
        if let Some(pos) = response.hover_pos() {
            ctx.set_cursor_icon(Drag::begin(axes, pos, selection.as_ref()).cursor());
        }
        return selection.clone();
    };
    if active.original != *selection {
        *drag = None;
        return selection.clone();
    }
    ctx.set_cursor_icon(active.cursor());
    let finish = ctx.input(|i| {
        i.events[event_start..]
            .iter()
            .find_map(|event| match event {
                egui::Event::PointerGone => Some(None),
                egui::Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed: false,
                    pos,
                    ..
                } => Some(Some(*pos)),
                _ => None,
            })
    });
    if let Some(release) = finish {
        let Some(pos) = release else {
            *drag = None;
            return selection.clone();
        };
        let next = active.update(axes, to_local(pos));
        *drag = None;
        if *selection != next {
            *selection = next;
            response.mark_changed();
        }
    } else if response.dragged_by(PointerButton::Primary)
        && let Some(pos) = ctx.input(|i| i.pointer.latest_pos())
    {
        return active.update(axes, to_local(pos));
    } else {
        *drag = None;
    }
    selection.clone()
}

fn paint_selection(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(rect, 0., color::ACCENT_WASH);
    painter.rect_stroke(
        rect,
        0.,
        Stroke::new(3., color::MEDIA_SCRIM_78),
        StrokeKind::Middle,
    );
    painter.rect_stroke(
        rect,
        0.,
        Stroke::new(1.5, color::ACCENT),
        StrokeKind::Middle,
    );
    for x in [rect.left(), rect.right()] {
        for y in [rect.top(), rect.bottom()] {
            painter.rect_filled(
                Rect::from_center_size(pos2(x, y), vec2(5., 5.)),
                1.,
                color::TEXT_PRIMARY,
            );
        }
    }
}
