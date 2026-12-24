//! Asking before a speech model is downloaded.
//!
//! Transcripts, Studio's spoken notes and Settings share this offer. Nothing here runs until the
//! person presses a button, and declining keeps the rest of the app working without transcripts.
use std::time::Duration;

use eframe::egui;
use kinewright_core::TranscriptStatus;
use kinewright_media::{
    SpeechModelState,
    recognizer::{self, ModelSpec},
};

use crate::{
    app::KinewrightApp,
    display_text::{ROW_CHARS, copyable_label, display_text},
    theme::{self, color, space},
};

#[derive(Debug, Default)]
pub(crate) struct SpeechModelPrompt {
    /// The person chose "Not now" in this session: keep the offer to one line.
    later: bool,
    installs_seen: u64,
}

/// Decimal units, as download pages and file managers show them.
fn download_size(bytes: u64) -> String {
    let megabytes = (bytes + 500_000) / 1_000_000;
    if megabytes < 1_000 {
        return format!("{megabytes} MB");
    }
    let tenths = (bytes + 50_000_000) / 100_000_000;
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

fn offer_text(model: &ModelSpec) -> String {
    format!(
        "Download {} from Hugging Face (about {}) to transcribe speech on this computer. Your audio stays here.",
        model.name,
        download_size(model.download_bytes())
    )
}

impl KinewrightApp {
    /// The model these transcripts wait for, or the one being downloaded for them.
    pub(crate) fn awaited_speech_model(
        &self,
        statuses: &[TranscriptStatus],
    ) -> Option<&'static ModelSpec> {
        statuses.iter().find_map(|status| match status {
            TranscriptStatus::AwaitingModel { model_id, .. } => recognizer::model_by_id(model_id),
            TranscriptStatus::DownloadingModel { .. } => {
                self.lut_publisher.speech_models().active()
            }
            _ => None,
        })
    }

    /// Every frame, whatever the layout shows: transcribe what waited for a finished download.
    pub(crate) fn poll_speech_model(&mut self, ctx: &egui::Context) {
        let models = self.lut_publisher.speech_models();
        if models.active().is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let installs = models.installs();
        if installs == self.speech_model.installs_seen {
            return;
        }
        self.speech_model.installs_seen = installs;
        for project in &self.projects {
            if project.legacy_media().is_none() {
                continue;
            }
            let analysis = project.analysis();
            for asset in &project.document.media_pool {
                if analysis.transcript_status(asset) == TranscriptStatus::NotRequested {
                    analysis.request_transcription(asset.clone());
                }
            }
        }
        ctx.request_repaint();
    }

    /// Offer `model` where a transcript needs it. "Not now" folds the offer to one line.
    pub(crate) fn speech_model_offer(&mut self, ui: &mut egui::Ui, model: &'static ModelSpec) {
        let models = self.lut_publisher.speech_models();
        if self.speech_model.later && models.active().is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    color::TEXT_MUTED,
                    "Transcripts are off until you download a speech model.",
                );
                if ui.button("Set up transcripts…").clicked() {
                    self.speech_model.later = false;
                }
            });
            return;
        }
        if self.speech_model_actions(ui, model, true) {
            self.speech_model.later = true;
        }
    }

    /// The Settings section: the same choice, reachable after "Not now".
    pub(crate) fn show_speech_model_settings(&mut self, ui: &mut egui::Ui) {
        let model = recognizer::default_model();
        ui.label(theme::caps_label("SPEECH MODEL", color::TEXT_MUTED));
        ui.add_space(space::ONE);
        if self.lut_publisher.speech_models().state(model) == SpeechModelState::Present {
            ui.colored_label(
                color::TEXT_MUTED,
                format!(
                    "Found {}. Kinewright checks the files before transcription.",
                    model.name
                ),
            );
        } else {
            self.speech_model_actions(ui, model, false);
        }
    }

    /// Returns whether the person chose "Not now".
    #[allow(
        clippy::cast_precision_loss,
        reason = "byte counts become an approximate progress bar"
    )]
    fn speech_model_actions(
        &mut self,
        ui: &mut egui::Ui,
        model: &'static ModelSpec,
        can_defer: bool,
    ) -> bool {
        let models = self.lut_publisher.speech_models();
        let size = download_size(model.download_bytes());
        let action = match models.state(model) {
            SpeechModelState::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                ui.label(format!("Downloading {}…", model.name));
                ui.add(
                    egui::ProgressBar::new(downloaded_bytes as f32 / total_bytes.max(1) as f32)
                        .text(format!("{} of {size}", download_size(downloaded_bytes))),
                );
                if ui.button("Cancel download").clicked() {
                    models.cancel();
                }
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                return false;
            }
            SpeechModelState::Failed(reason) => {
                ui.colored_label(
                    color::STATUS_DANGER,
                    "The speech model did not download. Check your connection and free disk space, then try again.",
                );
                copyable_label(
                    ui,
                    egui::RichText::new(display_text(&[&reason], ROW_CHARS)).small(),
                    &reason,
                );
                format!("Try again ({size})")
            }
            SpeechModelState::Missing | SpeechModelState::Present => {
                ui.strong("Transcripts need a speech model");
                ui.label(offer_text(model));
                format!("Download ({size})")
            }
        };
        ui.horizontal(|ui| {
            if ui.button(action).clicked() {
                models.download(model);
                ui.ctx().request_repaint();
            }
            can_defer && ui.button("Not now").clicked()
        })
        .inner
    }
}

#[cfg(test)]
#[path = "speech_model_ui_tests.rs"]
mod tests;
