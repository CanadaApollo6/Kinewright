//! GLBs live in the project store. Only a file picked in this session can be monitored.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{
    Command, CompositeId, Document, IncidentSubject, LabelIncident, LegacyMediaGrant,
    MAIN_TIMELINE, MediaError, ModelAsset, ModelAssetId, Operation, TimeCode, TimelineRevision,
};
use kinewright_media::ModelStore;

use crate::{
    app::KinewrightApp,
    mixer_ui::record_strip_rect,
    project::ProjectSession,
    selection::Selection,
    theme::{self, color, radius, space, type_size},
};

mod camera;
mod guides;
mod screen;

pub(super) fn missing_assignment(error: &kinewright_core::OpError) -> Option<String> {
    use kinewright_core::OpError;
    let (what, clip, key) = match error {
        OpError::ModelPartMissing { clip, part } => ("part", clip, part),
        OpError::ModelCameraMissing { clip, key } => ("camera", clip, key),
        _ => return None,
    };
    let name = key_label(key);
    Some(format!("Missing model {what} “{name}” on clip {clip}."))
}

fn key_label(key: &str) -> &str {
    key.split_once(['#', '@']).map_or(key, |(name, _)| name)
}

struct ModelView {
    session: u64,
    grant: LegacyMediaGrant,
    revision: TimelineRevision,
    view: Arc<Document>,
    selection: Selection,
    at: TimeCode,
    project: PathBuf,
}

impl ModelView {
    fn capture(session: &ProjectSession) -> Option<Self> {
        let (_, grant) = session.model_access().ok()?;
        Some(Self {
            session: session.id,
            grant,
            revision: session.revision,
            view: Arc::clone(session.view()),
            selection: session.selection.clips_only(),
            at: session.position,
            project: session.project_io_path()?,
        })
    }

    fn current(&self, session: &ProjectSession) -> bool {
        // The immutable open view also fixes the timeline, resolution and model digest.
        self.session == session.id
            && self.revision == session.revision
            && Arc::ptr_eq(&self.view, session.view())
            && self.selection == session.selection.clips_only()
            && self.at == session.position
            && session.project_io_path().as_ref() == Some(&self.project)
            && !session.history_pending()
            && self.grant.check().is_ok()
            && session
                .model_access()
                .is_ok_and(|(_, grant)| grant == self.grant)
    }
}

#[derive(Default)]
pub(crate) struct ModelWorkflow {
    pick: Option<screen::Pick>,
    cameras: Option<camera::Catalog>,
    matching: Option<guides::Match>,
    discovering: Option<camera::Worker>,
    picking: Option<screen::Worker>,
    queue: VecDeque<Import>,
    importing: Option<mpsc::Receiver<Result<ModelAsset, MediaError>>>,
    // Preserve permission across Undo and Redo without trusting a reused asset id.
    originals: BTreeMap<String, BTreeSet<PathBuf>>,
    checks: Checks,
}

struct Import {
    source: PathBuf,
    project: PathBuf,
    grant: LegacyMediaGrant,
    update: Option<(ModelAssetId, TimelineRevision)>,
}

#[derive(Default)]
struct Checks {
    imported: Option<ModelAsset>,
    status: BTreeMap<ModelAssetId, Status>,
    pending: Option<mpsc::Receiver<BTreeMap<ModelAssetId, Status>>>,
    next: Option<Instant>,
}

#[derive(Default, Clone)]
struct Status {
    missing: Option<String>,
    newer: bool,
    checked: Option<SourceStamp>,
}

#[derive(Clone, PartialEq, Eq)]
struct SourceStamp {
    device: u64,
    inode: u64,
    length: u64,
    changed: (i64, i64),
}

impl Status {
    fn check_original(&mut self, store: &ModelStore, asset: &ModelAsset) {
        let stamp = std::fs::symlink_metadata(&asset.source_path)
            .ok()
            .filter(|file| file.is_file() && file.ino() != 0 && file.ctime() != 0)
            .map(|file| SourceStamp {
                device: file.dev(),
                inode: file.ino(),
                length: file.len(),
                changed: (file.ctime(), file.ctime_nsec()),
            });
        if stamp.is_some() && self.checked == stamp {
            return;
        }
        if let Ok(newer) = store.source_changed(asset) {
            self.newer = newer;
            self.checked = stamp;
        } else {
            self.newer = false;
            self.checked = None;
        }
    }
}

impl Import {
    fn is_current(&self, session: &ProjectSession) -> bool {
        session
            .model_access()
            .is_ok_and(|(_, grant)| grant == self.grant)
            && session.project_io_path().as_ref() == Some(&self.project)
    }
}

