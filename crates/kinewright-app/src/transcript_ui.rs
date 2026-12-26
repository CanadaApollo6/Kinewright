use std::{
    cell::RefCell,
    ops::{Range, RangeInclusive},
    sync::{Arc, Weak},
    time::Duration,
};

use eframe::egui;
use kinewright_core::{
    AssetId, AssetTranscript, CaptionCue, ClipId, Document, IncidentCode, IncidentObservation,
    IncidentSubject, LabelIncident, LegacyMediaIdentity, MediaAsset, TimeCode, TimelineRevision,
    TimelineTranscriptWord, TranscriptStatus, is_filler_word,
};

use crate::{
    app::KinewrightApp,
    captions::caption_readiness,
    icons::{self, Icon},
    theme::{color, radius, space},
    timeline_ui::format_timecode,
    transcript_edit::dedup_linked_timeline_words,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptScope {
    Asset,
    #[default]
    Timeline,
}

/// Site 5's note (`IN2B` §7 rule 1): the recognizer backend's string over
/// the failed asset — `panel_worker_error`, since nothing typed stands
/// behind it (§5). `Some` always: the caller edges novelty, this fn only
/// shapes. Pure: no clock, no document, no log.
///
/// The `Option` is the seam's uniform shape — every `*_panel_observation`
/// answers `None` for "nothing to note" — even though this site's caller
/// edges novelty itself and this fn never returns it.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn transcript_panel_observation(
    error: &str,
    asset: AssetId,
    revision: TimelineRevision,
) -> Option<IncidentObservation> {
    let mut observation = IncidentObservation::plain(
        IncidentCode::Label(LabelIncident::PanelWorkerError),
        IncidentSubject::Asset(asset),
        format!("Transcript: {error}"),
        revision,
    );
    observation.transient = true;
    Some(observation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TranscriptWordIdentity {
    clip: ClipId,
    source_start: TimeCode,
}

impl From<&TimelineTranscriptWord> for TranscriptWordIdentity {
    fn from(word: &TimelineTranscriptWord) -> Self {
        Self {
            clip: word.clip,
            source_start: word.source_start,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TranscriptSelection {
    anchor: TranscriptWordIdentity,
    head: TranscriptWordIdentity,
}

impl TranscriptSelection {
    pub(crate) fn single(word: &TimelineTranscriptWord) -> Self {
        let identity = TranscriptWordIdentity::from(word);
        Self {
            anchor: identity,
            head: identity,
        }
    }

    fn extend_to(self, word: &TimelineTranscriptWord) -> Self {
        Self {
            head: TranscriptWordIdentity::from(word),
            ..self
        }
    }

    pub(crate) fn indices(self, words: &[TimelineTranscriptWord]) -> Option<RangeInclusive<usize>> {
        let anchor = words
            .iter()
            .position(|word| TranscriptWordIdentity::from(word) == self.anchor)?;
        let head = words
            .iter()
            .position(|word| TranscriptWordIdentity::from(word) == self.head)?;
        Some(anchor.min(head)..=anchor.max(head))
    }
}

#[derive(Default)]
pub(crate) struct TranscriptCache {
    timeline: RefCell<Option<CachedTimelineTranscript>>,
    timeline_rows: RefCell<WrappedRows>,
    asset_rows: RefCell<Option<(Weak<AssetTranscript>, WrappedRows)>>,
}

struct CachedTimelineTranscript {
    document: Weak<Document>,
    revision: TimelineRevision,
    authority: Option<LegacyMediaIdentity>,
    statuses: Vec<TranscriptStatus>,
    projection: Arc<TimelineTranscript>,
}

pub(crate) struct TimelineTranscript {
    words: Vec<TimelineTranscriptWord>,
    filler_count: usize,
    pub(crate) cues: Result<Vec<CaptionCue>, String>,
}

// Progress changes leave the same mapped words and caption readiness.
fn same_projection_status(previous: &TranscriptStatus, current: &TranscriptStatus) -> bool {
    use TranscriptStatus::{AwaitingModel, Failed, NoSpeech, Ready};
    match (previous, current) {
        (Ready(left), Ready(right)) => Arc::ptr_eq(left, right),
        (Failed(left), Failed(right)) => left == right,
        (NoSpeech, NoSpeech) | (AwaitingModel { .. }, AwaitingModel { .. }) => true,
        (Ready(_) | NoSpeech | Failed(_) | AwaitingModel { .. }, _)
        | (_, Ready(_) | NoSpeech | Failed(_) | AwaitingModel { .. }) => false,
        _ => true,
    }
}

#[derive(Default)]
struct WrappedRows {
    layout: Option<RowLayout>,
    rows: Vec<Range<usize>>,
}

#[derive(PartialEq)]
struct RowLayout {
    width: f32,
    font: egui::FontId,
    padding: egui::Vec2,
    spacing: egui::Vec2,
    scale: f32,
}

impl WrappedRows {
    fn refresh<'a>(
        &mut self,
        ui: &egui::Ui,
        layout: RowLayout,
        words: impl Iterator<Item = &'a str>,
    ) {
        if self.layout.as_ref() == Some(&layout) {
            return;
        }
        self.rows.clear();
        let mut start = 0;
        let mut end = 0;
        let mut used = 0.0;
        for word in words {
            let width = ui
                .painter()
                .layout_no_wrap(word.to_owned(), layout.font.clone(), color::TEXT_PRIMARY)
                .size()
                .x
                + 2.0 * layout.padding.x;
            if end > start && used + layout.spacing.x + width > layout.width {
                self.rows.push(start..end);
                start = end;
                used = 0.0;
            }
            used = if end == start {
                width
            } else {
                used + layout.spacing.x + width
            };
            end += 1;
        }
        if start < end {
            self.rows.push(start..end);
        }
        self.layout = Some(layout);
    }
}

const TRANSCRIPT_PANE_HEIGHT: f32 = 130.0;

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn show_transcript_rows<'a>(
    ui: &mut egui::Ui,
    rows: &mut WrappedRows,
    words: impl Iterator<Item = &'a str>,
    padding: egui::Vec2,
    follow: Option<usize>,
    select_empty: bool,
    mut draw: impl FnMut(&mut egui::Ui, usize),
) -> bool {
    egui::ScrollArea::vertical()
        .max_height(TRANSCRIPT_PANE_HEIGHT)
        .show_viewport(ui, |ui, viewport| {
            let font = egui::TextStyle::Button.resolve(ui.style());
            let layout = RowLayout {
                width: ui.available_width(),
                font: font.clone(),
                padding,
                spacing: ui.spacing().item_spacing,
                scale: ui.ctx().pixels_per_point(),
            };
            let width = layout.width;
            let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font)) + 2.0 * padding.y;
            let stride = row_height + layout.spacing.y;
            rows.refresh(ui, layout, words);
            let origin = ui.cursor().min;
            let total_height =
                (rows.rows.len() as f32 * stride - ui.spacing().item_spacing.y).max(0.0);
            ui.set_min_height(if select_empty {
                total_height.max(TRANSCRIPT_PANE_HEIGHT)
            } else {
                total_height
            });
            let empty = select_empty
                && ui
                    .interact(
                        viewport.translate(origin.to_vec2()),
                        ui.id().with("timeline-transcript-empty"),
                        egui::Sense::click(),
                    )
                    .clicked();
            let first = (viewport.min.y / stride).floor() as usize;
            let end = ((viewport.max.y / stride).ceil() as usize)
                .saturating_add(1)
                .min(rows.rows.len());
            let row_rect = |row: usize| {
                egui::Rect::from_min_size(
                    origin + egui::vec2(0.0, row as f32 * stride),
                    egui::vec2(width, row_height),
                )
            };
            for row in first..end {
                let strip = egui::UiBuilder::new()
                    .id_salt(row)
                    .max_rect(row_rect(row))
                    .layout(egui::Layout::left_to_right(egui::Align::Center));
                ui.scope_builder(strip, |ui| {
                    for index in rows.rows[row].clone() {
                        draw(ui, index);
                    }
                });
            }
            if let Some(index) = follow {
                let row = rows.rows.partition_point(|range| range.end <= index);
                ui.scroll_to_rect(row_rect(row), Some(egui::Align::Center));
            }
            empty
        })
        .inner
}

impl KinewrightApp {
    pub(crate) fn timeline_transcript_projection(
        &self,
    ) -> (Arc<TimelineTranscript>, Vec<TranscriptStatus>) {
        let project = self.focused();
        let document = project.view();
        let authority = project.legacy_media().map(|grant| grant.identity());
        let analysis = project.analysis();
        let statuses = document
            .media_pool
            .iter()
            .map(|asset| analysis.transcript_status(asset))
            .collect::<Vec<_>>();
        let mut cached = project.transcript_cache.timeline.borrow_mut();
        let document_key = Arc::downgrade(document);
        if let Some(previous) = cached.as_ref()
            && previous.document.ptr_eq(&document_key)
            && previous.revision == project.revision
            && previous.authority == authority
            && previous
                .statuses
                .iter()
                .zip(&statuses)
                .all(|(previous, current)| same_projection_status(previous, current))
        {
            return (Arc::clone(&previous.projection), statuses);
        }
        let mapped = analysis.timeline_transcript(document, None);
        let cacheable = mapped.is_ok();
        let (words, mapping_error) = match mapped {
            Ok(words) => (dedup_linked_timeline_words(words), None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let cues = caption_readiness(document, &statuses).and_then(|()| {
            if let Some(error) = mapping_error {
                return Err(error);
            }
            let cues = kinewright_core::caption_cues(&words, document.fps);
            if cues.is_empty() {
                Err("The timeline transcript contains no captionable words".to_owned())
            } else {
                Ok(cues)
            }
        });
        let projection = Arc::new(TimelineTranscript {
            filler_count: words
                .iter()
                .filter(|word| is_filler_word(&word.text))
                .count(),
            words,
            cues,
        });
        *cached = cacheable.then(|| CachedTimelineTranscript {
            document: document_key,
            revision: project.revision,
            authority,
            statuses: statuses.clone(),
            projection: Arc::clone(&projection),
        });
        *project.transcript_cache.timeline_rows.borrow_mut() = WrappedRows::default();
        (projection, statuses)
    }

    pub(crate) fn transcript_panel(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Transcript")
            .default_open(true)
            .show(ui, |ui| {
                let previous_scope = self.transcript_scope;
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut self.transcript_scope,
                        TranscriptScope::Timeline,
                        "Timeline",
                    );
                    ui.selectable_value(
                        &mut self.transcript_scope,
                        TranscriptScope::Asset,
                        "Selected asset",
                    );
                });
                if self.transcript_scope != previous_scope {
                    self.focused_mut().transcript_selection = None;
                }
                match self.transcript_scope {
                    TranscriptScope::Asset => self.asset_transcript_ui(ui),
                    TranscriptScope::Timeline => self.timeline_transcript_ui(ui),
                }
            });
    }

    // Download byte counts become an approximate f32 progress bar in this immediate-mode panel.
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn asset_transcript_ui(&mut self, ui: &mut egui::Ui) {
        let Some(asset) = self.selected_transcript_asset().cloned() else {
            ui.label("Select or import an asset to see its transcript.");
            return;
        };
        ui.small(format!(
            "{} · source {}/{} fps",
            asset.name,
            asset.fps.numerator(),
            asset.fps.denominator()
        ));
        let status = self.focused().analysis().transcript_status(&asset);
        if let Some(model) = self.awaited_speech_model(std::slice::from_ref(&status)) {
            self.speech_model_offer(ui, model);
            return;
        }
        match status {
            TranscriptStatus::AwaitingModel { model_name, .. } => {
                ui.label(format!("{model_name} is not installed."));
            }
            TranscriptStatus::NotRequested => {
                self.focused().analysis().request_transcription(asset);
                ui.label("Transcription queued…");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            TranscriptStatus::Queued => Self::running_transcript_label(ui, "Queued…", None),
            TranscriptStatus::Hashing => {
                Self::running_transcript_label(ui, "Hashing media…", None);
            }
            TranscriptStatus::DownloadingModel {
                model_name,
                downloaded_bytes,
                total_bytes,
            } => {
                let progress = total_bytes
                    .filter(|total| *total > 0)
                    .map(|total| downloaded_bytes as f32 / total as f32);
                let label = total_bytes.map_or_else(
                    || {
                        format!(
                            "Downloading {}… {} MiB",
                            model_name,
                            downloaded_bytes / 1_048_576
                        )
                    },
                    |total| {
                        format!(
                            "Downloading {}… {} / {} MiB",
                            model_name,
                            downloaded_bytes / 1_048_576,
                            total / 1_048_576
                        )
                    },
                );
                Self::running_transcript_label(ui, &label, progress);
            }
            TranscriptStatus::Transcribing { progress_percent } => {
                Self::running_transcript_label(
                    ui,
                    &format!("Transcribing… {progress_percent}%"),
                    Some(f32::from(progress_percent) / 100.0),
                );
            }
            TranscriptStatus::NoSpeech => {
                ui.label("No speech found.");
            }
            TranscriptStatus::Cancelled => {
                ui.label("Transcription cancelled.");
                if ui.button("Retry").clicked() {
                    self.focused().analysis().request_transcription(asset);
                }
            }
            TranscriptStatus::Failed(error) => {
                ui.colored_label(
                    color::STATUS_DANGER,
                    format!("Transcription failed: {error}"),
                );
                if ui.button("Retry").clicked() {
                    self.focused().analysis().request_transcription(asset);
                }
            }
            TranscriptStatus::Ready(transcript) => {
                let mut clicked = None;
                {
                    let mut asset_rows = self.focused().transcript_cache.asset_rows.borrow_mut();
                    let key = Arc::downgrade(&transcript);
                    if !asset_rows
                        .as_ref()
                        .is_some_and(|(previous, _)| previous.ptr_eq(&key))
                    {
                        *asset_rows = Some((key, WrappedRows::default()));
                    }
                    let (_, rows) = asset_rows.as_mut().expect("asset transcript layout");
                    show_transcript_rows(
                        ui,
                        rows,
                        transcript.words.iter().map(|word| word.text.as_str()),
                        egui::vec2(ui.spacing().button_padding.x, 0.0),
                        None,
                        false,
                        |ui, index| {
                            let word = &transcript.words[index];
                            let tooltip = format!(
                                "source {}..{} frames",
                                word.source_start.0, word.source_end.0
                            );
                            if ui
                                .add(egui::Button::new(&word.text).small().truncate())
                                .on_hover_text(tooltip)
                                .clicked()
                            {
                                clicked = Some(word.source_start);
                            }
                        },
                    );
                }
                if let Some(source_start) = clicked {
                    let mapped = self
                        .focused()
                        .analysis()
                        .timeline_transcript(self.focused().view(), None)
                        .unwrap_or_default();
                    let selected_clip = self.focused().selected_clip;
                    let seek = mapped
                        .iter()
                        .filter(|word| {
                            word.asset == transcript.asset && word.source_start == source_start
                        })
                        .min_by_key(|word| {
                            (
                                word.clip != selected_clip.unwrap_or(word.clip),
                                word.project_start,
                            )
                        })
                        .map(|word| word.project_start);
                    if let Some(position) = seek {
                        self.seek_to(position);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn timeline_transcript_ui(&mut self, ui: &mut egui::Ui) {
        if self.focused().transcript_selection.is_some()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.focused_mut().transcript_selection = None;
        }
        let (projection, statuses) = self.timeline_transcript_projection();
        let words = &projection.words;
        let caption_cues = &projection.cues;
        let awaited_model = self.awaited_speech_model(&statuses);
        if words.is_empty() {
            self.focused_mut().transcript_selection = None;
            ui.horizontal(|ui| {
                add_captions_button(ui, caption_cues);
            });
            if let Some(model) = awaited_model {
                self.speech_model_offer(ui, model);
            } else if statuses.iter().any(TranscriptStatus::is_running) {
                ui.label("Transcribing…");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else if statuses
                .iter()
                .all(|status| matches!(status, TranscriptStatus::NoSpeech))
                && !statuses.is_empty()
            {
                ui.label("No speech found.");
            } else if self.focused().document.media_pool.is_empty() {
                ui.label("Add media to the timeline to see its transcript.");
            } else {
                for (asset, status) in self.focused().document.media_pool.iter().zip(statuses) {
                    if status == TranscriptStatus::NotRequested {
                        self.focused()
                            .analysis()
                            .request_transcription(asset.clone());
                    }
                }
                ui.label("Transcript is not ready yet.");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            return;
        }
        if let Some(model) = awaited_model {
            self.speech_model_offer(ui, model);
        }

        let mut selected = self
            .focused()
            .transcript_selection
            .and_then(|selection| selection.indices(words));
        if self.focused().transcript_selection.is_some() && selected.is_none() {
            self.focused_mut().transcript_selection = None;
        }

        let selection_summary = selected.as_ref().map(|range| {
            let selection_words = &words[*range.start()..=*range.end()];
            let start = selection_words
                .iter()
                .map(|word| word.project_start)
                .min()
                .expect("a transcript selection is non-empty");
            let end = selection_words
                .iter()
                .map(|word| word.project_end)
                .max()
                .expect("a transcript selection is non-empty");
            let count = range.end().saturating_sub(*range.start()).saturating_add(1);
            (count, start, end)
        });
        let filler_count = projection.filler_count;
        let mut cut_requested = false;
        let mut remove_fillers_requested = false;
        let mut add_captions_requested = false;
        ui.horizontal(|ui| {
            if let Some((count, start, end)) = selection_summary {
                let noun = if count == 1 { "word" } else { "words" };
                if icons::button(ui, Icon::Delete, &format!("Cut {count} {noun} (Del)")).clicked() {
                    cut_requested = true;
                }
                ui.label(
                    egui::RichText::new(format!("{count} {noun} selected"))
                        .color(color::TEXT_SECONDARY),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "{} – {}",
                        format_timecode(start, self.focused().view().fps),
                        format_timecode(end, self.focused().view().fps)
                    ))
                    .monospace()
                    .color(color::TEXT_MUTED),
                );
            }
            if filler_count > 0 {
                let label = filler_count_label(filler_count);
                ui.label(egui::RichText::new(&label).color(color::TEXT_MUTED));
                if icons::button(ui, Icon::Delete, &format!("Remove {label}"))
                    .on_hover_text(format!("Remove {label} in one edit"))
                    .clicked()
                {
                    remove_fillers_requested = true;
                }
            }
            add_captions_requested = add_captions_button(ui, caption_cues);
        });

        let panel_rect = egui::Rect::from_min_size(
            ui.cursor().min,
            egui::vec2(ui.available_width(), TRANSCRIPT_PANE_HEIGHT),
        );
        let position = self.focused().position;
        let follow = if self.playing && selected.is_none() && !ui.rect_contains_pointer(panel_rect)
        {
            let last_started = words.partition_point(|word| word.project_start <= position);
            words[..last_started]
                .iter()
                .rposition(|word| position < word.project_end)
        } else {
            None
        };
        let mut clicked_word = None;
        let empty_clicked = show_transcript_rows(
            ui,
            &mut self.focused().transcript_cache.timeline_rows.borrow_mut(),
            words.iter().map(|word| word.text.as_str()),
            egui::vec2(space::HALF, space::HALF),
            follow,
            true,
            |ui, index| {
                let word = &words[index];
                let is_selected = selected
                    .as_ref()
                    .is_some_and(|range| range.contains(&index));
                let is_playhead = position >= word.project_start && position < word.project_end;
                let response = transcript_word_button(
                    ui,
                    word,
                    is_selected,
                    is_playhead,
                    is_filler_word(&word.text),
                );
                if response.clicked() {
                    clicked_word = Some((index, ui.input(|input| input.modifiers.shift)));
                }
            },
        );

        if let Some((index, extend)) = clicked_word {
            let word = &words[index];
            self.seek_to(word.project_start);
            let selection = if extend {
                self.focused().transcript_selection.map_or_else(
                    || TranscriptSelection::single(word),
                    |selection| selection.extend_to(word),
                )
            } else {
                TranscriptSelection::single(word)
            };
            self.focused_mut().transcript_selection = Some(selection);
            selected = self
                .focused()
                .transcript_selection
                .and_then(|selection| selection.indices(words));
        } else if empty_clicked {
            self.focused_mut().transcript_selection = None;
            selected = None;
        }

        if cut_requested && selected.is_some() {
            self.cut_selected_transcript_words();
        }
        if remove_fillers_requested {
            self.remove_filler_words();
        }
        if add_captions_requested {
            self.add_captions();
        }
    }

    fn selected_transcript_asset(&self) -> Option<&MediaAsset> {
        self.focused()
            .selected_clip
            .and_then(|clip| self.focused().view().clip(clip))
            .and_then(|clip| self.focused().document.asset(clip.asset))
            .or_else(|| {
                self.focused()
                    .selected_asset
                    .and_then(|asset| self.focused().document.asset(asset))
            })
            .or_else(|| self.focused().document.media_pool.first())
    }

    /// Poll the selected asset's transcript status for failure transitions
    /// (N6/H11): the engine owns the store, so the frame poll is the only
    /// transition source — but the edge lives in
    /// [`Self::note_transcript_failure`], keyed per asset, not in render.
    pub(crate) fn poll_transcript_failure(&mut self) {
        let Some(asset) = self.selected_transcript_asset().cloned() else {
            return;
        };
        let status = self.focused().analysis().transcript_status(&asset);
        self.note_transcript_failure(asset.id, &status);
    }

    /// Note one transcript failure episode (N6/H11): the first poll that
    /// sees `(asset, error)` notes; repeats stay silent until the asset
    /// leaves `Failed`, which re-arms that asset only.
    pub(crate) fn note_transcript_failure(&mut self, asset_id: AssetId, status: &TranscriptStatus) {
        if let TranscriptStatus::Failed(error) = status {
            if self.transcript_noted.insert((asset_id, error.clone())) {
                let revision = self.focused().revision;
                if let Some(note) = transcript_panel_observation(error, asset_id, revision) {
                    self.note_observation(note);
                }
            }
            return;
        }
        self.transcript_noted
            .retain(|(noted, _)| *noted != asset_id);
    }

    fn running_transcript_label(ui: &mut egui::Ui, label: &str, progress: Option<f32>) {
        if let Some(progress) = progress {
            ui.add(egui::ProgressBar::new(progress.clamp(0.0, 1.0)).text(label));
        } else {
            ui.label(label);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}

fn add_captions_button(
    ui: &mut egui::Ui,
    cues: &Result<Vec<kinewright_core::CaptionCue>, String>,
) -> bool {
    let enabled = cues.is_ok();
    let disabled_reason = cues.as_ref().err().map_or("", String::as_str);
    ui.add_enabled_ui(enabled, |ui| icons::button(ui, Icon::Add, "Add captions"))
        .inner
        .on_disabled_hover_text(disabled_reason)
        .clicked()
}

fn transcript_word_button(
    ui: &mut egui::Ui,
    word: &TimelineTranscriptWord,
    selected: bool,
    playhead: bool,
    filler: bool,
) -> egui::Response {
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(space::HALF, space::HALF);
            ui.spacing_mut().interact_size = egui::Vec2::ZERO;
            let idle_fill = if selected {
                color::ACCENT_WASH
            } else {
                color::PANEL
            };
            let hover_fill = if selected {
                color::ACCENT_WASH
            } else {
                color::SURFACE
            };
            ui.style_mut().visuals.widgets.inactive.bg_fill = idle_fill;
            ui.style_mut().visuals.widgets.inactive.weak_bg_fill = idle_fill;
            ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
            ui.style_mut().visuals.widgets.active.bg_fill = idle_fill;
            ui.style_mut().visuals.widgets.active.weak_bg_fill = idle_fill;
            ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
            ui.style_mut().visuals.widgets.hovered.bg_fill = hover_fill;
            ui.style_mut().visuals.widgets.hovered.weak_bg_fill = hover_fill;
            ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
            let text = if playhead {
                egui::RichText::new(&word.text).color(color::ACCENT)
            } else if selected {
                egui::RichText::new(&word.text).color(color::TEXT_PRIMARY)
            } else if filler {
                egui::RichText::new(&word.text).color(color::TEXT_MUTED)
            } else {
                egui::RichText::new(&word.text)
            };
            ui.add(
                egui::Button::new(text)
                    .fill(idle_fill)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(radius::XS)
                    .truncate()
                    .min_size(egui::Vec2::ZERO),
            )
        })
        .inner;
    if filler && !selected && !playhead {
        let y = response.rect.bottom() - 1.0;
        let left = egui::pos2(response.rect.left() + space::HALF, y);
        let right = egui::pos2(response.rect.right() - space::HALF, y);
        ui.painter()
            .line_segment([left, right], egui::Stroke::new(1.0, color::BORDER_STRONG));
    }
    response.on_hover_text(format!(
        "project {}..{} frames · source {}..{} frames · clip {}",
        word.project_start.0, word.project_end.0, word.source_start.0, word.source_end.0, word.clip
    ))
}

fn filler_count_label(count: usize) -> String {
    let noun = if count == 1 { "filler" } else { "fillers" };
    format!("{count} {noun}")
}

#[cfg(test)]
mod tests {
    use kinewright_core::{AssetId, TrackId};

    use super::*;

    fn word(clip: u64, source_start: i64) -> TimelineTranscriptWord {
        TimelineTranscriptWord {
            text: format!("word-{source_start}"),
            speaker: None,
            asset: AssetId(clip),
            track: TrackId(1),
            clip: ClipId(clip),
            source_start: TimeCode(source_start),
            source_end: TimeCode(source_start + 5),
            project_start: TimeCode(source_start),
            project_end: TimeCode(source_start + 5),
        }
    }

    #[test]
    fn selection_anchor_and_head_resolve_by_clip_and_source_identity() {
        let original = [word(1, 10), word(1, 20)];
        let selection = TranscriptSelection::single(&original[0]).extend_to(&original[1]);
        let rerendered = [word(2, 0), original[0].clone(), original[1].clone()];

        assert_eq!(selection.indices(&rerendered), Some(1..=2));
    }

    #[test]
    fn filler_count_labels_use_singular_and_plural() {
        assert_eq!(filler_count_label(1), "1 filler");
        assert_eq!(filler_count_label(2), "2 fillers");
    }

    #[test]
    fn wrapped_transcript_draws_the_visible_rows_and_follows_an_offscreen_word() {
        let ctx = egui::Context::default();
        let text = vec!["longer-word"; 1000];
        let mut layout = WrappedRows::default();
        let mut frame = |follow| {
            let mut drawn = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 400.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                ui.style_mut().scroll_animation = egui::style::ScrollAnimation::none();
                show_transcript_rows(
                    ui,
                    &mut layout,
                    text.iter().copied(),
                    egui::vec2(space::HALF, space::HALF),
                    follow,
                    true,
                    |ui, index| {
                        drawn.push(index);
                        transcript_word_button(ui, &word(1, 0), false, false, false);
                    },
                );
            });
            drawn
        };
        let first = frame(Some(810));
        assert!(!first.is_empty() && first.len() < 100);
        assert_eq!(first[0], 0);
        // egui computes the viewport before applying the pending scroll target.
        let _ = frame(None);
        let scrolled = frame(None);
        assert!(scrolled.contains(&810));
        assert!(scrolled.len() < 100 && !scrolled.contains(&0));
    }
}

#[cfg(test)]
mod word_seek;
