mod fields;

use std::ops::Range;

use eframe::egui;
use kinewright_core::{
    AUDIO_EDIT_RATE, AudioEdit, ExportCancellation, MediaAsset, SampleAudio, SpectralCorrection,
};
use kinewright_media::{
    SessionMedia,
    spectral::{HOP, MAX_QUERY_FRAMES, Spectrogram, spectrogram},
};

use super::{Action, Job, Panel, SourceDisplayState};
use crate::{
    app::KinewrightApp, mixer_ui::record_strip_rect, spectral_plot::SpectralPlot, theme::color,
};
use fields::Fields;

const HEIGHT: f32 = 188.;
const SECOND: u64 = AUDIO_EDIT_RATE as u64;

#[derive(Default)]
pub(super) struct Section {
    open: bool,
    editor: Option<Box<Editor>>,
}

struct Editor {
    visible: Range<u64>,
    analysis: Analysis,
    fields: Fields,
}

enum Analysis {
    Idle,
    Reading {
        job: Job<Spectrogram>,
        recheck_studio: bool,
    },
    Ready(SpectralPlot),
    Failed(String),
}

impl Analysis {
    fn reading(job: Result<Job<Spectrogram>, String>) -> Self {
        match job {
            Ok(job) => Self::Reading {
                job,
                recheck_studio: false,
            },
            Err(error) => Self::Failed(error),
        }
    }
}

fn read(
    media: &SessionMedia,
    asset: &MediaAsset,
    frames: Range<u64>,
    decoded: u64,
    cancel: &ExportCancellation,
) -> Result<Spectrogram, String> {
    let audio = media
        .read_spectral_audio(asset, frames.clone(), cancel)
        .map_err(|e| e.to_string())?;
    if audio.frames() != frames || audio.source_frames().is_some_and(|end| end != decoded) {
        return Err("Recording length changed.".into());
    }
    // Check cancellation between batches. Split on the hop grid to avoid duplicate columns.
    let count = frames.end.div_ceil(HOP) - frames.start / HOP;
    let mut columns = Vec::with_capacity(usize::try_from(count).expect("bounded spectral view"));
    let mut start = frames.start;
    while start < frames.end {
        if cancel.is_cancelled() {
            return Err("Cancelled".into());
        }
        let end = frames.end.min((start / HOP + 128) * HOP);
        let batch = spectrogram(audio.excerpt(), start..end).map_err(|e| e.to_string())?;
        columns.extend(batch.columns);
        start = end;
    }
    media
        .verify_sample_source(asset, cancel)
        .map_err(|e| e.to_string())?;
    Ok(Spectrogram { frames, columns })
}

fn window(source: &Range<u64>, center: u64, length: u64) -> Range<u64> {
    let length = length.min(source.end - source.start).min(MAX_QUERY_FRAMES);
    let start = center
        .saturating_sub(length / 2)
        .clamp(source.start, source.end - length);
    start..start + length
}

fn audible_center(source: &Range<u64>, area: &Range<u64>) -> Option<u64> {
    let start = source.start.max(area.start);
    let end = source.end.min(area.end);
    (start < end).then(|| start.midpoint(end))
}

pub(super) fn toggle(saved: &SpectralCorrection) -> AudioEdit {
    AudioEdit::SpectralRepair {
        repair: Some(SpectralCorrection {
            enabled: !saved.enabled,
            ..saved.clone()
        }),
    }
}

fn edit(repair: Option<SpectralCorrection>) -> Action {
    Action::Edit(AudioEdit::SpectralRepair { repair })
}

impl Section {
    pub(super) fn discard_read(&mut self) {
        if let Some(editor) = &mut self.editor
            && !matches!(editor.analysis, Analysis::Failed(_))
        {
            editor.analysis = Analysis::Idle;
        }
    }

    pub(super) fn reopen(&mut self, keep_draft: bool) -> Self {
        self.discard_read();
        Self {
            open: self.open,
            editor: if keep_draft { self.editor.take() } else { None },
        }
    }

    pub(super) fn show(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        audio: &SampleAudio,
        panel: &mut Panel,
        status: Option<SourceDisplayState>,
    ) -> Option<Result<Action, &'static str>> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.open, "Spectral repair");
            if let Some(saved) = audio.spectral_repair() {
                let allowed = saved.enabled
                    || saved.attenuation_tenth_db == 0
                    || audible_center(&audio.source, &saved.frames).is_some();
                let label = if saved.enabled { "Bypass" } else { "Enable" };
                if ui.add_enabled(allowed, egui::Button::new(label)).clicked() {
                    action = Some(Action::Edit(toggle(saved)));
                }
                if ui.button("Remove").clicked() {
                    action = Some(edit(None));
                }
            }
        });
        if !self.open {
            self.editor = None;
        } else if status == Some(SourceDisplayState::Checking)
            && let Some(editor) = &mut self.editor
            && let Analysis::Reading { recheck_studio, .. } = &mut editor.analysis
        {
            // Local availability rehashes the file. Studio only checks the
            // document, so verify the pinned recording again before display.
            *recheck_studio = app.focused().studio.manual_inputs.is_some();
        } else if status != Some(SourceDisplayState::OnlineVerified) {
            self.discard_read();
        } else {
            let cursor = panel.source_position(audio);
            let editor = self
                .editor
                .get_or_insert_with(|| Box::new(Editor::new(audio, cursor)));
            editor.navigate(ui, &audio.source, cursor);
            editor.plot(app, ui, asset, audio);
            editor.fields.show(ui);
            action = action.or(editor.actions(ui, audio, panel));
        }
        action.map(Ok)
    }
}

