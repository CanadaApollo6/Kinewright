use std::sync::mpsc;

use eframe::egui;
use kinewright_core::{
    Clip, Command, IncidentSubject, LabelIncident, MAIN_TIMELINE, MediaError, ModelAsset,
    ModelCamera, Operation,
};

use super::{ModelView, key_label};
use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
};

pub(super) struct Catalog {
    target: ModelView,
    state: Discovery,
}

enum Discovery {
    Loading,
    Ready(Vec<String>),
    Failed,
}

pub(super) type Worker = mpsc::Receiver<Result<Vec<String>, MediaError>>;

fn camera_name(key: &str, keys: &[String]) -> String {
    let label = key_label(key);
    let mut same = keys
        .iter()
        .filter(|candidate| key_label(candidate) == label);
    if same.clone().nth(1).is_some() || matches!(label, "Fitted" | "Matched") {
        let index = same.position(|candidate| candidate == key).unwrap_or(0) + 1;
        format!("{label} · {index}")
    } else {
        label.into()
    }
}

enum Choice {
    Set(Option<ModelCamera>),
    Inspect,
    Match,
}

fn options(
    ui: &mut egui::Ui,
    current: Option<&ModelCamera>,
    keys: Option<&[String]>,
    catalog: Option<&Catalog>,
) -> Option<Choice> {
    let reset = ui.selectable_label(current.is_none(), "Fitted");
    record_strip_rect("model_camera_fitted", reset.rect);
    if reset.clicked() && current.is_some() {
        return Some(Choice::Set(None));
    }
    if matches!(current, Some(ModelCamera::Matched(_))) {
        let _ = ui.selectable_label(true, "Matched");
    }
    if let Some(keys) = keys {
        for (i, key) in keys.iter().enumerate() {
            let active = matches!(current, Some(ModelCamera::File { key: held }) if key == held);
            let item = ui.selectable_label(active, camera_name(key, keys));
            record_keyed_rect("model_camera_file", u64::try_from(i).unwrap(), item.rect);
            if item.clicked() && !active {
                return Some(Choice::Set(Some(ModelCamera::File { key: key.clone() })));
            }
        }
    } else if matches!(catalog.map(|list| &list.state), Some(Discovery::Failed)) {
        return ui.button("Retry").clicked().then_some(Choice::Inspect);
    } else {
        ui.spinner();
        return catalog.is_none().then_some(Choice::Inspect);
    }
    None
}

impl KinewrightApp {
    fn discover_model_cameras(&mut self, ctx: &egui::Context, asset: ModelAsset) {
        let session = self.focused();
        if session.models.discovering.is_some() {
            return;
        }
        let Some(target) = ModelView::capture(session) else {
            return;
        };
        let analysis = session.analysis();
        let path = target.project.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let state = match self.spawn_media_worker("kinewright-model-cameras", move || {
            let _ = tx.send(analysis.model_cameras(&path, &asset));
            ctx.request_repaint();
        }) {
            Ok(()) => {
                self.focused_mut().models.discovering = Some(rx);
                Discovery::Loading
            }
            Err(error) => {
                self.status = error.to_string();
                Discovery::Failed
            }
        };
        self.focused_mut().models.cameras = Some(Catalog { target, state });
    }

    pub(in crate::app) fn poll_model_cameras(&mut self, ctx: &egui::Context) {
        let session = self.focused_mut();
        if session
            .models
            .cameras
            .as_ref()
            .is_some_and(|list| !list.target.current(session))
        {
            session.models.cameras = None;
        }
        let Some(rx) = &session.models.discovering else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(MediaError::Backend("Camera search stopped.".into()))
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                return;
            }
        };
        session.models.discovering = None;
        let Some(list) = &mut session.models.cameras else {
            return;
        };
        match result {
            Ok(keys) => list.state = Discovery::Ready(keys),
            Err(error) => {
                list.state = Discovery::Failed;
                let subject = session
                    .selection
                    .main()
                    .map_or(IncidentSubject::Project, IncidentSubject::Clip);
                self.note_label(LabelIncident::Media, subject, error.to_string());
            }
        }
        ctx.request_repaint();
    }

    pub(crate) fn model_camera_controls(&mut self, ui: &mut egui::Ui, clip: &Clip) {
        let session = self.focused();
        let Some(asset) = clip
            .content
            .model_asset()
            .and_then(|id| session.view().model_asset(id))
        else {
            return;
        };
        let catalog = session
            .models
            .cameras
            .as_ref()
            .filter(|list| list.target.current(session));
        let keys = asset.cameras.as_deref().or_else(|| match &catalog?.state {
            Discovery::Ready(keys) => Some(keys),
            _ => None,
        });
        let current = clip.content.model_camera();
        let selected = match current {
            None => "Fitted".into(),
            Some(ModelCamera::Matched(_)) => "Matched".into(),
            Some(ModelCamera::File { key }) => camera_name(key, keys.unwrap_or_default()),
        };
        let allowed = !session.history_pending() && session.model_access().is_ok();
        let choice = ui
            .add_enabled_ui(allowed, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Camera");
                    let id = ("model-camera", session.id, clip.id, session.revision.0);
                    let combo = egui::ComboBox::from_id_salt(id)
                        .selected_text(selected)
                        .show_ui(ui, |ui| options(ui, current, keys, catalog));
                    record_strip_rect("model_camera", combo.response.rect);
                    let button = ui.add_enabled(
                        self.can_match_camera(),
                        egui::Button::new("Match perspective").small(),
                    );
                    record_strip_rect("model_match", button.rect);
                    if button.clicked() {
                        Some(Choice::Match)
                    } else {
                        combo.inner.flatten()
                    }
                })
                .inner
            })
            .inner;
        match choice {
            Some(Choice::Match) => self.start_camera_match(clip.id),
            Some(Choice::Set(camera)) => self.set_model_camera(clip, camera),
            Some(Choice::Inspect) if allowed => {
                let asset = asset.clone();
                self.hold_the_picture();
                self.discover_model_cameras(ui.ctx(), asset);
            }
            _ => {}
        }
    }

    pub(super) fn set_model_camera(&mut self, clip: &Clip, camera: Option<ModelCamera>) {
        let session = self.focused_mut();
        if session.model_access().is_err()
            || session.history_pending()
            || session.selection.main() != Some(clip.id)
        {
            return;
        }
        let mut operations = Vec::new();
        if let Some(ModelCamera::File { key }) = &camera {
            let Some(asset) = clip
                .content
                .model_asset()
                .and_then(|id| session.view().model_asset(id))
            else {
                return;
            };
            if asset.cameras.is_none() {
                let Some(Catalog {
                    state: Discovery::Ready(keys),
                    ..
                }) = session
                    .models
                    .cameras
                    .as_ref()
                    .filter(|list| list.target.current(session))
                else {
                    return;
                };
                if !keys.contains(key) {
                    return;
                }
                let mut asset = asset.clone();
                asset.cameras = Some(keys.clone());
                operations.push(Operation::UpdateModelAsset { asset });
            }
        }
        operations.push(
            Operation::SetModelCamera {
                clip: clip.id,
                camera,
            }
            .inside(session.open_timeline()),
        );
        let command = Command::DoBatchIfRevision {
            expected: session.revision,
            operations,
        };
        session.models.clear_view();
        if let Err(error) = session.send_manual_to(MAIN_TIMELINE, command, None) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Clip(clip.id),
                "Core stopped while changing the model camera",
            );
        }
    }
}
