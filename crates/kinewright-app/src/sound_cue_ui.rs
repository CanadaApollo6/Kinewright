//! Place a sound from the media bin so its impact lands on the playhead.

use std::sync::{Arc, mpsc};

use eframe::egui;
use kinewright_agent::sound_cue::{self, Cue, DEFAULT_GAIN_TENTH_DB, Plan, Recording, SAMPLE_RATE};
use kinewright_core::{
    AssetId, CLIP_GAIN_MAX, CLIP_GAIN_MIN, Command, CompositeId, Document, ExportCancellation,
    FrameRounding, IncidentSubject, LegacyMediaGrant, MediaAsset, MediaKind, TimeCode,
    TimelineRevision, map_frames_with_rounding,
};

use crate::{
    app::KinewrightApp,
    mixer_ui::record_strip_rect,
    project::ProjectSession,
    studio::Mode,
    theme::{self, color, space},
    timeline_ui::{format_timecode, lane_caption},
};

const SAMPLES_PER_MILLISECOND: f64 = SAMPLE_RATE as f64 / 1_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    impact_sample: u64,
    gain_tenth_db: i32,
    fade_out_frames: TimeCode,
    exact: bool,
    fade_out_samples: u64,
}

/// A plan, and everything it was made from.
struct Planned {
    document: Arc<Document>,
    target: TimeCode,
    settings: Settings,
    plan: Result<Plan, String>,
    verification: Option<Measurement>,
}

/// The open dialog. It belongs to one timeline of one project, and its target
/// is that timeline's playhead.
pub(crate) struct SoundCueDialog {
    asset: AssetId,
    session: u64,
    review_generation: u64,
    timeline: CompositeId,
    settings: Settings,
    planned: Option<Planned>,
    measurement: Option<Measurement>,
}

struct Measurement {
    revision: TimelineRevision,
    asset: MediaAsset,
    grant: Option<LegacyMediaGrant>,
    inputs: Option<Arc<kinewright_media::owned_io::PlaybackInputs>>,
    cancel: ExportCancellation,
    reply: mpsc::Receiver<Result<Recording, String>>,
    result: Option<Result<Recording, String>>,
}

impl Drop for Measurement {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Measurement {
    fn current(&self, session: &ProjectSession, asset: &MediaAsset) -> bool {
        self.revision == session.revision
            && self.asset == *asset
            && self.grant == session.legacy_media()
            && self
                .grant
                .as_ref()
                .is_none_or(|grant| grant.check().is_ok())
            && match (&self.inputs, &session.studio.manual_inputs) {
                (Some(before), Some(now)) => Arc::ptr_eq(before, now),
                (None, None) => true,
                _ => false,
            }
    }

    fn start(session: &ProjectSession, asset: &MediaAsset, ctx: egui::Context) -> Self {
        let (tx, reply) = mpsc::channel();
        let cancel = ExportCancellation::default();
        let signal = cancel.clone();
        let analysis = session.analysis();
        let sound = asset.clone();
        let worker = std::thread::Builder::new()
            .name("sound-cue".into())
            .spawn(move || {
                let result = Recording::measure(analysis.as_ref(), &sound, &signal);
                if tx.send(result).is_ok() {
                    ctx.request_repaint();
                }
            });
        Self {
            revision: session.revision,
            asset: asset.clone(),
            grant: session.legacy_media(),
            inputs: session.studio.manual_inputs.clone(),
            cancel,
            reply,
            result: worker.err().map(|error| Err(error.to_string())),
        }
    }

    fn recording(&self) -> Option<&Recording> {
        self.result.as_ref()?.as_ref().ok()
    }

    fn poll(&mut self) {
        if self.result.is_none() {
            self.result = match self.reply.try_recv() {
                Ok(reply) => Some(reply),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Could not measure the recording.".into()))
                }
            };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Cancel,
    Verify,
    Retry,
    Place,
}

impl KinewrightApp {
    pub(crate) fn open_sound_cue_dialog(&mut self, asset: AssetId) {
        if self.refuse_ja1_manual_edit() {
            return;
        }
        let session = self.focused();
        self.sound_cue_dialog = Some(SoundCueDialog {
            asset,
            session: session.id,
            review_generation: self.branch_review_generation,
            timeline: session.open_timeline(),
            settings: Settings {
                impact_sample: 0,
                gain_tenth_db: DEFAULT_GAIN_TENTH_DB,
                fade_out_frames: TimeCode::ZERO,
                exact: false,
                fade_out_samples: 0,
            },
            planned: None,
            measurement: None,
        });
    }

