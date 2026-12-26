//! Export with transparency: one clip as a folder of PNG files.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use eframe::egui;
use kinewright_core::{
    ClipId, Document, ExportCancellation, ExportProgress, ExportReport, IncidentObservation,
    IncidentSubject, IsolatedClip, IsolationError, IsolationNote, MediaError, TimelineRevision,
    TransparentExportReport, export_media_preflight, isolate_clip,
};
use kinewright_media::check_transparent_export_folder;

use crate::{
    app::KinewrightApp,
    export_ui::{ANOTHER_EXPORT, ExportJob, ExportOutcome, export_lut_preflight},
    inspector_ui::blend_label,
    media_workflow::format_bytes,
    mixer_ui::record_strip_rect,
    studio::clip_label,
    theme::{self, color, space},
};

/// The most clips a note names.
const NAMED: usize = 5;

/// The clip as one revision of the project has it.
struct Checked {
    revision: TimelineRevision,
    name: String,
    clip: Result<IsolatedClip, IsolationError>,
    notes: Vec<String>,
}

/// The window of one project, which keeps it while another one is in front.
pub(crate) struct TransparentExportDialog {
    clip: ClipId,
    folder: String,
    checked: Option<Checked>,
    result: Option<Result<TransparentExportReport, String>>,
}

/// The one export the editor runs at a time, as this window sees it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Running {
    Nothing,
    /// A movie, or an export of another project.
    Another,
    /// The one this window started, with its files done and in all.
    This(u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Stay,
    Close,
    Browse,
    Export,
    Cancel,
}

impl KinewrightApp {
    pub(crate) fn transparent_export_menu_item(&mut self, ui: &mut egui::Ui, clip: Option<ClipId>) {
        let item = ui.add_enabled(
            clip.is_some() && self.export_job.is_none(),
            egui::Button::new("Export with transparency\u{2026}"),
        );
        record_strip_rect("menu_transparent_export", item.rect);
        if item.clicked()
            && let Some(clip) = clip
        {
            self.open_transparent_export(clip);
            ui.close();
        }
    }

    fn open_transparent_export(&mut self, clip: ClipId) {
        let session = self.focused();
        let folder = session
            .project_path
            .as_deref()
            .and_then(Path::parent)
            .zip(session.view().clip(clip))
            .map(|(parent, found)| {
                let name = clip_label(&session.document, found);
                free_folder(&parent.join(name.replace(['/', '\0'], "-")))
            });
        self.focused_mut().transparent_export = Some(TransparentExportDialog {
            clip,
            folder: folder.map_or_else(String::new, |path| path.display().to_string()),
            checked: None,
            result: None,
        });
    }

    pub(crate) fn show_transparent_export(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.focused_mut().transparent_export.take() else {
            return;
        };
        let session = self.focused();
        let (document, revision) = (Arc::clone(&session.document), session.revision);
        let running = match &self.export_job {
            None => Running::Nothing,
            Some(job) if job.transparent && job.project == session.id => {
                Running::This(job.progress.completed_frames, job.progress.total_frames)
            }
            Some(_) => Running::Another,
        };
        let mut open = true;
        let mut action = Action::Stay;
        let mut window = egui::Window::new("Export with transparency").resizable(false);
        if !matches!(running, Running::This(..)) {
            window = window.open(&mut open);
        }
        window.show(ctx, |ui| {
            action = dialog.show(ui, &document, revision, running);
        });
        match action {
            Action::Browse => dialog.browse(),
            Action::Export => self.start_transparent_export(&mut dialog),
            Action::Cancel => {
                if let Some(job) = &self.export_job {
                    job.cancellation.cancel();
                }
            }
            Action::Stay | Action::Close => {}
        }
        if open && action != Action::Close {
            self.focused_mut().transparent_export = Some(dialog);
        }
    }