impl ModelWorkflow {
    pub(super) fn clear_view(&mut self) {
        self.cancel_pick();
        self.cameras = None;
        self.matching = None;
    }

    pub(crate) fn cancel_pick(&mut self) {
        self.pick = None;
    }

    pub(super) fn is_importing(&self) -> bool {
        !self.queue.is_empty()
    }

    pub(crate) fn refresh(&mut self) {
        self.checks = Checks::default();
    }

    pub(super) fn catalog_changed(&mut self, assets: &[ModelAsset]) {
        let imported = self.checks.imported.take();
        self.refresh();
        if let Some(asset) = imported.filter(|asset| assets.contains(asset)) {
            self.checks.status.insert(asset.id, Status::default());
        }
    }

    fn available(&self, id: ModelAssetId) -> bool {
        self.checks
            .status
            .get(&id)
            .is_some_and(|card| card.missing.is_none())
    }

    fn authorized(&self, asset: &ModelAsset) -> bool {
        self.originals
            .get(&asset.sha256)
            .is_some_and(|paths| paths.contains(Path::new(&asset.source_path)))
    }
}

const UNAVAILABLE: &str = "Models are unavailable in this session.";

impl ProjectSession {
    pub(super) fn renew_model_imports(&mut self, previous: &LegacyMediaGrant) {
        let (Ok((_, current)), Some(path)) = (self.model_access(), self.project_io_path()) else {
            return;
        };
        if previous.check().is_ok() {
            for request in &mut self.models.queue {
                if request.project == path && &request.grant == previous {
                    request.grant = current.clone();
                }
            }
        }
    }

    fn model_access(&self) -> Result<(ModelStore, LegacyMediaGrant), String> {
        if self.ja1_read_only() || self.source_admission.refusal().is_some() {
            return Err(UNAVAILABLE.into());
        }
        if self.is_owned() {
            return Err("Studio does not support 3D models.".into());
        }
        let grant = self.legacy_media().ok_or(UNAVAILABLE)?;
        let store = self
            .lut_store
            .as_ref()
            .filter(|_| self.project_path.is_some())
            .ok_or_else(|| {
                self.lut_store_error
                    .clone()
                    .unwrap_or_else(|| "Save the project before importing a model.".into())
            })?;
        Ok((ModelStore::from_lut_store(store), grant))
    }
}

impl KinewrightApp {
    pub(super) fn rebind_saved_models(&mut self) {
        self.focused_mut().models.refresh();
        if self.focused().document.model_assets.is_empty() {
            return;
        }
        self.publish_models(self.focused_project);
        // Saving renews the grant. The running preview still holds the old one.
        let position = if self.playing {
            self.playback.position()
        } else {
            self.focused().position
        };
        self.focused()
            .media()
            .playback
            .set_document(std::sync::Arc::clone(self.focused().view()));
        if self.playing {
            self.play_program_from(position);
        } else {
            self.playback.seek(position);
            self.playback.request_frame(position);
        }
    }

    pub(super) fn publish_models(&self, index: usize) {
        let session = &self.projects[index];
        if let Ok((store, grant)) = session.model_access() {
            self.lut_publisher
                .set_model_store(&grant, &session.document.model_assets, &store);
        }
    }

    pub(crate) fn import_model(&mut self, source: PathBuf) {
        self.queue_model(source, None);
    }