    /// Why nothing can be placed at the playhead now.
    fn sound_cue_block(&self) -> Option<String> {
        if let Some(reason) = self.manual_edit_refusal() {
            Some(reason)
        } else if self.edit_loop.is_some() {
            Some("Close Loop Cut to place a sound at the playhead.".to_owned())
        } else if self.playing {
            Some("Pause playback to place the sound.".to_owned())
        } else {
            None
        }
    }

    pub(crate) fn show_sound_cue_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.sound_cue_dialog.take() else {
            return;
        };
        let session = self.focused();
        // Another project, timeline or Studio version has its own playhead.
        if session.id != dialog.session
            || session.open_timeline() != dialog.timeline
            || session.studio.mode != Mode::Editor
            || session.studio.selection.is_some()
        {
            return;
        }
        let document = Arc::clone(session.view());
        let Some(asset) = document.asset(dialog.asset) else {
            "The sound is no longer in the project.".clone_into(&mut self.status);
            return;
        };
        let target = session.position;
        // A/B suspends dialog polling. A verification that finished during
        // review no longer authorizes placing the sound on return.
        if dialog.review_generation != self.branch_review_generation {
            dialog.review_generation = self.branch_review_generation;
            dialog.planned = None;
            dialog.measurement = None;
        }
        let mut blocked = self.sound_cue_block();
        if dialog.settings.exact
            && blocked.is_none()
            && let Some(inputs) = &session.studio.manual_inputs
            && let Err(error) = inputs.check_local_grant()
        {
            blocked = Some(error.to_string());
        }
        if dialog.settings.exact && blocked.is_none() {
            if dialog
                .measurement
                .as_ref()
                .is_none_or(|job| !job.current(session, asset))
            {
                dialog.planned = None;
                dialog.measurement = Some(Measurement::start(session, asset, ctx.clone()));
            }
            if let Some(job) = &mut dialog.measurement {
                job.poll();
            }
        } else if dialog.measurement.take().is_some() {
            dialog.planned = None;
        }
        let mut action = Action::Stay;
        egui::Window::new("Place sound at playhead")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                action = dialog.show(ui, &document, asset, target, blocked.as_deref());
            });
        match action {
            Action::Stay => {}
            Action::Cancel => return,
            Action::Retry => {
                dialog.planned = None;
                dialog.measurement = Some(Measurement::start(session, asset, ctx.clone()));
                ctx.request_repaint();
            }
            Action::Verify => {
                if let Some(planned) = &mut dialog.planned {
                    planned.verification = Some(Measurement::start(session, asset, ctx.clone()));
                }
            }
            Action::Place => return self.place_sound_cue(dialog, &asset.name),
        }
        self.sound_cue_dialog = Some(dialog);
    }

    /// Send the plan on screen as one undo step. The revision gate refuses it
    /// if another edit reached the project first.
    fn place_sound_cue(&mut self, mut dialog: SoundCueDialog, name: &str) {
        let Some(Planned {
            target,
            plan: Ok(plan),
            ..
        }) = dialog.planned.take()
        else {
            return;
        };
        let expected = self.focused().revision;
        let command = Command::DoBatchIfRevision {
            expected,
            operations: plan.operations,
        };
        if let Err(error) = self.focused_mut().send_manual_command(command) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Asset(dialog.asset),
                "Core actor stopped while placing a sound",
            );
            self.sound_cue_dialog = Some(dialog);
        } else {
            self.status = format!("Placing {name} at frame {target}…");
        }
    }
}

