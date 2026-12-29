//! Render only on request. A finished take stays in memory until Apply.
mod take;

use std::{ops::Range, path::PathBuf, sync::Arc};

use kinewright_core::SampleAudio;
use kinewright_media::SessionMedia;

use super::{
    AUDIO_EDIT_RATE, Dispatch, Job, KinewrightApp, MediaAsset, Selection, View, cancel_requested,
    color, egui,
};

#[cfg(test)]
pub(super) type Render = fn(
    &SessionMedia,
    &MediaAsset,
    Range<u64>,
    &std::path::Path,
    u8,
    &kinewright_core::ExportCancellation,
) -> Result<Vec<f32>, kinewright_core::MediaError>;

pub(super) struct Section {
    open: bool,
    mix: u8,
    editor: Option<Box<Editor>>,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            open: false,
            mix: 50,
            editor: None,
        }
    }
}

#[derive(PartialEq, Eq)]
struct Inputs {
    model: PathBuf,
    destination: take::Destination,
    selection: Selection,
    frames: Range<u64>,
    mix: u8,
}

impl Inputs {
    fn new(app: &KinewrightApp, audio: &SampleAudio, mix: u8) -> Result<Self, &'static str> {
        let frames = audio.source.clone();
        let rate = u64::from(AUDIO_EDIT_RATE);
        if !(rate / 10..=30 * rate).contains(&frames.end.saturating_sub(frames.start)) {
            return Err("Select 100 ms to 30 s.");
        }
        if audio.spectral_repair().is_some() {
            return Err("Remove spectral repair first.");
        }
        let project = app.focused();
        #[cfg(test)]
        let model = app.sample_editor.voice_model.clone();
        #[cfg(not(test))]
        let model = std::env::var_os("KINEWRIGHT_DEEP_FILTER").map(PathBuf::from);
        Ok(Self {
            destination: take::destination(project)?,
            model: model
                .filter(|path| path.is_absolute())
                .ok_or("Voice model unavailable.")?,
            selection: project.selection.clips_only(),
            frames,
            mix,
        })
    }

    fn render(
        &self,
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        asset: &MediaAsset,
    ) -> Result<Job<Vec<f32>>, String> {
        let asset = asset.clone();
        let render = SessionMedia::render_voice_take;
        #[cfg(test)]
        let render = app.sample_editor.voice_render.unwrap_or(render);
        let frames = self.frames.clone();
        let model = self.model.clone();
        let mix = self.mix;
        Job::start(app, ctx, move |media, cancel| {
            let count = frames.end - frames.start;
            let samples =
                render(media, &asset, frames, &model, mix, cancel).map_err(|e| e.to_string())?;
            if u64::try_from(samples.len()) != Ok(2 * count) {
                return Err("Voice take length changed.".into());
            }
            Ok(samples)
        })
    }
}

struct Editor {
    inputs: Inputs,
    stage: Stage,
    error: Option<String>,
}

enum Stage {
    Idle,
    Rendering(Job<Vec<f32>>),
    Ready(Arc<Vec<f32>>),
    Saving(Arc<Vec<f32>>, Job<take::Prepared>),
}