    fn queue_model(&mut self, source: PathBuf, update: Option<ModelAssetId>) {
        let session = self.focused();
        let (_, grant) = match session.model_access() {
            Ok(access) => access,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let Some(project) = session.project_io_path() else {
            return;
        };
        let update = update.map(|id| (id, session.revision));
        self.focused_mut().models.queue.push_back(Import {
            source,
            project,
            grant,
            update,
        });
        self.start_next_model(self.focused_project);
    }

    // Decode one file per session at a time, in drop order. Allocate the next id only
    // after the preceding registration has reached the document on screen.
    fn start_next_model(&mut self, index: usize) {
        let session = &self.projects[index];
        let Some(request) = session.models.queue.front() else {
            return;
        };
        if session.models.importing.is_some() || session.media_placement_pending() {
            return;
        }
        if !request.is_current(session) {
            self.projects[index].models.queue.pop_front();
            self.status = UNAVAILABLE.into();
            return;
        }
        let id = match request.update {
            Some((id, _)) => id,
            None => match session.document.next_model_asset_id() {
                Ok(id) => id,
                Err(error) => {
                    self.projects[index].models.queue.pop_front();
                    self.status = error.to_string();
                    return;
                }
            },
        };
        let (tx, rx) = mpsc::channel();
        let source = request.source.clone();
        let project = request.project.clone();
        let analysis = session.analysis();
        self.status = format!("Importing {}…", source.display());
        match self.spawn_media_worker("kinewright-model-import", move || {
            let result = analysis.import_model(&project, &source, id);
            let _ = tx.send(result);
        }) {
            Ok(()) => self.projects[index].models.importing = Some(rx),
            Err(error) => {
                self.projects[index].models.queue.pop_front();
                self.status = error.to_string();
            }
        }
    }

    pub(super) fn poll_model_imports(&mut self, ctx: &egui::Context) {
        for index in 0..self.projects.len() {
            let session = &mut self.projects[index];
            if session.models.queue.is_empty() {
                continue;
            }
            let Some(rx) = &session.models.importing else {
                self.start_next_model(index);
                continue;
            };
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(MediaError::Backend("Model import stopped.".into()))
                }
                Ok(result) => result,
            };
            ctx.request_repaint();
            session.models.importing = None;
            let Some(request) = session.models.queue.pop_front() else {
                continue;
            };
            if !request.is_current(session) {
                self.status = UNAVAILABLE.into();
                continue;
            }
            match result {
                Ok(asset) => self.register_model(index, request, asset),
                Err(error) => self.note_label(
                    LabelIncident::Media,
                    IncidentSubject::Project,
                    format!("Could not import {}: {error}", request.source.display()),
                ),
            }
        }
    }

    fn register_model(&mut self, index: usize, request: Import, asset: ModelAsset) {
        if request.update.is_none() && self.focused_project == index {
            self.show_media_rail = true;
        }
        let project = &mut self.projects[index];
        project
            .models
            .originals
            .entry(asset.sha256.clone())
            .or_default()
            .insert(request.source);
        let imported = asset.clone();
        let command = if let Some((_, expected)) = request.update {
            Command::DoIfRevision {
                expected,
                operation: Operation::UpdateModelAsset { asset },
                token: None,
            }
        } else {
            if project
                .document
                .model_assets
                .iter()
                .any(|a| a.sha256 == asset.sha256)
            {
                project.models.refresh();
                self.publish_models(index);
                self.status = format!("{} is already in the media bin.", asset.title);
                return;
            }
            Command::Do(Operation::AddModelAsset { asset })
        };
        if let Err(error) = project.send_manual_to(MAIN_TIMELINE, command, None) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Project,
                "Core stopped while importing a model",
            );
        } else {
            project.models.checks.imported = Some(imported);
        }
    }
}