impl Editor {
    fn new(audio: &SampleAudio, cursor: Option<u64>) -> Self {
        let saved = audio.spectral_repair();
        let at = saved
            .and_then(|s| audible_center(&audio.source, &s.frames))
            .or(cursor)
            .unwrap_or(audio.source.start);
        let length = saved.map_or(SECOND * 4, |s| {
            (s.frames.end - s.frames.start).max(SECOND * 4)
        });
        Self {
            visible: window(&audio.source, at, length),
            analysis: Analysis::Idle,
            fields: Fields::new(saved),
        }
    }

    fn navigate(&mut self, ui: &mut egui::Ui, source: &Range<u64>, cursor: Option<u64>) {
        let length = self.visible.end - self.visible.start;
        let center = self.visible.start.midpoint(self.visible.end);
        ui.horizontal_wrapped(|ui| {
            for (label, id, at, size) in [
                ("−", "spectral_out", center, length * 2),
                ("+", "spectral_in", center, (length / 2).max(HOP * 4)),
                ("‹", "spectral_prev", center.saturating_sub(length), length),
                ("›", "spectral_next", center.saturating_add(length), length),
                (
                    "At cursor",
                    "spectral_cursor",
                    cursor.unwrap_or(center),
                    length,
                ),
            ] {
                let next = window(source, at, size);
                let response = ui.add_enabled(next != self.visible, egui::Button::new(label));
                record_strip_rect(id, response.rect);
                if response.clicked() {
                    self.visible = next;
                    self.analysis = Analysis::Idle;
                }
            }
            ui.label(format!("{} ms", (length * 1000).div_ceil(SECOND)));
        });
    }

    fn plot(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        audio: &SampleAudio,
    ) {
        if !ui.is_enabled() {
            if matches!(self.analysis, Analysis::Reading { .. }) {
                self.analysis = Analysis::Idle;
            }
        } else if matches!(self.analysis, Analysis::Idle) {
            let asset = asset.clone();
            let frames = self.visible.clone();
            let decoded = audio.decoded_frames;
            self.analysis = Analysis::reading(Job::start(app, ui.ctx(), move |media, cancel| {
                read(media, &asset, frames, decoded, cancel)
            }));
        } else if let Analysis::Reading {
            job,
            recheck_studio,
        } = &self.analysis
            && let Some(result) = job.poll(app, asset)
        {
            self.analysis = match result {
                Ok(graph) if *recheck_studio => {
                    Analysis::reading(Job::verify(app, ui.ctx(), asset, graph))
                }
                Ok(graph) => Analysis::Ready(SpectralPlot::new(graph)),
                Err(error) => Analysis::Failed(error),
            };
        }
        match &mut self.analysis {
            Analysis::Ready(plot) => {
                let mut selection = self.fields.selection(audio);
                let response = plot.show(ui, HEIGHT, &mut selection);
                record_strip_rect("spectral_plot", response.rect);
                if response.changed() {
                    if let Some(area) = &mut selection
                        && area.frames.end - area.frames.start > MAX_QUERY_FRAMES
                    {
                        if area.frames.start < self.visible.start {
                            area.frames.end = area.frames.start + MAX_QUERY_FRAMES;
                        } else {
                            area.frames.start = area.frames.end - MAX_QUERY_FRAMES;
                        }
                    }
                    self.fields.set(selection.as_ref());
                }
            }
            Analysis::Failed(error) => {
                ui.colored_label(color::STATUS_DANGER, error);
                if ui.button("Retry spectrum").clicked() {
                    self.analysis = Analysis::Idle;
                    ui.ctx().request_repaint();
                }
            }
            Analysis::Idle | Analysis::Reading { .. } => {
                let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), HEIGHT));
                egui::Spinner::new().paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(18.)),
                );
            }
        }
    }

    fn actions(
        &mut self,
        ui: &mut egui::Ui,
        audio: &SampleAudio,
        panel: &mut Panel,
    ) -> Option<Action> {
        let selected = self.fields.selection(audio);
        let at = selected
            .as_ref()
            .and_then(|s| audible_center(&audio.source, &s.frames));
        let repair = selected
            .zip(self.fields.attenuation())
            .map(|(area, attenuation_tenth_db)| SpectralCorrection {
                frames: area.frames,
                band_hz: area.band_hz,
                attenuation_tenth_db,
                enabled: true,
            });
        let apply = matches!(self.analysis, Analysis::Ready(_))
            && at.is_some()
            && repair.is_some()
            && repair.as_ref() != audio.spectral_repair();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(at.is_some(), egui::Button::new("Go to selection"))
                .clicked()
                && let Some(at) = at
            {
                panel.set_cursor(audio, audio.at + (at - audio.source.start));
                if !self.visible.contains(&at) {
                    self.visible = window(&audio.source, at, self.visible.end - self.visible.start);
                    self.analysis = Analysis::Idle;
                    ui.ctx().request_repaint();
                }
            }
            if ui.add_enabled(apply, egui::Button::new("Apply")).clicked() {
                return Some(edit(repair));
            }
            None
        })
        .inner
    }
}