impl Editor {
    fn show(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        refreshing: bool,
    ) -> Option<take::Prepared> {
        match &self.stage {
            Stage::Idle => {
                let label = if self.error.is_some() {
                    "Retry"
                } else {
                    "Render"
                };
                if ui
                    .add_enabled(!refreshing, egui::Button::new(label))
                    .clicked()
                {
                    self.error = None;
                    match self.inputs.render(app, ui.ctx(), asset) {
                        Ok(job) => self.stage = Stage::Rendering(job),
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            Stage::Rendering(job) => {
                if cancel_requested(ui, "Isolating…") {
                    self.stage = Stage::Idle;
                } else if !refreshing && let Some(result) = job.poll(app, asset) {
                    self.stage = match result {
                        Ok(samples) => Stage::Ready(Arc::new(samples)),
                        Err(error) => {
                            self.error = Some(error);
                            Stage::Idle
                        }
                    };
                    ui.ctx().request_repaint();
                }
            }
            Stage::Ready(samples) => {
                if ui
                    .add_enabled(!refreshing, egui::Button::new("Apply take"))
                    .clicked()
                {
                    self.error = None;
                    match take::save(app, ui.ctx(), asset, Arc::clone(samples)) {
                        Ok(job) => self.stage = Stage::Saving(Arc::clone(samples), job),
                        Err(error) => self.error = Some(error),
                    }
                } else if ui.button("Discard").clicked() {
                    self.stage = Stage::Idle;
                    self.error = None;
                }
            }
            Stage::Saving(samples, job) => {
                if cancel_requested(ui, "Saving take…") {
                    self.stage = Stage::Ready(Arc::clone(samples));
                } else if !refreshing && let Some(result) = job.poll(app, asset) {
                    self.stage = Stage::Ready(Arc::clone(samples));
                    ui.ctx().request_repaint();
                    match result {
                        Ok(take) => return Some(take),
                        Err(error) => self.error = Some(error),
                    }
                }
            }
        }
        None
    }
}

impl Section {
    pub(super) fn reopen(&self) -> Self {
        Self {
            open: self.open,
            mix: self.mix,
            editor: None,
        }
    }

    pub(super) fn discard(&mut self) {
        self.editor = None;
    }

    fn show(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        audio: &SampleAudio,
        refreshing: bool,
    ) -> Option<take::Prepared> {
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.open, "Voice isolation");
            if self.open {
                ui.label("Mix");
                let response = ui.add(
                    egui::DragValue::new(&mut self.mix)
                        .range(1..=100)
                        .suffix("%"),
                );
                crate::mixer_ui::record_strip_rect("voice_mix", response.rect);
            }
        });
        if !self.open {
            self.discard();
            return None;
        }
        let inputs = match Inputs::new(app, audio, self.mix) {
            Ok(inputs) => inputs,
            Err(reason) => {
                self.discard();
                ui.label(reason);
                return None;
            }
        };
        self.editor.take_if(|editor| editor.inputs != inputs);
        let editor = self.editor.get_or_insert_with(|| {
            Box::new(Editor {
                inputs,
                stage: Stage::Idle,
                error: None,
            })
        });
        let take = ui
            .horizontal_wrapped(|ui| editor.show(app, ui, asset, refreshing))
            .inner;
        if let Some(error) = &editor.error {
            ui.colored_label(color::STATUS_DANGER, error);
        }
        take
    }
}

impl View {
    pub(super) fn voice_controls(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        audio: &SampleAudio,
        unavailable: bool,
        refreshing: bool,
    ) {
        if matches!(self.dispatch, Dispatch::StudioTake) {
            // The writer temporarily owns the attachment. Keep the rendered
            // take hidden until a refusal returns to the same cut. A committed
            // edit replaces this view when its document revision changes.
            if app.focused().ja1_job.is_some() {
                return;
            }
            self.dispatch = Dispatch::Idle;
        }
        let enabled =
            !unavailable && app.edit_loop.is_none() && matches!(self.dispatch, Dispatch::Idle);
        if unavailable || app.edit_loop.is_some() {
            self.voice.discard();
        } else if matches!(self.dispatch, Dispatch::Checking { .. }) {
            // A rejected edit leaves the cut unchanged. Keep completed samples
            // until a new document is accepted, but cancel in-flight work.
            self.voice
                .editor
                .take_if(|editor| !matches!(editor.stage, Stage::Ready(_)));
        }
        let take = ui
            .push_id(("voice", self.target, self.revision), |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    self.voice.show(app, ui, asset, audio, refreshing)
                })
                .inner
            })
            .inner;
        if enabled && let Some(take) = take {
            self.submit_take(app, take, asset, audio.source.clone());
        }
    }
}
