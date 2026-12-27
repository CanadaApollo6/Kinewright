use eframe::egui::{self, Align2, Color32, FontId, Painter, Rect, pos2, vec2};
use kinewright_core::{
    WorkingReference,
    hdr_scopes::{self, BINS, Evidence},
};

use super::{ScopeKind, color, type_size};
use crate::theme::radius;

const CHANNELS: [(&str, Color32); 4] = [
    ("R", Color32::from_rgb(250, 120, 125)),
    ("G", Color32::from_rgb(100, 215, 145)),
    ("B", Color32::from_rgb(120, 175, 250)),
    ("Y", color::ACCENT),
];

/// Leave a line of text for each end bin and for negative light.
fn row_y(plot: Rect, row: u16) -> f32 {
    match row {
        0 => plot.top(),
        BINS => plot.bottom(),
        r if r == BINS - 1 => plot.bottom() - 16.0,
        _ => egui::lerp(
            plot.top() + 16.0..=plot.bottom() - 32.0,
            f32::from(row - 1) / f32::from(BINS - 3),
        ),
    }
}

fn axis(painter: &Painter, plot: Rect, reference: WorkingReference) {
    let mut labels = Vec::new();
    let mut tick = |row, label: &str, tint: Color32| {
        let y = row_y(plot, row);
        let crowded = labels.iter().any(|other: &f32| (y - other).abs() < 14.0);
        if !crowded || tint != color::TEXT_SECONDARY {
            painter.hline(plot.x_range(), y, (1.0, tint.gamma_multiply(0.28)));
        }
        if crowded {
            return;
        }
        labels.push(y);
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            label,
            FontId::monospace(type_size::CAPTION),
            tint,
        );
    };
    tick(0, "≥12k", color::TEXT_SECONDARY);
    tick(BINS - 1, "<0.01", color::TEXT_SECONDARY);
    tick(BINS, "<0", color::TEXT_SECONDARY);
    for (nits, tint) in [
        (f64::from(reference.peak_nits), color::STATUS_WARNING),
        (f64::from(reference.reference_white_nits), color::ACCENT),
        (1000.0, color::TEXT_SECONDARY),
        (100.0, color::TEXT_SECONDARY),
        (10.0, color::TEXT_SECONDARY),
        (1.0, color::TEXT_SECONDARY),
        (0.1, color::TEXT_SECONDARY),
    ] {
        let row = hdr_scopes::row_for_nits(nits).expect("finite axis tick");
        tick(
            u16::try_from(row).expect("HDR row"),
            &nits.to_string(),
            tint,
        );
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Only density brightness and bar length use the rounded counts."
)]
fn lane(
    painter: &Painter,
    area: Rect,
    channel: (&str, Color32),
    rows: impl Iterator<Item = u64>,
    columns: Option<u16>,
    maximum: u64,
) {
    let (name, tint) = channel;
    painter.text(
        pos2(area.center().x, area.top() - 18.0),
        Align2::CENTER_CENTER,
        name,
        FontId::monospace(type_size::BODY),
        tint,
    );
    let stride = columns.unwrap_or(1);
    let cell = area.width() / f32::from(stride);
    let mut mesh = egui::Mesh::default();
    for (i, count) in rows.enumerate() {
        if count == 0 {
            continue;
        }
        let row = u16::try_from(i / usize::from(stride)).expect("HDR row");
        let column = u16::try_from(i % usize::from(stride)).expect("HDR column");
        let x = area.left() + cell * f32::from(column);
        let y = row_y(area, row);
        let (width, ink) = if columns.is_some() {
            let density = count as f32 / maximum as f32;
            (cell, tint.gamma_multiply(0.33 + 0.67 * density.sqrt()))
        } else {
            // Keep sparse bins legible alongside a large flat background.
            let fraction = (count as f32).ln_1p() / (maximum as f32).ln_1p();
            (cell * fraction, tint)
        };
        mesh.add_colored_rect(
            Rect::from_min_size(pos2(x, y - 0.75), vec2(width.max(1.0), 1.5)),
            ink,
        );
    }
    painter.add(mesh);
}

pub(super) fn paint(ui: &mut egui::Ui, kind: ScopeKind, evidence: &Evidence) {
    let Some(grids) = &evidence.grids else { return };
    let width = ui.available_width();
    let height = (width * 0.45).clamp(242.0, 328.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
    if !ui.is_rect_visible(rect) || width < 100.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, radius::SM, color::LETTERBOX);
    let plot = Rect::from_min_max(rect.min + vec2(48.0, 30.0), rect.max - vec2(6.0, 10.0));
    painter.text(
        pos2(plot.left() - 6.0, plot.top() - 18.0),
        Align2::RIGHT_CENTER,
        "nits",
        FontId::monospace(type_size::CAPTION),
        color::TEXT_PRIMARY,
    );
    axis(&painter, plot, evidence.metadata.working_reference);
    let waveform = &grids.waveform;
    let parade = &grids.parade;
    let hist = &evidence.histograms;
    let stats = &evidence.statistics;
    let lanes = match kind {
        ScopeKind::Waveform => 1_u16,
        ScopeKind::RgbParade => 3,
        ScopeKind::Histogram => 4,
        ScopeKind::Vectorscope => unreachable!("vectorscope requires monitor codes"),
    };
    let channels = [
        (&parade.red.density, &hist.red, stats.red),
        (&parade.green.density, &hist.green, stats.green),
        (&parade.blue.density, &hist.blue, stats.blue),
        (&waveform.density, &hist.luma, stats.luma),
    ];
    let maximum = channels
        .iter()
        .flat_map(|(_, bins, stats)| bins.iter().copied().chain([stats.negative_count]))
        .max()
        .unwrap_or(1)
        .max(1);
    let step = plot.width() / f32::from(lanes);
    for index in 0..lanes {
        let x = plot.left() + f32::from(index) * step;
        painter.vline(x, plot.y_range(), (1.0, color::BORDER_STRONG));
        let area = Rect::from_min_max(
            pos2(x + 1.0, plot.top()),
            pos2(x + step - 1.0, plot.bottom()),
        );
        let i = if lanes == 1 { 3 } else { usize::from(index) };
        let (density, bins, data) = channels[i];
        if kind == ScopeKind::Histogram {
            let counts = bins.iter().rev().copied().chain([data.negative_count]);
            lane(&painter, area, CHANNELS[i], counts, None, maximum);
        } else {
            let max = density.iter().copied().max().unwrap_or(1).max(1);
            lane(
                &painter,
                area,
                CHANNELS[i],
                density.iter().copied(),
                Some(waveform.columns),
                max,
            );
        }
    }
    if kind == ScopeKind::Histogram {
        ui.colored_label(
            color::TEXT_SECONDARY,
            format!("0–{maximum} px/bin · log scale"),
        );
    }
}
