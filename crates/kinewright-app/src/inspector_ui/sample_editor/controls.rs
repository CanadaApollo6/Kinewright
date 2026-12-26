use eframe::egui;
use kinewright_core::{AudioEdit, Clip, ClipId, SampleAudio, SampleGain, Track};

use crate::{mixer_ui::record_strip_rect, theme::color};

pub(super) enum Action {
    Convert(super::Measurement),
    Edit(AudioEdit),
    Gain(i32),
    Select(ClipId),
    Loop(u64),
}

type Request = Result<Action, &'static str>;

pub(super) struct Panel {
    cursor: String,
    at: String,
    source_in: String,
    source_out: String,
    fade_in: String,
    fade_out: String,
    db: String,
}

fn sample(text: &str) -> Result<u64, &'static str> {
    text.trim()
        .parse()
        .map_err(|_| "Enter a whole sample number.")
}

fn field(ui: &mut egui::Ui, name: &'static str, value: &mut String, width: f32) -> bool {
    let response = ui.add(
        egui::TextEdit::singleline(value)
            .id_salt(name)
            .font(egui::TextStyle::Monospace)
            .desired_width(width),
    );
    record_strip_rect(name, response.rect);
    response.changed()
}

fn gain_db(value: i32) -> String {
    format!("{:.1}", super::super::tenth_db_to_db(value))
}

fn tenth_db(text: &str) -> Result<i32, &'static str> {
    let error = "Enter gain in tenths of a dB.";
    let text = text.trim();
    let (whole, decimal) = text.split_once('.').unwrap_or((text, "0"));
    let fraction = decimal.parse::<i32>().map_err(|_| error)?;
    if decimal.len() != 1 {
        return Err(error);
    }
    whole
        .parse::<i32>()
        .map_err(|_| error)?
        .checked_mul(10)
        .and_then(|v| {
            v.checked_add(if text.starts_with('-') {
                -fraction
            } else {
                fraction
            })
        })
        .ok_or(error)
}

impl Panel {
    pub(super) fn new(clip: &Clip, audio: &SampleAudio, cursor: u64) -> Self {
        let envelope = audio.envelope();
        let mut panel = Self {
            cursor: cursor.to_string(),
            at: audio.at.to_string(),
            source_in: audio.source.start.to_string(),
            source_out: audio.source.end.to_string(),
            fade_in: envelope.map_or(0, |e| e.fade_in).to_string(),
            fade_out: envelope.map_or(0, |e| e.fade_out).to_string(),
            db: gain_db(clip.audio_gain_tenth_db),
        };
        panel.follow_key(audio);
        panel
    }

