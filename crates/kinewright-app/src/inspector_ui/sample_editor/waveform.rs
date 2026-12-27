use std::{ops::Range, sync::Arc};

use eframe::egui::{self, emath::Numeric};
use kinewright_core::{
    AUDIO_EDIT_RATE, Analysis, AssetId, Document, ExportCancellation, MediaAsset, Operation,
    ReviewFormat, SampleAudio, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::SessionMedia;

use super::{Job, Panel};
use crate::{app::KinewrightApp, mixer_ui::record_strip_rect, theme::color};

const WINDOW: u64 = AUDIO_EDIT_RATE as u64;
const MIN_WINDOW: u64 = 16;

#[derive(Default)]
pub(super) struct Waveform {
    pub(super) zoom: u32,
    visible: Range<u64>,
    data: Option<Read>,
}

struct Read {
    range: Range<u64>,
    state: State,
}

impl Read {
    fn covers(&self, visible: &Range<u64>) -> bool {
        self.range.start <= visible.start && self.range.end >= visible.end
    }
}

type Samples = Vec<[i16; 2]>;

enum State {
    Loading(Job<Result<Samples, String>>),
    Ready(Samples),
    Failed(String),
}

// Keep the admitted namespace, but isolate one exact source slice from every
// edit, effect, bus and other track. The session review returns PCM16 stereo.
fn read(
    media: &SessionMedia,
    project: &Document,
    asset: AssetId,
    source: Range<u64>,
    decoded_frames: u64,
    cancel: &ExportCancellation,
) -> Result<Samples, String> {
    let count = source.end - source.start;
    if count == 0 || count > WINDOW || cancel.is_cancelled() {
        return Err("Invalid waveform window.".into());
    }
    let track = TrackId(1);
    let mut isolated = Document {
        media_pool: project.media_pool.clone(),
        lut_assets: project.lut_assets.clone(),
        tracks: vec![Track {
            id: track,
            name: None,
            kind: TrackKind::Audio,
            clips: Vec::new(),
            sync_lock: true,
        }],
        ..Document::default()
    };
    Operation::AddSampleAudio {
        track,
        asset,
        at: 0,
        source,
        decoded_frames,
    }
    .apply(&mut isolated)
    .map_err(|e| e.to_string())?;
    let range = TimeCode::ZERO..isolated.duration;
    let output = media
        .review_range(Arc::new(isolated), range, ReviewFormat::FramesAndAudio)
        .map_err(|e| e.to_string())?;
    let wav = output.bytes;
    if output.sample_frames != count
        || wav.len() as u64 != 44 + 4 * count
        || &wav[8..16] != b"WAVEfmt "
        || wav[20..24] != [1, 0, 2, 0]
        || wav[24..28] != AUDIO_EDIT_RATE.to_le_bytes()
        || wav[34..36] != [16, 0]
        || &wav[36..40] != b"data"
    {
        return Err("Incomplete stereo waveform.".into());
    }
    Ok(wav[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|s| {
            [
                i16::from_le_bytes([s[0], s[1]]),
                i16::from_le_bytes([s[2], s[3]]),
            ]
        })
        .collect())
}

fn centered(source: &Range<u64>, at: u64, length: u64) -> Range<u64> {
    let length = length.min(source.end - source.start);
    let start = at
        .saturating_sub(length / 2)
        .clamp(source.start, source.end - length);
    start..start + length
}

impl Waveform {
    pub(super) fn discard_read(&mut self) {
        self.data = None;
    }

    fn load(
        &mut self,
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        asset: &MediaAsset,
        audio: &SampleAudio,
    ) {
        if self
            .data
            .as_ref()
            .is_none_or(|read| !read.covers(&self.visible))
        {
            self.data = None;
            let gate = Arc::clone(&app.comparison_cache.render);
            if matches!(gate.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
                return;
            }
            let center = self.visible.start.midpoint(self.visible.end);
            let range = centered(&audio.source, center, WINDOW);
            let source = range.clone();
            let frames = audio.decoded_frames;
            let document = Arc::clone(&app.focused().document);
            let asset = asset.clone();
            let job = Job::start(app, ctx, move |media, cancel| {
                let verify = || {
                    media
                        .verify_sample_source(&asset, cancel)
                        .map_err(|e| e.to_string())
                };
                verify()?;
                let result = {
                    let _guard = gate
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    read(media, &document, asset.id, source, frames, cancel)
                };
                verify()?;
                Ok(result)
            });
            self.data = Some(Read {
                range,
                state: job.map_or_else(State::Failed, State::Loading),
            });
        }
        if let Some(read) = &mut self.data
            && let State::Loading(job) = &read.state
            && let Some(result) = job.poll(app, asset)
        {
            read.state = result.flatten().map_or_else(State::Failed, State::Ready);
        }
    }

    fn navigate(&mut self, ui: &mut egui::Ui, audio: &SampleAudio, panel: &mut Panel) {
        let length = audio.source.end - audio.source.start;
        let cursor = panel.source_position(audio);
        let at = cursor
            .unwrap_or(audio.source.start)
            .min(audio.source.end - 1);
        let extent = |zoom: u32| (length.min(WINDOW) >> zoom).max(MIN_WINDOW).min(length);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.zoom > 0, egui::Button::new("−"))
                .clicked()
            {
                self.zoom -= 2;
            }
            if ui
                .add_enabled(extent(self.zoom) > MIN_WINDOW, egui::Button::new("+"))
                .clicked()
            {
                self.zoom += 2;
            }
            let size = extent(self.zoom);
            if self.visible.end - self.visible.start != size || !self.visible.contains(&at) {
                self.visible = centered(&audio.source, at, size);
            }
            for (text, target) in [
                ("‹", at.saturating_sub(size).max(audio.source.start)),
                ("›", (at + size).min(audio.source.end - 1)),
            ] {
                if ui
                    .add_enabled(target != at, egui::Button::new(text))
                    .clicked()
                {
                    panel.set_cursor(audio, audio.at + (target - audio.source.start));
                    self.visible = centered(&audio.source, target, size);
                }
            }
            ui.label(format!("{size} samples"));
        });
    }

    pub(super) fn show(
        &mut self,
        app: &mut KinewrightApp,
        ui: &mut egui::Ui,
        asset: &MediaAsset,
        audio: &SampleAudio,
        panel: &mut Panel,
        unavailable: bool,
    ) {
        self.navigate(ui, audio, panel);
        if ui.is_enabled() {
            self.load(app, ui.ctx(), asset, audio);
        } else {
            self.data.take_if(|read| {
                unavailable || !read.covers(&self.visible) || !matches!(read.state, State::Ready(_))
            });
        }
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 68.0),
            egui::Sense::click_and_drag(),
        );
        record_strip_rect("sample_wave", rect);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3, color::LETTERBOX);
        let plot = rect.shrink(4.0);
        let len = self.visible.end - self.visible.start;
        let x = |index: u64| {
            if len == 1 {
                plot.center().x
            } else {
                plot.left() + plot.width() * f32::from_f64(index.to_f64() / (len - 1).to_f64())
            }
        };
        if let Some(read) = &self.data {
            match &read.state {
                State::Ready(samples) => {
                    let from = usize::try_from(self.visible.start - read.range.start).unwrap();
                    let count = usize::try_from(len).unwrap();
                    paint(&painter, plot, &samples[from..from + count], x);
                }
                State::Failed(reason) => {
                    ui.colored_label(color::STATUS_DANGER, reason);
                    if ui.button("Retry waveform").clicked() {
                        self.data = None;
                    }
                }
                State::Loading(_) => egui::Spinner::new().paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(18.0)),
                ),
            }
        }
        if (response.clicked() || response.dragged() || response.drag_stopped())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let fraction = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
            let sample = u64::from_f64((f64::from(fraction) * (len - 1).to_f64()).round());
            panel.set_cursor(
                audio,
                audio.at + (self.visible.start - audio.source.start) + sample,
            );
        }
        if let Some(shape) = audio.envelope() {
            let first = shape.offset + (self.visible.start - audio.source.start);
            let start = shape.gain.partition_point(|key| key.at < first);
            for key in shape.gain[start..]
                .iter()
                .take_while(|key| key.at < first + len)
            {
                painter.circle_filled(
                    egui::pos2(x(key.at - first), plot.top()),
                    2.5,
                    color::STATUS_WARNING,
                );
            }
        }
        let cursor = panel.source_position(audio);
        if let Some(current) =
            cursor.filter(|at| self.visible.contains(at) || *at == self.visible.end)
        {
            let cursor_x = if current == self.visible.end {
                rect.right() - 1.0
            } else {
                x(current - self.visible.start)
            };
            painter.vline(cursor_x, rect.y_range(), (1.5, color::TEXT_PRIMARY));
        }
    }
}

