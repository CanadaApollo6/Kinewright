use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    ColorContext, ColorGamutReport, ColorMatrix, DeliveryEncodeDepth, IntentParams, MediaError,
    TimeCode, YCBCR_CHROMA_LEGAL_HIGH, YCBCR_LUMA_LEGAL_HIGH, YCBCR_LUMA_OFFSET, hdr_qc,
};

use crate::theme::{size, space};

use super::{
    ColorQcKey, ColorQcState, KinewrightApp, MatteTarget, Measurement, ScopeRoi, WorkerError,
    color,
    hdr::{self, Delivery, Source},
    section_heading,
};

impl KinewrightApp {
    fn hdr_qc_key(&self) -> ColorQcKey {
        let session = self.focused();
        let (roi, matte) = self.color_qc_region();
        let (lane, depth) = self.color_qc.hdr_settings();
        ColorQcKey {
            session_id: session.screen_id(),
            revision: session.revision.0,
            frame: session.position,
            roi,
            matte,
            per_node: false,
            depth,
            lane: Some(lane),
        }
    }

    fn hdr_qc_block(&mut self, source: &Source) -> Option<&'static str> {
        let session = self.focused();
        let frame = session.position;
        if frame.0 < 0 || frame >= session.view().duration {
            return Some("No frame at playhead");
        }
        if session.history_pending()
            || session
                .ja1
                .as_ref()
                .is_some_and(crate::ja1_attachment::Ja1Attachment::manual_edits_pending)
        {
            return Some("Edits pending");
        }
        if session.studio.selection.is_some() || !source.available() {
            return Some("Media unavailable");
        }
        self.playhead_media_state()
            .filter(|(status, _)| status.blocks_preview())
            .map(|(status, _)| status.label())
    }

    pub(super) fn request_hdr_qc(
        &mut self,
        session_id: u64,
        revision: u64,
        frame: TimeCode,
        roi: Option<ScopeRoi>,
        matte: Option<MatteTarget>,
    ) {
        let source = Source::for_session(self.focused());
        let key = self.hdr_qc_key();
        if (session_id, revision, frame) != ColorQcState::context_of(key)
            || (roi, matte) != (key.roi, key.matte)
            || self.hdr_qc_block(&source).is_some()
        {
            self.color_qc.invalidate();
            return;
        }
        let analysis = self.focused().analysis();
        let document = Arc::clone(self.focused().view());
        let cache = Arc::clone(&self.working_proof_cache);
        self.color_qc.proof_request = Some((source.clone(), key));
        self.color_qc.enqueue(key, move |cancelled| {
            hdr::measure(
                analysis.as_ref(),
                &cache,
                &document,
                &source,
                key,
                cancelled,
            )
            .map(Measurement::Hdr)
        });
    }

    pub(super) fn show_hdr_qc(&mut self, ctx: &egui::Context) {
        let document = Arc::clone(self.focused().view());
        let source = Source::for_session(self.focused());
        let block = self.hdr_qc_block(&source);
        let key = self.hdr_qc_key();
        if self
            .color_qc
            .proof_request
            .as_ref()
            .is_some_and(|(prior, requested)| {
                block.is_some() || source != *prior || key != *requested
            })
        {
            self.color_qc.invalidate();
        }
        let mut open = self.color_qc.open;
        let mut measure = false;
        egui::Window::new("Colour QC")
            .open(&mut open)
            .default_size([560.0, 670.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = space::ONE;
                measure = controls(
                    ui,
                    &mut self.color_qc,
                    &document.color_context,
                    key.frame,
                    block,
                );
                egui::ScrollArea::vertical()
                    .max_height(ui.available_height())
                    .show(ui, |ui| {
                        if let Some(measurement) = self.color_qc.current_hdr() {
                            ui.scope(|ui| sections(ui, measurement));
                        }
                    });
            });
        self.color_qc.open = open;
        if measure {
            self.request_color_qc_measurement(
                key.session_id,
                key.revision,
                key.frame,
                key.roi,
                key.matte,
            );
        }
    }
}