impl SoundCueDialog {
    /// The plan for what is on screen, made again only when that changes.
    fn plan(&mut self, document: &Arc<Document>, target: TimeCode) -> &Result<Plan, String> {
        let settings = self.settings;
        let held = self.planned.take().filter(|held| {
            Arc::ptr_eq(&held.document, document)
                && held.target == target
                && held.settings == settings
        });
        let planned = held.unwrap_or_else(|| Planned {
            document: Arc::clone(document),
            target,
            settings,
            verification: None,
            plan: {
                let cue = Cue {
                    asset: self.asset,
                    target,
                    impact_sample: settings.impact_sample,
                    gain_tenth_db: settings.gain_tenth_db,
                    fade_out_frames: if settings.exact {
                        TimeCode::ZERO
                    } else {
                        settings.fade_out_frames
                    },
                    track: None,
                };
                if settings.exact {
                    match self
                        .measurement
                        .as_ref()
                        .and_then(|job| job.result.as_ref())
                    {
                        Some(Ok(recording)) => sound_cue::plan_exact(
                            document,
                            cue,
                            recording,
                            settings.fade_out_samples,
                        ),
                        Some(Err(error)) => Err(error.clone()),
                        None => Err("Recording unavailable.".into()),
                    }
                } else {
                    sound_cue::plan(document, cue)
                }
            },
        });
        &self.planned.insert(planned).plan
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        asset: &MediaAsset,
        target: TimeCode,
        blocked: Option<&str>,
    ) -> Action {
        ui.set_width((ui.ctx().content_rect().width() - space::EIGHT).clamp(180.0, 320.0));
        ui.add(egui::Label::new(theme::caps_label(&asset.name, color::TEXT_MUTED)).truncate());
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.settings.exact, false, "Frames");
            let exact = ui.selectable_value(&mut self.settings.exact, true, "Samples · 48 kHz");
            record_strip_rect("sound_cue_exact", exact.rect);
            if exact.changed() {
                self.planned = None;
                ui.ctx().request_repaint();
            }
        });
        self.controls(ui, document, asset);
        ui.separator();
        let shot = document
            .composite(document.timeline_id())
            .map(|shot| format!(" in {}", shot.name))
            .unwrap_or_default();
        if self.settings.exact {
            let hit = kinewright_media::frame_to_samples(target, SAMPLE_RATE, document.fps);
            ui.label(format!("Hit: frame {target} · sample {hit}{shot}"));
        } else {
            ui.label(format!("Hit: {}{shot}", moment(target, document)));
        }
        let ready = if let Some(reason) = blocked {
            ui.colored_label(color::STATUS_WARNING, reason);
            false
        } else if self.settings.exact
            && self
                .measurement
                .as_ref()
                .is_none_or(|job| job.result.is_none())
        {
            ui.spinner();
            false
        } else {
            match self.plan(document, target) {
                Ok(plan) => {
                    if let Some(at) = plan.at_sample {
                        ui.label(format!("Start: sample {at}"));
                    } else {
                        ui.label(format!("Start: {}", moment(plan.at, document)));
                    }
                    ui.label(format!("Track: {}", track_name(plan, document)));
                    if let Some(text) = rounding_text(plan.alignment_error_samples) {
                        ui.colored_label(color::STATUS_WARNING, text);
                    }
                    true
                }
                Err(reason) => {
                    ui.colored_label(color::STATUS_DANGER, reason);
                    false
                }
            }
        };
        if blocked.is_none()
            && self.settings.exact
            && self
                .measurement
                .as_ref()
                .and_then(|job| job.result.as_ref())
                .is_some_and(Result::is_err)
        {
            let retry = ui.button("Retry");
            record_strip_rect("sound_cue_retry", retry.rect);
            if retry.clicked() {
                return Action::Retry;
            }
        }
        self.placement_buttons(ui, ready)
    }

    fn placement_buttons(&mut self, ui: &mut egui::Ui, ready: bool) -> Action {
        let mut action = Action::Stay;
        let mut checking = false;
        if ready
            && let Some(check) = self
                .planned
                .as_mut()
                .and_then(|plan| plan.verification.as_mut())
        {
            check.poll();
            let preview = self.measurement.as_ref().and_then(Measurement::recording);
            match &check.result {
                None => checking = true,
                Some(Err(error)) => {
                    ui.colored_label(color::STATUS_DANGER, error);
                }
                Some(Ok(sound))
                    if preview.is_some_and(|prior| {
                        prior.stream() == sound.stream() && prior.samples() == sound.samples()
                    }) =>
                {
                    checking = true;
                    action = Action::Place;
                }
                Some(Ok(_)) => {
                    ui.colored_label(color::STATUS_DANGER, "The recording has changed.");
                }
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            let place = ui.add_enabled(ready && !checking, egui::Button::new("Place sound"));
            record_strip_rect("sound_cue_place", place.rect);
            if place.clicked() {
                action = if self.settings.exact {
                    Action::Verify
                } else {
                    Action::Place
                };
            }
            let cancel = ui.button("Cancel");
            record_strip_rect("sound_cue_cancel", cancel.rect);
            if cancel.clicked() {
                action = Action::Cancel;
            } else if cancel.is_pointer_button_down_on() {
                action = Action::Stay;
            }
            if checking {
                ui.spinner();
            }
        });
        action
    }

    fn controls(&mut self, ui: &mut egui::Ui, document: &Document, asset: &MediaAsset) {
        let settings = &mut self.settings;
        let samples = self
            .measurement
            .as_ref()
            .and_then(Measurement::recording)
            .map(Recording::samples);
        let last_sample = file_samples(asset).saturating_sub(1);
        let longest_fade =
            map_frames_with_rounding(asset.duration, asset.fps, document.fps, FrameRounding::Ceil)
                .map_or(0, |frames| frames.0);
        egui::Grid::new("sound-cue-settings")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Impact in file");
                if settings.exact {
                    ui.add_enabled(
                        samples.is_some(),
                        egui::DragValue::new(&mut settings.impact_sample)
                            .range(0..=samples.unwrap_or(u64::MAX).saturating_sub(1))
                            .clamp_existing_to_range(false)
                            .suffix(" samples"),
                    );
                } else {
                    ui.add(
                        egui::DragValue::from_get_set(|next| {
                            if let Some(next) = next {
                                settings.impact_sample = sample_at(next).min(last_sample);
                            }
                            milliseconds(settings.impact_sample)
                        })
                        .range(0.0..=milliseconds(last_sample))
                        .speed(1.0)
                        .max_decimals(2)
                        .suffix(" ms"),
                    )
                    .on_hover_text("Time from the start of the file to the hit");
                }
                ui.end_row();
                ui.label("Gain");
                ui.add(
                    egui::DragValue::from_get_set(|next| {
                        if let Some(next) = next {
                            settings.gain_tenth_db = tenth_db(next);
                        }
                        f64::from(settings.gain_tenth_db) / 10.0
                    })
                    .range(f64::from(CLIP_GAIN_MIN) / 10.0..=f64::from(CLIP_GAIN_MAX) / 10.0)
                    .speed(0.1)
                    .fixed_decimals(1)
                    .suffix(" dB"),
                );
                ui.end_row();
                ui.label("Fade out");
                if settings.exact {
                    ui.add_enabled(
                        samples.is_some(),
                        egui::DragValue::new(&mut settings.fade_out_samples)
                            .range(0..=samples.unwrap_or(u64::MAX))
                            .clamp_existing_to_range(false)
                            .suffix(" samples"),
                    );
                } else {
                    ui.add(
                        egui::DragValue::new(&mut settings.fade_out_frames.0)
                            .range(0..=longest_fade)
                            .suffix(" frames"),
                    );
                }
                ui.end_row();
            });
    }
}