    fn start_transparent_export(&mut self, dialog: &mut TransparentExportDialog) {
        let Some(Ok(clip)) = dialog.checked.as_ref().map(|checked| &checked.clip) else {
            return;
        };
        if self.export_job.is_some() {
            return;
        }
        let session = self.focused();
        let folder = Path::new(dialog.folder.trim());
        let folder = match check_transparent_export_folder(folder, &session.document) {
            Ok(folder) => folder,
            Err(error) => {
                dialog.result = Some(Err(error));
                return;
            }
        };
        let (clip, output) = (clip.clone(), folder.clone());
        let (exporter, analysis) = (session.media().exporter, session.analysis());
        let (store, store_error) = (session.lut_store.clone(), session.lut_store_error.clone());
        let project = session.id;
        let cancellation = ExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        let (progress_tx, progress_rx) = crossbeam_channel::unbounded();
        let (result_tx, result_rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("kinewright-transparent-export".to_owned())
            .spawn(move || {
                let media = export_media_preflight(&clip.document, analysis.as_ref());
                let looks =
                    export_lut_preflight(&clip.document, store.as_ref(), store_error.as_deref());
                let result = if !media.export_ready() {
                    Err(MediaError::Backend(media.summary()))
                } else if !looks.export_ready() {
                    Err(MediaError::Backend(looks.summary()))
                } else {
                    exporter.export_transparent(&clip, &output, worker_cancellation, progress_tx)
                };
                let (result, transparent) = match result {
                    Ok(report) => (Ok(ExportReport::default()), Some(report)),
                    Err(error) => (Err(error), None),
                };
                let _ = result_tx.send(ExportOutcome {
                    path: output,
                    result,
                    verification: None,
                    audio_verification: None,
                    transparent,
                });
            });
        match spawned {
            Ok(worker) => {
                let progress = ExportProgress {
                    completed_frames: 0,
                    total_frames: 0,
                };
                self.status = format!("Exporting {}\u{2026}", folder.display());
                self.export_job = Some(ExportJob {
                    destination: folder,
                    project,
                    cancellation,
                    progress_rx,
                    result_rx,
                    progress,
                    worker: crate::joined_thread::JoinedThread::new(worker),
                    transparent: true,
                });
                dialog.result = None;
            }
            Err(error) => {
                dialog.result = Some(Err(format!("The export could not start: {error}")));
            }
        }
    }

    /// Take what a finished export left, for the window of its own project.
    pub(crate) fn finish_transparent_export(&mut self, project: u64, outcome: ExportOutcome) {
        let Some(index) = self.projects.iter().position(|open| open.id == project) else {
            return;
        };
        let result = match (outcome.result, outcome.transparent) {
            (Ok(_), Some(report)) => {
                self.status = format!(
                    "Exported {} to {}",
                    files_label(report.frames),
                    outcome.path.display()
                );
                Some(Ok(report))
            }
            (Err(MediaError::Cancelled), _) => {
                "Export cancelled".clone_into(&mut self.status);
                None
            }
            (Err(error), _) => {
                let said = error.to_string();
                self.status = format!("Could not export {}: {said}", outcome.path.display());
                // Incidents go to the project in front, which may be another.
                if index == self.focused_project {
                    let revision = self.focused().revision;
                    self.note_observation(IncidentObservation::from_media_error(
                        &error,
                        IncidentSubject::ExportJob,
                        revision,
                    ));
                }
                Some(Err(said))
            }
            (Ok(_), None) => None,
        };
        if let Some(dialog) = &mut self.projects[index].transparent_export {
            dialog.result = result;
        }
    }
}

impl TransparentExportDialog {
    fn browse(&mut self) {
        let mut chooser = rfd::FileDialog::new();
        let folder = PathBuf::from(self.folder.trim());
        if let Some(parent) = folder.parent().filter(|parent| parent.is_dir()) {
            chooser = chooser.set_directory(parent);
        }
        if let Some(name) = folder.file_name() {
            chooser = chooser.set_file_name(name.to_string_lossy());
        }
        if let Some(chosen) = chooser.save_file() {
            self.folder = chosen.display().to_string();
            self.result = None;
        }
    }

    fn check(
        &mut self,
        document: &Document,
        revision: TimelineRevision,
        running: Running,
    ) -> &Checked {
        let clip = self.clip;
        // The export goes on with the clip it was started with.
        if !matches!(running, Running::This(..)) {
            self.checked.take_if(|checked| checked.revision != revision);
        }
        self.checked.get_or_insert_with(|| {
            let found = document.every_clip().find(|found| found.id == clip);
            let isolated = isolate_clip(document, clip);
            let notes = isolated.as_ref().map_or_else(
                |_| Vec::new(),
                |isolated| {
                    let notes = isolated.notes.iter();
                    notes.map(|note| note_label(document, note)).collect()
                },
            );
            Checked {
                revision,
                name: found.map_or_else(String::new, |found| clip_label(document, found)),
                clip: isolated,
                notes,
            }
        })
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Document,
        revision: TimelineRevision,
        running: Running,
    ) -> Action {
        let own = matches!(running, Running::This(..));
        ui.set_width((ui.ctx().content_rect().width() - space::EIGHT).clamp(180.0, 420.0));
        let checked = self.check(document, revision, running);
        ui.strong(&checked.name);
        let ready = match &checked.clip {
            Ok(clip) => {
                let (width, height) = clip.document.resolution;
                let frames = clip.range.end.0 - clip.range.start.0;
                ui.label(format!(
                    "{}, {width} \u{d7} {height}, 16-bit",
                    files_label(frames.unsigned_abs())
                ));
                true
            }
            Err(error) => {
                ui.colored_label(color::STATUS_DANGER, refusal(error));
                false
            }
        };
        for note in &checked.notes {
            ui.colored_label(color::STATUS_WARNING, note);
        }
        ui.add_space(space::TWO);
        let mut action = Action::Stay;
        ui.add_enabled_ui(!own, |ui| {
            ui.horizontal(|ui| {
                theme::apply_input_visuals(ui);
                let label = ui.label("Folder");
                let browse = ui.button("Browse\u{2026}");
                record_strip_rect("transparent_export_browse", browse.rect);
                if browse.clicked() {
                    action = Action::Browse;
                }
                let field = ui
                    .add(egui::TextEdit::singleline(&mut self.folder).desired_width(f32::INFINITY))
                    .labelled_by(label.id);
                record_strip_rect("transparent_export_folder", field.rect);
                if field.changed() {
                    self.result = None;
                }
            });
        });
        self.show_result(ui, running);
        ui.horizontal(|ui| {
            if own {
                let cancel = ui.button("Cancel");
                record_strip_rect("transparent_export_cancel", cancel.rect);
                if cancel.clicked() {
                    action = Action::Cancel;
                }
                return;
            }
            let done = matches!(self.result, Some(Ok(_)));
            let named = !self.folder.trim().is_empty();
            let free = running == Running::Nothing;
            let export =
                ui.add_enabled(ready && named && free && !done, egui::Button::new("Export"));
            let export = if running == Running::Another {
                export.on_disabled_hover_text(ANOTHER_EXPORT)
            } else {
                export
            };
            record_strip_rect("transparent_export_start", export.rect);
            if export.clicked() {
                action = Action::Export;
            }
            let close = ui.button("Close");
            record_strip_rect("transparent_export_close", close.rect);
            if close.clicked() {
                action = Action::Close;
            }
        });
        action
    }

