use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    Analysis, Document, MatteProof, MonitorProofMetadata, ScopeResolution, WorkingProof,
    WorkingReference, hdr_scopes,
};

use super::{MatteTarget, ScopeKind, ScopeRequestKey, WorkerError, color, theme, type_size};

mod plot;

#[derive(Debug)]
pub(super) struct Measurement {
    pub key: ScopeRequestKey,
    pub evidence: hdr_scopes::Evidence,
    render: MonitorProofMetadata,
}

pub(super) fn sample(
    analysis: &dyn Analysis,
    document: &Arc<Document>,
    key: ScopeRequestKey,
    target: Option<MatteTarget>,
) -> Result<Arc<Measurement>, WorkerError> {
    let proof = analysis.working_proof_for_document(Arc::clone(document), key.frame)?;
    let matte = target
        .map(|node| {
            analysis.matte_proof_for_document(
                Arc::clone(document),
                key.frame,
                node.clip,
                node.effect,
            )
        })
        .transpose()?;
    measure(document, key, target, proof, matte.as_ref())
        .map(Arc::new)
        .map_err(|error| WorkerError::Untyped(error.to_string()))
}

pub(super) fn measure(
    document: &Document,
    key: ScopeRequestKey,
    target: Option<MatteTarget>,
    proof: WorkingProof,
    matte: Option<&MatteProof>,
) -> Result<Measurement, hdr_scopes::Error> {
    if (proof.image.width, proof.image.height) != document.resolution {
        return Err(hdr_scopes::Error::InvalidProof {
            field: "source_resolution",
        });
    }
    let mut request = hdr_scopes::Request::new(document.color_context.management.working_reference);
    request.columns = Some(ScopeResolution::default().waveform_columns);
    request.roi = key.roi.to_core();
    request.matte_region = target.map(|node| (node.clip, node.effect));
    let evidence = hdr_scopes::measure(&request, key.frame.0, &proof, matte)?;
    Ok(Measurement {
        key,
        evidence,
        render: proof.metadata.render,
    })
}

#[derive(Debug, Default)]
pub(super) struct Shots {
    pub current: Option<Arc<Measurement>>,
    pub reference: Option<Arc<Measurement>>,
    comparison: Option<Result<hdr_scopes::Comparison, hdr_scopes::Error>>,
}

impl Shots {
    pub fn set_current(&mut self, current: Option<Arc<Measurement>>) {
        self.current = current;
        self.compare();
    }

    pub fn set_reference(&mut self, reference: Option<Arc<Measurement>>) {
        self.reference = reference;
        self.compare();
    }

    fn compare(&mut self) {
        self.comparison = self
            .reference
            .as_ref()
            .zip(self.current.as_ref())
            .map(|(a, b)| hdr_scopes::compare(&a.evidence, &b.evidence));
    }

    pub fn paint_comparison(&self, ui: &mut egui::Ui) {
        let Some(comparison) = self.comparison else {
            return;
        };
        let delta = match comparison {
            Ok(delta) => delta,
            Err(error) => {
                let message = match error.field() {
                    "reference_white_nits" => "Different reference white",
                    "peak_nits" => "Different peak",
                    "source_resolution" => "Different resolution",
                    _ => "Incompatible reference",
                };
                ui.colored_label(color::STATUS_WARNING, message);
                return;
            }
        };
        ui.group(|ui| {
            ui.label(
                egui::RichText::new("CURRENT − REFERENCE · MEAN")
                    .font(theme::semibold(type_size::CAPTION)),
            );
            let columns = if ui.available_width() < 480.0 { 2 } else { 4 };
            egui::Grid::new(("hdr-mean-change", columns))
                .num_columns(columns)
                .min_row_height(16.0)
                .show(ui, |ui| {
                    let changes = [
                        ("R", delta.red_mean_nits),
                        ("G", delta.green_mean_nits),
                        ("B", delta.blue_mean_nits),
                        ("Y", delta.luma_mean_nits),
                    ];
                    for row in changes.chunks(columns) {
                        for (channel, value) in row {
                            ui.monospace(format!("{channel} {value:+.1} nits"));
                        }
                        ui.end_row();
                    }
                });
            ui.horizontal_wrapped(|ui| {
                ui.monospace(format!("{:+} px sampled", delta.visible_pixel_count.delta));
                if let Some(covered) = delta.matte_covered_pixel_delta {
                    ui.monospace(format!("{:+} px covered", covered.delta));
                }
            });
        });
    }
}

pub(super) fn heading(
    ui: &mut egui::Ui,
    reference: WorkingReference,
    frame: kinewright_core::TimeCode,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label("HDR · Rec.2020 · Post-grade");
        ui.colored_label(color::TEXT_SECONDARY, format!("Frame {frame}"));
    });
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            color::ACCENT,
            format!("White {} nits", reference.reference_white_nits),
        );
        ui.colored_label(
            color::STATUS_WARNING,
            format!("Peak {} nits", reference.peak_nits),
        );
    });
}

pub(super) fn paint(ui: &mut egui::Ui, kind: ScopeKind, measurement: &Measurement) {
    let evidence = &measurement.evidence;
    let meta = &evidence.metadata;
    let raster = meta.source_resolution;
    ui.horizontal_wrapped(|ui| {
        let render = &measurement.render;
        ui.colored_label(
            color::STATUS_SUCCESS,
            format!("Full · {}×{}", raster.width, raster.height),
        )
        .on_hover_text(format!("{} · {}", render.backend, render.adapter));
        ui.label(format!("{} px sampled", meta.visible_pixel_count));
        if let Some(region) = &meta.matte_region {
            ui.label(format!("{} px covered", region.covered_pixel_count));
        }
    });
    plot::paint(ui, kind, evidence);
    statistics(ui, evidence);
}

fn statistics(ui: &mut egui::Ui, evidence: &hdr_scopes::Evidence) {
    let stats = &evidence.statistics;
    let hist = &evidence.histograms;
    let peak = f64::from(evidence.metadata.working_reference.peak_nits);
    egui::Grid::new("hdr-scope-stats")
        .min_col_width(8.0)
        .min_row_height(16.0)
        .spacing([
            if ui.available_width() < 360.0 {
                5.0
            } else {
                10.0
            },
            2.0,
        ])
        .show(ui, |ui| {
            for label in ["nits", "Min", "Mean", "Max", "<0", "≥12k"] {
                ui.colored_label(color::TEXT_SECONDARY, label);
            }
            ui.end_row();
            for (channel, data, bins) in [
                ("R", stats.red, &hist.red),
                ("G", stats.green, &hist.green),
                ("B", stats.blue, &hist.blue),
                ("Y", stats.luma, &hist.luma),
            ] {
                ui.label(channel);
                for value in [data.min_nits, data.mean_nits, data.max_nits] {
                    let number = if value.abs() >= 100_000.0 {
                        format!("{value:.1e}")
                    } else if value != 0.0 && value.abs() < 1.0 {
                        format!("{value:.3}")
                    } else {
                        format!("{value:.1}")
                    };
                    let mut text = egui::RichText::new(number).monospace();
                    if value < 0.0 || value > peak {
                        text = text.color(color::STATUS_WARNING);
                    }
                    ui.label(text);
                }
                for count in [data.negative_count, bins[usize::from(hdr_scopes::BINS - 1)]] {
                    let mut text = egui::RichText::new(count.to_string()).monospace();
                    if count > 0 {
                        text = text.color(color::STATUS_WARNING);
                    }
                    ui.label(text);
                }
                ui.end_row();
            }
        });
}
