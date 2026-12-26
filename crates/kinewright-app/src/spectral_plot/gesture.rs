use eframe::egui::{CursorIcon, Pos2, Rect, Vec2};

use super::{Axes, NYQUIST, Point, SpectralSelection};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Start,
    End,
}

fn edge(value: f32, start: f32, end: f32) -> Option<Edge> {
    let a = (value - start).abs();
    let b = (value - end).abs();
    let inside = a.max(b) <= (end - start).abs();
    let reach = if inside {
        ((end - start).abs() / 3.).min(5.)
    } else {
        5.
    };
    (a.min(b) <= reach).then_some(if a < b { Edge::Start } else { Edge::End })
}

#[derive(Clone, Copy)]
enum Action {
    Draw,
    Move,
    Resize(Option<Edge>, Option<Edge>),
}

impl Action {
    fn hit(pos: Pos2, selection: Option<Rect>) -> Self {
        let Some(rect) = selection.filter(|r| r.expand(5.).contains(pos)) else {
            return Self::Draw;
        };
        match (
            edge(pos.x, rect.left(), rect.right()),
            edge(pos.y, rect.bottom(), rect.top()),
        ) {
            (None, None) => Self::Move,
            (x, y) => Self::Resize(x, y),
        }
    }

    fn cursor(self) -> CursorIcon {
        match self {
            Self::Draw => CursorIcon::Crosshair,
            Self::Move => CursorIcon::Move,
            Self::Resize(Some(x), Some(y)) if x == y => CursorIcon::ResizeNeSw,
            Self::Resize(Some(_), Some(_)) => CursorIcon::ResizeNwSe,
            Self::Resize(Some(_), None) => CursorIcon::ResizeHorizontal,
            Self::Resize(None, _) => CursorIcon::ResizeVertical,
        }
    }
}

pub(super) struct Drag {
    anchor: Point,
    grab: Vec2,
    action: Action,
    pub(super) original: Option<SpectralSelection>,
}

impl Drag {
    pub(super) fn begin(axes: &Axes<'_>, pos: Pos2, original: Option<&SpectralSelection>) -> Self {
        let selected = original.and_then(|s| axes.selection_rect(s));
        let action = Action::hit(pos, selected);
        // Apply the pointer offset in plot coordinates. The vertical scale is logarithmic.
        let mut grip = pos;
        if let (Action::Resize(x, y), Some(rect)) = (action, selected) {
            grip.x = match x {
                Some(Edge::Start) => rect.left(),
                Some(Edge::End) => rect.right(),
                None => pos.x,
            };
            grip.y = match y {
                Some(Edge::Start) => rect.bottom(),
                Some(Edge::End) => rect.top(),
                None => pos.y,
            };
        }
        Self {
            anchor: axes.point(grip),
            grab: pos - grip,
            action,
            original: original.cloned(),
        }
    }

    pub(super) fn cursor(&self) -> CursorIcon {
        self.action.cursor()
    }

    pub(super) fn update(&self, axes: &Axes<'_>, pos: Pos2) -> Option<SpectralSelection> {
        let view = axes.view;
        let now = axes.point(pos - self.grab);
        let anchor = self.anchor;
        if now == anchor {
            return self.original.clone();
        }
        let shifted = |edge: u64| {
            if now.frame >= anchor.frame {
                edge.saturating_add(now.frame - anchor.frame)
            } else {
                edge.saturating_sub(anchor.frame - now.frame)
            }
        };
        let shifted_hz = |edge: u32| (edge + now.hz).saturating_sub(anchor.hz);
        match self.action {
            Action::Draw => {
                let frames = anchor.frame.min(now.frame)..anchor.frame.max(now.frame);
                let band_hz = anchor.hz.min(now.hz)..anchor.hz.max(now.hz);
                if frames.is_empty() || band_hz.is_empty() {
                    return self.original.clone();
                }
                Some(SpectralSelection { frames, band_hz })
            }
            Action::Move => {
                let mut next = self.original.clone()?;
                let length = next.frames.end - next.frames.start;
                // A zoom may have put one edge outside the view. Allow
                // motion back into view without exposing new source samples
                // beyond either end of the known range.
                let start = shifted(next.frames.start).clamp(
                    view.start.min(next.frames.start),
                    view.end.max(next.frames.end) - length,
                );
                next.frames = start..start + length;
                let width = next.band_hz.end - next.band_hz.start;
                let low = shifted_hz(next.band_hz.start).min(NYQUIST - width);
                next.band_hz = low..low + width;
                Some(next)
            }
            Action::Resize(x, y) => {
                let mut next = self.original.clone()?;
                match x.filter(|_| now.frame != anchor.frame) {
                    Some(Edge::Start) => {
                        next.frames.start = now
                            .frame
                            .clamp(view.start, next.frames.end.min(view.end) - 1);
                    }
                    Some(Edge::End) => {
                        next.frames.end = now
                            .frame
                            .clamp(next.frames.start.max(view.start) + 1, view.end);
                    }
                    None => {}
                }
                match y.filter(|_| now.hz != anchor.hz) {
                    Some(Edge::Start) => {
                        next.band_hz.start = now.hz.min(next.band_hz.end - 1);
                    }
                    Some(Edge::End) => {
                        next.band_hz.end = now.hz.clamp(next.band_hz.start + 1, NYQUIST);
                    }
                    None => {}
                }
                Some(next)
            }
        }
    }
}
