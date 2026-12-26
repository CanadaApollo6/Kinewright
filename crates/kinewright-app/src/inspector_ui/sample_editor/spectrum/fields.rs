use eframe::egui;
use kinewright_core::{SampleAudio, SpectralCorrection};
use kinewright_media::spectral::MAX_QUERY_FRAMES;

use crate::{mixer_ui::record_strip_rect, spectral_plot::SpectralSelection};

pub(super) struct Fields {
    start: String,
    end: String,
    low: String,
    high: String,
    db: String,
}

fn field(ui: &mut egui::Ui, name: &'static str, text: &mut String, width: f32) {
    let response = ui.add(
        egui::TextEdit::singleline(text)
            .id_salt(name)
            .font(egui::TextStyle::Monospace)
            .desired_width(width),
    );
    record_strip_rect(name, response.rect);
}

impl Fields {
    pub(super) fn new(saved: Option<&SpectralCorrection>) -> Self {
        let db = saved.map_or(300, |repair| repair.attenuation_tenth_db);
        let mut fields = Self {
            start: String::new(),
            end: String::new(),
            low: String::new(),
            high: String::new(),
            db: format!("{:.1}", f64::from(db) / 10.),
        };
        fields.set(
            saved
                .map(|repair| SpectralSelection {
                    frames: repair.frames.clone(),
                    band_hz: repair.band_hz.clone(),
                })
                .as_ref(),
        );
        fields
    }

    pub(super) fn set(&mut self, selection: Option<&SpectralSelection>) {
        if let Some(area) = selection {
            self.start = area.frames.start.to_string();
            self.end = area.frames.end.to_string();
            self.low = area.band_hz.start.to_string();
            self.high = area.band_hz.end.to_string();
        } else {
            self.start.clear();
            self.end.clear();
            self.low.clear();
            self.high.clear();
        }
    }

    pub(super) fn selection(&self, audio: &SampleAudio) -> Option<SpectralSelection> {
        let frames = self.start.trim().parse::<u64>().ok()?..self.end.trim().parse().ok()?;
        let band_hz = self.low.trim().parse::<u32>().ok()?..self.high.trim().parse().ok()?;
        (!frames.is_empty()
            && frames.end <= audio.decoded_frames
            && frames.end - frames.start <= MAX_QUERY_FRAMES
            && !band_hz.is_empty()
            && band_hz.end <= 24_000)
            .then_some(SpectralSelection { frames, band_hz })
    }

    pub(super) fn attenuation(&self) -> Option<u16> {
        let text = self.db.trim();
        let (whole, tenth) = text.split_once('.').unwrap_or((text, "0"));
        if tenth.len() != 1 {
            return None;
        }
        whole
            .parse::<u16>()
            .ok()?
            .checked_mul(10)?
            .checked_add(tenth.parse().ok()?)
            .filter(|&db| db <= 1200)
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Source");
            field(ui, "spectral_start", &mut self.start, 78.);
            ui.label("–");
            field(ui, "spectral_end", &mut self.end, 78.);
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Hz");
            field(ui, "spectral_low", &mut self.low, 46.);
            ui.label("–");
            field(ui, "spectral_high", &mut self.high, 46.);
            ui.label("Cut dB");
            field(ui, "spectral_db", &mut self.db, 42.);
        });
    }
}
