use std::ops::Range;

use eframe::egui::{CursorIcon, Pos2, Rect};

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
    action: Action,
    pub(super) original: Option<SpectralSelection>,
}

impl Drag {
    pub(super) fn begin(axes: &Axes<'_>, pos: Pos2, original: Option<&SpectralSelection>) -> Self {
        Self {
            anchor: axes.point(pos),
            action: Action::hit(pos, original.and_then(|s| axes.selection_rect(s))),
            original: original.cloned(),
        }
    }

    pub(super) fn cursor(&self) -> CursorIcon {
        self.action.cursor()
    }

    pub(super) fn update(&self, now: Point, view: &Range<u64>) -> Option<SpectralSelection> {
        let anchor = self.anchor;
        if now == anchor {
            return self.original.clone();
        }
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
                if view.start <= next.frames.start && next.frames.end <= view.end {
                    let start = if now.frame >= anchor.frame {
                        next.frames
                            .start
                            .saturating_add(now.frame - anchor.frame)
                            .min(view.end - length)
                    } else {
                        next.frames
                            .start
                            .saturating_sub(anchor.frame - now.frame)
                            .max(view.start)
                    };
                    next.frames = start..start + length;
                }
                let width = next.band_hz.end - next.band_hz.start;
                let low = (next.band_hz.start + now.hz)
                    .saturating_sub(anchor.hz)
                    .min(NYQUIST - width);
                next.band_hz = low..low + width;
                Some(next)
            }
            Action::Resize(x, y) => {
                let mut next = self.original.clone()?;
                match x {
                    Some(Edge::Start) => next.frames.start = now.frame.min(next.frames.end - 1),
                    Some(Edge::End) => next.frames.end = now.frame.max(next.frames.start + 1),
                    None => {}
                }
                match y {
                    Some(Edge::Start) => next.band_hz.start = now.hz.min(next.band_hz.end - 1),
                    Some(Edge::End) => next.band_hz.end = now.hz.max(next.band_hz.start + 1),
                    None => {}
                }
                Some(next)
            }
        }
    }
}