    fn show_result(&self, ui: &mut egui::Ui, running: Running) {
        if let Running::This(done, total) = running {
            #[allow(clippy::cast_precision_loss, reason = "a share of a bar")]
            let share = done as f32 / total.max(1) as f32;
            ui.add(egui::ProgressBar::new(share).text(format!("{done} / {total}")));
        }
        match &self.result {
            Some(Ok(report)) => {
                ui.colored_label(
                    color::STATUS_SUCCESS,
                    format!(
                        "Exported {}, {}",
                        files_label(report.frames),
                        format_bytes(report.bytes)
                    ),
                );
                for (count, what) in [
                    (report.empty_frames, "Empty frames"),
                    (report.clipped_frames, "Frames with clipped colours"),
                ] {
                    if count > 0 {
                        ui.colored_label(color::STATUS_WARNING, format!("{what}: {count}"));
                    }
                }
            }
            Some(Err(error)) => {
                ui.colored_label(color::STATUS_DANGER, error);
            }
            None => {}
        }
    }
}

fn files_label(frames: u64) -> String {
    let files = if frames == 1 { "file" } else { "files" };
    format!("{frames} PNG {files}")
}

/// `folder`, or the first numbered one after it that is not in use.
fn free_folder(folder: &Path) -> PathBuf {
    let numbered = (2..1_000).map(|number| {
        let mut name = folder.as_os_str().to_owned();
        name.push(format!(" {number}"));
        PathBuf::from(name)
    });
    (std::iter::once(folder.to_owned()).chain(numbered))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .unwrap_or_else(|| folder.to_owned())
}

fn refusal(error: &IsolationError) -> String {
    match error {
        IsolationError::NoSuchClip(_) => "This clip is no longer in the project.".to_owned(),
        IsolationError::NoPicture(_) => "This clip has no picture.".to_owned(),
        IsolationError::Adjustment(_) => "An adjustment has no picture of its own.".to_owned(),
        IsolationError::NeverShown(_) => "This clip is off for its whole length.".to_owned(),
        IsolationError::Project { error, .. } => error.to_string(),
    }
}

fn note_label(document: &Document, note: &IsolationNote) -> String {
    let names = |clips: &[ClipId], more: bool| {
        let mut names: Vec<_> = document
            .every_clip()
            .filter(|clip| clips.contains(&clip.id))
            .take(NAMED)
            .map(|clip| format!("{} {}", clip_label(document, clip), clip.id))
            .collect();
        if more || clips.len() > NAMED {
            names.push("\u{2026}".to_owned());
        }
        names.join(", ")
    };
    match note {
        IsolationNote::BlendModeLeftOut { blend_mode } => {
            format!("Blend mode not applied: {}", blend_label(*blend_mode))
        }
        IsolationNote::PushMovesClipOnly => "Push moves this clip only".to_owned(),
        IsolationNote::AdjustmentsLeftOut { clips, more } => {
            format!("Not applied: {}", names(clips, *more))
        }
        IsolationNote::ShapesOtherClips { clips, more } => {
            format!("Track matte for {}", names(clips, *more))
        }
    }
}

#[cfg(test)]
#[path = "transparent_export_ui_tests.rs"]
mod tests;
