use std::ops::Range;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Stroke, emath::Numeric, pos2, vec2};

use super::{NYQUIST, SpectralSelection};
use crate::theme::{self, color};

const RATE: u64 = 48_000;
const KNEE: f64 = 500.;
const GRID: Stroke = Stroke {
    width: 1.,
    color: Color32::from_rgba_premultiplied(20, 20, 20, 20),
};

pub(super) fn frequency(fraction: f64) -> f64 {
    KNEE * ((1. + f64::from(NYQUIST) / KNEE).powf(fraction) - 1.)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Point {
    pub(super) frame: u64,
    pub(super) hz: u32,
}

pub(super) struct Axes<'a> {
    pub(super) view: &'a Range<u64>,
    pub(super) rect: Rect,
}

impl Axes<'_> {
    pub(super) fn point(&self, pos: Pos2) -> Point {
        let rect = self.rect;
        let pos = rect.clamp(pos);
        let time = f64::from(pos.x - rect.left()) / f64::from(rect.width());
        let height = f64::from(rect.bottom() - pos.y) / f64::from(rect.height());
        let offset = u64::from_f64((time * (self.view.end - self.view.start).to_f64()).round());
        Point {
            frame: self.view.start + offset,
            hz: u32::from_f64(frequency(height).round()),
        }
    }

    fn x(&self, frame: u64) -> f32 {
        if frame < self.view.start {
            return self.rect.left() - 8.;
        }
        if frame > self.view.end {
            return self.rect.right() + 8.;
        }
        let fraction =
            (frame - self.view.start).to_f64() / (self.view.end - self.view.start).to_f64();
        self.rect.left() + f32::from_f64(fraction) * self.rect.width()
    }

    fn y(&self, hz: u32) -> f32 {
        let fraction = (f64::from(hz) / KNEE).ln_1p() / (f64::from(NYQUIST) / KNEE).ln_1p();
        self.rect.bottom() - f32::from_f64(fraction) * self.rect.height()
    }

    pub(super) fn selection_rect(&self, s: &SpectralSelection) -> Option<Rect> {
        if s.frames.is_empty()
            || s.band_hz.is_empty()
            || s.band_hz.end > NYQUIST
            || s.frames.end <= self.view.start
            || s.frames.start >= self.view.end
        {
            return None;
        }
        Some(Rect::from_min_max(
            pos2(self.x(s.frames.start), self.y(s.band_hz.end)),
            pos2(self.x(s.frames.end), self.y(s.band_hz.start)),
        ))
    }

    pub(super) fn paint(&self, painter: &egui::Painter, bounds: Rect) {
        let rect = self.rect;
        if bounds.left() < rect.left() {
            let mut previous = f32::INFINITY;
            for hz in [
                0, 100, 250, 500, 1000, 2000, 3000, 4000, 6000, 8000, 12000, 16000, 24000,
            ] {
                let y = self.y(hz);
                if previous - y < 17. || (hz < NYQUIST && y - rect.top() < 17.) {
                    continue;
                }
                previous = y;
                let label = if hz >= 1000 {
                    format!("{} kHz", hz / 1000)
                } else {
                    format!("{hz} Hz")
                };
                painter.hline(rect.x_range(), y, GRID);
                painter.text(
                    pos2(rect.left() - 6., y),
                    Align2::RIGHT_CENTER,
                    label,
                    theme::ruler_font(),
                    color::TEXT_SECONDARY,
                );
            }
        }
        if bounds.bottom() > rect.bottom() {
            self.paint_time(painter);
        }
    }

    fn paint_time(&self, painter: &egui::Painter) {
        let rect = self.rect;
        let span = self.view.end - self.view.start;
        let min_step = span.to_f64() / (f64::from(rect.width()) / 65.).clamp(2., 40.);
        let step = [
            1,
            2,
            5,
            12,
            24,
            48,
            96,
            240,
            480,
            960,
            2400,
            4800,
            9600,
            12000,
            24000,
            RATE,
            2 * RATE,
            5 * RATE,
            10 * RATE,
            15 * RATE,
        ]
        .into_iter()
        .find(|s| s.to_f64() >= min_step)
        .unwrap_or(30 * RATE);
        let first = (step - self.view.start % step) % step;
        let mut right = f32::NEG_INFINITY;
        for i in 0..=40 {
            let offset = first + i * step;
            if offset > span {
                break;
            }
            let frame = self.view.start + offset;
            let x = self.x(frame);
            let precision = match step {
                1..48 => 5,
                48..480 => 3,
                480..4800 | 12000 => 2,
                4800 | 9600 | 24000 => 1,
                _ => 0,
            };
            let label = if precision == 0 {
                format!("{}s", frame / RATE)
            } else {
                let fraction = (frame % RATE) * 100_000 / RATE;
                let digits = format!("{fraction:05}");
                format!("{}.{}s", frame / RATE, &digits[..precision])
            };
            let galley = painter.layout_no_wrap(label, theme::ruler_font(), color::TEXT_SECONDARY);
            let width = galley.size().x;
            let left = (x - width * 0.5).min(rect.right() - width).max(rect.left());
            if left < right + 8. || width > rect.width() {
                continue;
            }
            painter.vline(x, rect.y_range(), GRID);
            painter.galley(
                pos2(left, rect.bottom()) + vec2(0., 4.),
                galley,
                color::TEXT_SECONDARY,
            );
            right = left + width;
        }
    }
}