impl KinewrightApp {
    fn check_models(&mut self, ctx: &egui::Context, store: ModelStore, grant: LegacyMediaGrant) {
        let session = self.focused_mut();
        let models = &mut session.models;
        // A mixed drop publishes one catalog entry per import. Verify the batch once.
        if models.is_importing() {
            return;
        }
        if let Some(pending) = &models.checks.pending {
            match pending.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => models.refresh(),
                Ok(status) => {
                    models.checks.status = status;
                    models.checks.pending = None;
                    models.checks.next = Some(Instant::now() + Duration::from_secs(2));
                }
            }
        }
        if let Some(next) = models.checks.next {
            if !session
                .document
                .model_assets
                .iter()
                .any(|asset| models.authorized(asset))
            {
                return;
            }
            if let Some(delay) = next.checked_duration_since(Instant::now()) {
                ctx.request_repaint_after(delay);
                return;
            }
        }
        let assets = session
            .document
            .model_assets
            .iter()
            .map(|asset| (asset.clone(), models.authorized(asset)))
            .collect::<Vec<_>>();
        let mut status = models.checks.status.clone();
        let (tx, rx) = mpsc::channel();
        let context = ctx.clone();
        match self.spawn_media_worker("kinewright-model-check", move || {
            for (asset, authorized) in assets {
                let Ok(_work) = grant.begin() else { return };
                let card = status.entry(asset.id).or_insert_with(|| Status {
                    missing: store.verify(&asset).err().map(|error| error.to_string()),
                    ..Status::default()
                });
                if authorized && grant.check().is_ok() {
                    card.check_original(&store, &asset);
                }
            }
            let _ = tx.send(status);
            context.request_repaint();
        }) {
            Ok(()) => self.focused_mut().models.checks.pending = Some(rx),
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(crate) fn model_cards(&mut self, ui: &mut egui::Ui) {
        if self.focused().document.model_assets.is_empty() {
            return;
        }
        let access = self.focused().model_access();
        let unavailable = match access {
            Ok((store, grant)) => {
                self.check_models(ui.ctx(), store, grant);
                None
            }
            Err(error) => Some(error),
        };
        let session = self.focused();
        let mut update = None;
        for asset in &session.document.model_assets {
            let status = session.models.checks.status.get(&asset.id);
            let missing = status.and_then(|s| s.missing.as_deref());
            let mut update_top = None;
            let frame = theme::card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new(&asset.title).font(theme::semibold(type_size::BODY)));
                let unit = if asset.triangles == 1 {
                    "triangle"
                } else {
                    "triangles"
                };
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!("GLB · {} {unit}", asset.triangles),
                );
                if let Some(animation) = &asset.animation {
                    ui.label(animation);
                }
                for extension in &asset.ignored_extensions {
                    ui.colored_label(color::TEXT_MUTED, format!("Ignored · {extension}"));
                }
                if let Some(reason) = &unavailable {
                    ui.colored_label(color::STATUS_DANGER, reason);
                } else {
                    if let Some(reason) = missing {
                        ui.colored_label(color::STATUS_DANGER, "Missing model")
                            .on_hover_text(reason);
                    }
                    if status.is_some_and(|s| s.newer) && session.models.authorized(asset) {
                        update_top = Some(ui.cursor().top());
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Newer file found");
                            let button = ui.small_button("Update");
                            record_strip_rect("Update", button.rect);
                            if button.clicked() {
                                update = Some((PathBuf::from(&asset.source_path), asset.id));
                            }
                        });
                    }
                }
            });
            let mut rect = frame.response.rect;
            theme::paint_raised_lighting(ui.painter(), rect, radius::px(radius::MD));
            if let Some(top) = update_top {
                rect.set_bottom(top);
            }
            record_strip_rect("model_card", rect);
            if unavailable.is_none() && session.models.available(asset.id) {
                let card = ui.interact(
                    rect,
                    ui.make_persistent_id(("model-card", session.id, asset.id)),
                    egui::Sense::drag(),
                );
                card.dnd_set_drag_payload(ModelDrag {
                    session: session.id,
                    timeline: session.open_timeline(),
                    revision: session.revision,
                    asset: asset.id,
                });
            }
            ui.add_space(space::ONE);
        }
        if let Some((source, id)) = update {
            self.queue_model(source, Some(id));
        }
    }
}

struct ModelDrag {
    session: u64,
    timeline: CompositeId,
    revision: TimelineRevision,
    asset: ModelAssetId,
}

impl KinewrightApp {
    pub(crate) fn model_drop(&mut self, ui: &egui::Ui, canvas: egui::Rect, pixels_per_frame: f32) {
        record_strip_rect("timeline_canvas", canvas);
        if !ui.rect_contains_pointer(canvas)
            || !egui::DragAndDrop::has_payload_of_type::<ModelDrag>(ui.ctx())
        {
            return;
        }
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let session = self.focused();
        let frame = crate::shapes_ui::whole((pointer.x - canvas.left()) / pixels_per_frame);
        let at = TimeCode(frame.max(0));
        ui.painter().vline(
            pointer.x,
            canvas.y_range(),
            egui::Stroke::new(2.0, color::ACCENT),
        );
        if !ui.input(|i| i.pointer.any_released()) {
            return;
        }
        let Some(drag) = egui::DragAndDrop::take_payload::<ModelDrag>(ui.ctx()) else {
            return;
        };
        if session.id != drag.session
            || session.open_timeline() != drag.timeline
            || session.revision != drag.revision
            || session.model_access().is_err()
        {
            self.status = "The project changed. Drag the model again.".into();
            return;
        }
        if !session.models.available(drag.asset) {
            self.status = "Model unavailable.".into();
            return;
        }
        let plan = crate::shapes_ui::add_layer(session.view(), at, |track, duration| {
            Operation::AddModelClip {
                model_asset: drag.asset,
                track,
                timeline_start: at,
                duration,
                effects: Vec::new(),
            }
        });
        let playhead = session.position;
        if self.send_paste(plan.map_err(Into::into), Some((playhead, at))) {
            self.focused_mut().shapes.stop();
            self.close_viewer_tool();
            self.status = "Adding model…".into();
        }
    }
}

#[cfg(test)]
mod camera_tests;
#[cfg(test)]
mod guide_tests;
#[cfg(test)]
mod screen_tests;
#[cfg(test)]
mod tests;