fn controls(
    ui: &mut egui::Ui,
    state: &mut ColorQcState,
    context: &ColorContext,
    frame: TimeCode,
    block: Option<&str>,
) -> bool {
    let reference = context.management.working_reference;
    ui.horizontal_wrapped(|ui| {
        ui.strong("HDR · Rec.2020 · Post-grade");
        ui.colored_label(color::TEXT_SECONDARY, format!("Frame {frame}"));
    });
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            color::TEXT_SECONDARY,
            format!("White {} nits", reference.reference_white_nits),
        );
        ui.colored_label(
            color::TEXT_SECONDARY,
            format!("Peak {} nits", reference.peak_nits),
        );
        ui.colored_label(color::TEXT_SECONDARY, "Read only");
    });
    let mut choice = state.hdr_choice();
    ui.horizontal_wrapped(|ui| {
        ui.label("Delivery");
        ui.radio_value(
            &mut choice,
            Delivery::Sdr(DeliveryEncodeDepth::Eight),
            "SDR · 8-bit",
        );
        ui.radio_value(
            &mut choice,
            Delivery::Sdr(DeliveryEncodeDepth::Ten),
            "SDR · 10-bit",
        );
        ui.radio_value(&mut choice, Delivery::YoutubeHlg, "YouTube HLG · 10-bit");
    });
    state.select_hdr(choice);
    let target = context.management.resolve_output(state.hdr_settings().0);
    let block = match target {
        Ok(target) => {
            ui.horizontal_wrapped(|ui| {
                if let Some(peak) = target.target_peak_nits {
                    ui.label(format!("Target {peak} nits"));
                }
                if let IntentParams::Eetf {
                    source_ceiling_nits: Some(ceiling),
                } = target.tone_intent.params
                {
                    ui.colored_label(
                        color::TEXT_SECONDARY,
                        format!("EETF ceiling {ceiling} nits"),
                    );
                }
            });
            block
        }
        Err(_) => Some("Invalid delivery settings"),
    };
    let pending = state.is_pending();
    ui.horizontal_wrapped(|ui| {
        let clicked = ui
            .add_enabled(
                !pending && block.is_none(),
                egui::Button::new("Measure current frame"),
            )
            .clicked();
        if let Some(reason) = block {
            ui.colored_label(color::STATUS_WARNING, reason);
        } else if pending {
            ui.colored_label(color::STATUS_WARNING, "Measuring…");
        } else if let Some(error) = state.error() {
            let cause = match error {
                WorkerError::Media(MediaError::MediaAdmissionRequired) => {
                    "Media access required".to_owned()
                }
                WorkerError::Media(MediaError::MediaReadTemporarilyUnavailable) => {
                    "Waiting for media access".to_owned()
                }
                _ => error.to_string(),
            };
            ui.colored_label(color::STATUS_DANGER, format!("QC unavailable · {cause}"));
        }
        clicked
    })
    .inner
}

fn sections(ui: &mut egui::Ui, measurement: &hdr::Measurement) {
    ui.spacing_mut().interact_size.y = size::ICON_LG;
    let report = &measurement.report;
    let region = &report.region;
    let pixels = region.pixel_roi;
    let light = report.light_estimate;
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong("Frame estimate");
        ui.colored_label(color::ACCENT, format!("{} px", light.pixel_count));
        ui.colored_label(
            color::TEXT_SECONDARY,
            format!(
                "{}×{} at ({}, {})",
                pixels.width, pixels.height, pixels.x, pixels.y
            ),
        );
        if let Some(matte) = &region.matte_region {
            ui.label(format!(
                "Matte · clip {} · effect {}",
                matte.clip.0, matte.effect.0
            ));
        }
    });
    egui::Grid::new("hdr-qc-light")
        .striped(true)
        .show(ui, |ui| {
            for (label, value) in [
                ("Peak RGB", light.max_rgb_nits),
                ("Mean peak RGB", light.mean_max_rgb_nits),
                ("Mean luminance", light.mean_luminance_nits),
            ] {
                ui.label(label);
                ui.monospace(format!("{value:.2} nits"));
                ui.end_row();
            }
        });
    if let Some(measured) = &measurement.programme {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Programme · {} frames", measured.frames_measured));
            ui.monospace(format!("MaxCLL {:.2} nits", measured.max_cll_nits));
            ui.monospace(format!("MaxFALL {:.2} nits", measured.max_fall_nits));
        });
    }
    if let Some(rows) = measurement
        .domains
        .as_deref()
        .filter(|rows| !rows.is_empty())
    {
        grade_counts(ui, rows);
    }
    let (triangle, matrix) = match report.matrix {
        ColorMatrix::Bt2020Ncl => ("Rec.2020", "BT.2020 NCL"),
        ColorMatrix::Bt709 => ("Rec.709", "BT.709"),
        _ => return,
    };
    section_heading(ui, "GAMUT");
    gamut(ui, "Working · Rec.2020", &report.working_gamut);
    gamut(ui, &format!("Output · {triangle}"), &report.output_gamut);
    ui.colored_label(
        color::TEXT_SECONDARY,
        format!(
            "Below black · working {} px · output {} px",
            report.working_gamut.below_black_pixel_count,
            report.output_gamut.below_black_pixel_count
        ),
    );
    ui.horizontal_wrapped(|ui| {
        for (label, count) in [
            ("EETF clips", report.eetf_clipped_pixels),
            ("Gamut compressed", report.gamut_compressed_pixels),
            ("Luminance clamped", report.y_clamped_pixels),
        ] {
            let tint = if count == 0 {
                color::TEXT_SECONDARY
            } else {
                color::STATUS_WARNING
            };
            let text = egui::RichText::new(format!("{label} {count} px")).color(tint);
            ui.add(egui::Label::new(text).extend());
        }
    });
    signal(ui, report, matrix);
    ui.separator();
    ui.colored_label(
        color::TEXT_SECONDARY,
        "Skin unavailable · SDR timelines only",
    );
    let render = &measurement.metadata.render;
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            color::STATUS_SUCCESS,
            format!("Full resolution · {}×{}", report.raster.0, report.raster.1),
        );
        ui.colored_label(
            color::TEXT_SECONDARY,
            format!("{} · {}", render.backend, render.adapter),
        );
    });
}