/// The media bin's way in, for a file that is only sound.
pub(crate) fn sound_cue_button(ui: &mut egui::Ui, asset: &MediaAsset) -> bool {
    if asset.kind != MediaKind::Audio {
        return false;
    }
    let button = ui
        .button("Place sound at playhead…")
        .on_hover_text("Line up a hit in this sound with the playhead");
    record_strip_rect("media_place_sound", button.rect);
    button.clicked()
}

pub(crate) fn moment(at: TimeCode, document: &Document) -> String {
    format!("{} · frame {at}", format_timecode(at, document.fps))
}

fn track_name(plan: &Plan, document: &Document) -> String {
    if plan.creates_track {
        return "new SFX track".to_owned();
    }
    document
        .tracks
        .iter()
        .enumerate()
        .find(|(_, track)| track.id == plan.track)
        .map_or_else(
            || format!("track {}", plan.track),
            |(index, track)| lane_caption(track, index).0,
        )
}

/// How far the hit is from the playhead, when whole frames cannot meet it.
fn rounding_text(error_samples: i64) -> Option<String> {
    let direction = match error_samples {
        0 => return None,
        1.. => "late",
        _ => "early",
    };
    let samples = error_samples.unsigned_abs();
    let unit = if samples == 1 { "sample" } else { "samples" };
    Some(format!(
        "The hit is {:.2} ms {direction} ({samples} {unit}), because clips start on whole frames.",
        milliseconds(samples)
    ))
}

fn file_samples(asset: &MediaAsset) -> u64 {
    kinewright_media::frame_to_samples(asset.duration, SAMPLE_RATE, asset.fps)
}

#[allow(
    clippy::cast_precision_loss,
    reason = "a sound file is far shorter than 2^53 samples"
)]
fn milliseconds(samples: u64) -> f64 {
    samples as f64 / SAMPLES_PER_MILLISECOND
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is rounded and not negative, and the caller bounds it"
)]
fn sample_at(milliseconds: f64) -> u64 {
    (milliseconds.max(0.0) * SAMPLES_PER_MILLISECOND).round() as u64
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the control's range is far inside i32"
)]
fn tenth_db(decibels: f64) -> i32 {
    ((decibels * 10.0).round() as i32).clamp(CLIP_GAIN_MIN, CLIP_GAIN_MAX)
}

#[cfg(test)]
#[path = "sound_cue_ui_tests.rs"]
mod cue_checks;