    pub(super) fn position(&self, audio: &SampleAudio) -> Result<u64, &'static str> {
        let at = sample(&self.cursor)?;
        let end = audio.at + (audio.source.end - audio.source.start);
        (audio.at..=end)
            .contains(&at)
            .then_some(at)
            .ok_or("Choose a sample in this clip.")
    }

    pub(super) fn source_position(&self, audio: &SampleAudio) -> Option<u64> {
        self.position(audio)
            .ok()
            .map(|at| audio.source.start + (at - audio.at))
    }

    fn key_at(&self, audio: &SampleAudio) -> Result<u64, &'static str> {
        let local = self.position(audio)? - audio.at;
        if local >= audio.source.end - audio.source.start {
            return Err("Choose a sample before the end.");
        }
        Ok(audio.envelope().map_or(0, |e| e.offset) + local)
    }

    fn follow_key(&mut self, audio: &SampleAudio) {
        if let Some(shape) = audio.envelope()
            && let Ok(at) = self.key_at(audio)
            && let Ok(index) = shape.gain.binary_search_by_key(&at, |key| key.at)
        {
            self.db = gain_db(shape.gain[index].tenth_db);
        }
    }

    pub(super) fn set_cursor(&mut self, audio: &SampleAudio, at: u64) {
        self.cursor = at.to_string();
        self.follow_key(audio);
    }

    pub(super) fn header(
        &self,
        ui: &mut egui::Ui,
        track: &Track,
        index: usize,
        audio: &SampleAudio,
        looping: bool,
        blocked: bool,
    ) -> Option<Request> {
        let mut request = None;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Samples · 48 kHz");
            for (text, neighbor) in [("Prev", index.checked_sub(1)), ("Next", Some(index + 1))] {
                let neighbor = neighbor.and_then(|i| track.clips.get(i));
                if ui
                    .add_enabled(neighbor.is_some(), egui::Button::new(text))
                    .clicked()
                    && let Some(clip) = neighbor
                {
                    request = Some(Ok(Action::Select(clip.id)));
                }
            }
            if ui
                .add_enabled(
                    looping || !blocked,
                    egui::Button::new(if looping { "Stop loop" } else { "Loop" }),
                )
                .clicked()
            {
                request = Some(if looping {
                    Ok(Action::Loop(audio.at))
                } else {
                    self.position(audio).map(Action::Loop)
                });
            }
        });
        let end = audio.at + (audio.source.end - audio.source.start);
        ui.monospace(format!("Timeline {}..{end}", audio.at));
        ui.monospace(format!(
            "Source   {}..{}",
            audio.source.start, audio.source.end
        ));
        request
    }

    pub(super) fn cuts(
        &mut self,
        ui: &mut egui::Ui,
        track: &Track,
        index: usize,
        audio: &SampleAudio,
    ) -> Option<Request> {
        let mut request = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Cursor");
            if field(ui, "sample_cursor", &mut self.cursor, 82.0) {
                self.follow_key(audio);
            }
            let end = audio.at + (audio.source.end - audio.source.start);
            for (label, delta) in [("−1", -1), ("+1", 1)] {
                let step = self
                    .position(audio)
                    .ok()
                    .and_then(|at| at.checked_add_signed(delta))
                    .filter(|at| (audio.at..=end).contains(at));
                if ui
                    .add_enabled(step.is_some(), egui::Button::new(label))
                    .clicked()
                    && let Some(at) = step
                {
                    self.set_cursor(audio, at);
                }
            }
            if ui.button("Split").clicked() {
                request = Some(
                    self.position(audio)
                        .map(|at| Action::Edit(AudioEdit::Split { at })),
                );
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Start");
            field(ui, "sample_move", &mut self.at, 82.0);
            let move_to = |at| {
                Action::Edit(AudioEdit::Move {
                    track: track.id,
                    at,
                })
            };
            if ui.button("Move").clicked() {
                request = Some(sample(&self.at).map(move_to));
            }
            for (label, delta) in [("← 1", -1), ("1 →", 1)] {
                let target = audio.at.checked_add_signed(delta);
                if ui
                    .add_enabled(target.is_some(), egui::Button::new(label))
                    .clicked()
                    && let Some(at) = target
                {
                    request = Some(Ok(move_to(at)));
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("In");
            field(ui, "sample_in", &mut self.source_in, 74.0);
            ui.label("Out");
            field(ui, "sample_out", &mut self.source_out, 74.0);
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Trim").clicked() {
                request = Some(sample(&self.source_in).and_then(|start| {
                    Ok(Action::Edit(AudioEdit::Trim {
                        source: start..sample(&self.source_out)?,
                    }))
                }));
            }
            if ui.button("Slip to in").clicked() {
                request = Some(
                    sample(&self.source_in)
                        .map(|source_start| Action::Edit(AudioEdit::Slip { source_start })),
                );
            }
            let next = track.clips.get(index + 1);
            if ui
                .add_enabled(next.is_some(), egui::Button::new("Join next"))
                .clicked()
                && let Some(next) = next
            {
                request = Some(Ok(Action::Edit(AudioEdit::Join { right: next.id })));
            }
        });
        request
    }

    fn change_key(&self, audio: &SampleAudio, remove: bool) -> Request {
        let at = self.key_at(audio)?;
        let shape = audio.envelope();
        let mut gain = shape.map_or_else(Vec::new, |e| e.gain.clone());
        let index = gain.binary_search_by_key(&at, |key| key.at);
        if remove {
            gain.remove(index.map_err(|_| "No key at this sample.")?);
        } else {
            let key = SampleGain {
                at,
                tenth_db: tenth_db(&self.db)?,
            };
            match index {
                Ok(index) => gain[index] = key,
                Err(index) => gain.insert(index, key),
            }
        }
        Ok(Action::Edit(AudioEdit::Shape {
            fade_in: shape.map_or(0, |e| e.fade_in),
            fade_out: shape.map_or(0, |e| e.fade_out),
            gain,
        }))
    }

    pub(super) fn shape(&mut self, ui: &mut egui::Ui, audio: &SampleAudio) -> Option<Request> {
        let mut request = None;
        let shape = audio.envelope();
        let length = audio.source.end - audio.source.start;
        let offset = shape.map_or(0, |e| e.offset);
        let inherited = shape.is_some_and(|e| e.offset != 0 || e.length != length);
        if inherited {
            let status = if shape.is_some_and(|e| e.length > audio.decoded_frames) {
                "Locked"
            } else {
                "Restore full clip to reshape"
            };
            ui.colored_label(
                color::STATUS_WARNING,
                format!("Envelope +{offset} · {status}"),
            );
        }
        ui.add_enabled_ui(!inherited, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Fade in");
                field(ui, "sample_fade_in", &mut self.fade_in, 54.0);
                ui.label("Out");
                field(ui, "sample_fade_out", &mut self.fade_out, 54.0);
                if ui.button("Set fades").clicked() {
                    request = Some(sample(&self.fade_in).and_then(|fade_in| {
                        Ok(Action::Edit(AudioEdit::Shape {
                            fade_in,
                            fade_out: sample(&self.fade_out)?,
                            gain: shape.map_or_else(Vec::new, |e| e.gain.clone()),
                        }))
                    }));
                }
            });
        });
        let keys = shape.map_or(&[][..], |e| e.gain.as_slice());
        ui.horizontal_wrapped(|ui| {
            ui.label("dB");
            field(ui, "sample_db", &mut self.db, 48.0);
            if ui
                .add_enabled(keys.is_empty(), egui::Button::new("Gain"))
                .clicked()
            {
                request = Some(tenth_db(&self.db).map(Action::Gain));
            }
            if ui
                .add_enabled(!inherited, egui::Button::new("Set key"))
                .clicked()
            {
                request = Some(self.change_key(audio, false));
            }
            let on_key = self
                .key_at(audio)
                .is_ok_and(|at| keys.binary_search_by_key(&at, |k| k.at).is_ok());
            if ui
                .add_enabled(!inherited && on_key, egui::Button::new("Delete key"))
                .clicked()
            {
                request = Some(self.change_key(audio, true));
            }
        });
        if !keys.is_empty() {
            ui.horizontal_wrapped(|ui| {
                let from = keys.partition_point(|k| k.at < offset);
                let to = keys.partition_point(|k| k.at < offset + length);
                let visible = &keys[from..to];
                ui.label(format!("Keys {}", visible.len()));
                let local = self.position(audio).unwrap_or(audio.at) - audio.at + offset;
                let prev = visible.partition_point(|k| k.at < local).checked_sub(1);
                let next = visible.partition_point(|k| k.at <= local);
                for (label, key) in [
                    ("Prev key", prev.and_then(|i| visible.get(i))),
                    ("Next key", visible.get(next)),
                ] {
                    if ui
                        .add_enabled(key.is_some(), egui::Button::new(label))
                        .clicked()
                        && let Some(key) = key
                    {
                        self.set_cursor(audio, audio.at + (key.at - offset));
                    }
                }
            });
        }
        request
    }
}