fn grade_counts(ui: &mut egui::Ui, rows: &[kinewright_core::NodeDomainReport]) {
    use kinewright_core::NodeDomainStage;
    section_heading(ui, "GRADE INPUT · FULL FRAME");
    for row in rows {
        let label = match row.stage {
            NodeDomainStage::PrimaryTonal => "Primary",
            NodeDomainStage::Curves => "Curves",
            NodeDomainStage::Wheels => "Wheels",
            NodeDomainStage::Qualifier => "Qualifier",
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "{label} · clip {} · effect {}",
                row.clip.0, row.effect.0
            ));
            ui.monospace(format!(
                "Outside {} / {}",
                row.outside_pixels, row.evaluated_pixels
            ));
            ui.monospace(format!("Below {}", row.below_pixels));
            ui.monospace(format!("Above {}", row.above_pixels));
        });
    }
}

fn gamut(ui: &mut egui::Ui, label: &str, gamut: &ColorGamutReport) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        ui.monospace(format!(
            "{} px outside · {} bp",
            gamut.out_of_gamut_pixel_count, gamut.out_of_gamut_basis_points
        ));
    })
    .response
    .on_hover_text(&gamut.definition);
}

fn code(value: i64) -> String {
    let n = value.unsigned_abs();
    let sign = if value < 0 { "−" } else { "" };
    format!("{sign}{}.{:02}", n / 100, n % 100)
}

fn signal(ui: &mut egui::Ui, report: &hdr_qc::Report, matrix: &str) {
    let prediction = report.predicted_ycbcr;
    section_heading(
        ui,
        &format!(
            "PREDICTED Y′CbCr · {matrix} · {}-bit limited",
            prediction.bit_depth
        ),
    );
    let scale = 1 << (prediction.bit_depth - 8);
    let low = YCBCR_LUMA_OFFSET * scale;
    ui.colored_label(
        color::TEXT_SECONDARY,
        format!(
            "Legal codes · Y′ {low}–{} · Cb/Cr {low}–{}",
            YCBCR_LUMA_LEGAL_HIGH * scale,
            YCBCR_CHROMA_LEGAL_HIGH * scale
        ),
    );
    egui::Grid::new("hdr-qc-signal")
        .striped(true)
        .min_col_width(8.0)
        .show(ui, |ui| {
            for label in ["", "Min", "Max", "Below", "Above"] {
                ui.colored_label(color::TEXT_SECONDARY, label);
            }
            ui.end_row();
            for (label, plane) in [
                ("Y′", prediction.luma),
                ("Cb", prediction.cb),
                ("Cr", prediction.cr),
            ] {
                ui.label(label);
                ui.monospace(code(plane.minimum_code_hundredths));
                ui.monospace(code(plane.maximum_code_hundredths));
                for count in [plane.below_count, plane.above_count] {
                    let tint = if count == 0 {
                        color::TEXT_SECONDARY
                    } else {
                        color::STATUS_WARNING
                    };
                    ui.colored_label(tint, count.to_string());
                }
                ui.end_row();
            }
        });
}