fn paint(painter: &egui::Painter, rect: egui::Rect, samples: &[[i16; 2]], x: impl Fn(u64) -> f32) {
    let columns = usize::from_f64(f64::from(rect.width())).max(1);
    let step = samples.len().div_ceil(columns);
    for channel in 0..2 {
        let center = rect.top() + if channel == 0 { 0.25 } else { 0.75 } * rect.height();
        painter.hline(rect.x_range(), center, (1.0, color::BORDER_SUBTLE));
        let y = |value: i16| center - rect.height() * 0.23 * f32::from(value) / 32768.0;
        let mut previous = None;
        for (i, chunk) in samples.chunks(step).enumerate() {
            let x = x((i * step) as u64);
            if step == 1 {
                let point = egui::pos2(x, y(chunk[0][channel]));
                if let Some(prev) = previous {
                    painter.line_segment([prev, point], (1.2, color::ACCENT));
                }
                if samples.len() * 4 < columns {
                    painter.circle_filled(point, 1.9, color::ACCENT);
                }
                previous = Some(point);
            } else {
                let (low, high) = chunk.iter().fold((i16::MAX, i16::MIN), |(lo, hi), s| {
                    (lo.min(s[channel]), hi.max(s[channel]))
                });
                painter.vline(x, y(high) - 0.5..=y(low) + 0.5, (1.5, color::ACCENT));
            }
        }
    }
}
