use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Weak, mpsc::TryRecvError},
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{
    Analysis, AssetId, BlenderScene, BlenderSceneId, Command, LegacyMediaIdentity, MAIN_TIMELINE,
    Operation,
};
use kinewright_project::blender::{self, Installation, Progress, RenderSettings};

use crate::{app::KinewrightApp, project::ProjectSession};

mod ui;
mod worker;

use ui::{Panel, Scripts};
use worker::{Access, Action, Output, Render, Request, STALE, Setup, Start, Worker};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Workflow {
    pending: Option<Pending>,
    panel: Option<Panel>,
    choices: BTreeMap<(BlenderSceneId, String), RenderSettings>,
    error: Option<String>,
    sources: Sources,
    owners: Vec<Weak<dyn Analysis>>,
    #[cfg(test)]
    responder: Option<tests::Responder>,
    #[cfg(test)]
    refuse_spawn: bool,
    #[cfg(test)]
    active_job: Option<(LegacyMediaIdentity, Progress)>,
}

struct Pending {
    request: Request,
    stage: Stage,
}

enum Stage {
    Working(Worker<Result<Output, String>>),
    Setup(Result<Installation, String>),
    Scripts(Scripts),
    Publishing(Publication),
}

impl Stage {
    fn waiting_for_user(&self) -> bool {
        matches!(self, Self::Setup(_) | Self::Scripts(_))
    }
}

enum Publication {
    Scene(Box<Panel>),
    Asset(AssetId, PathBuf),
}

type SourceResult = (blender::SourceChecks, Vec<BlenderScene>);

#[derive(Default)]
struct Sources {
    checking: Option<(Access, Worker<SourceResult>)>,
    checks: blender::SourceChecks,
    next: Option<Instant>,
    newer: Vec<BlenderScene>,
}

impl Sources {
    fn defer(&mut self, ctx: &egui::Context) {
        let delay = Duration::from_secs(5);
        self.next = Some(Instant::now() + delay);
        ctx.request_repaint_after(delay);
    }
}

impl Workflow {
    pub(crate) fn leave_project(&mut self) {
        if self.pending.take().is_some() {
            self.error = Some(STALE.into());
        }
        self.panel = None;
        self.sources = Sources::default();
    }
}

impl ProjectSession {
    pub(super) fn renew_blender(&mut self, previous: &kinewright_core::LegacyMediaGrant) {
        let current = Access::capture(self);
        if let Some(pending) = &mut self.blender.pending {
            let access = &mut pending.request.access;
            if &access.grant == previous
                && previous.check().is_ok()
                && let Ok(current) = current
                && current.project == access.project
            {
                *access = current;
            } else {
                self.blender.leave_project();
            }
        }
    }

    // Workers and retiring servers can outlive the grant change on Save As.
    pub(crate) fn branch_media(&mut self) -> crate::media_access::MediaPorts {
        let ports = self.media();
        self.blender.owners.retain(|port| port.strong_count() != 0);
        self.blender.owners.push(Arc::downgrade(&ports.analysis));
        ports
    }

    pub(super) fn blender_busy(&self) -> bool {
        self.blender.pending.is_some() || self.blender_progress().is_some()
    }

    fn take_blender_setup(&self) -> Option<Request> {
        if self.blender_busy() {
            return None;
        }
        let mut setup = None;
        for thread in &self.threads {
            if let Some(broker) = &thread.confirmations
                && let Some((project, scripts)) = broker.take_blender_setup()
                && let Ok(access) = Access::capture(self)
                && access.project == project
                && self.studio.mode == crate::studio::Mode::Editor
                && (scripts || setup.is_none())
            {
                let need = if scripts {
                    Setup::Scripts
                } else {
                    Setup::Installation
                };
                setup = Some(Request {
                    access,
                    action: Action::Setup(need),
                });
            }
        }
        setup
    }

    fn blender_progress(&self) -> Option<(LegacyMediaIdentity, Progress)> {
        if self.project_path.is_none() || self.ja1_read_only() || self.is_owned() {
            return None;
        }
        let grant = self.legacy_media()?;
        std::iter::once(grant.identity())
            .chain(
                self.blender
                    .owners
                    .iter()
                    .filter_map(Weak::upgrade)
                    .filter_map(|port| port.visual_cache_identity()),
            )
            .find_map(|id| {
                #[cfg(test)]
                if let Some(active) = self.blender.active_job.filter(|(owner, _)| *owner == id) {
                    return Some(active);
                }
                blender::active_job(id).map(|progress| (id, progress))
            })
    }

    pub(crate) fn stop_blender(&mut self) {
        if let Some((id, progress)) = self.blender_progress() {
            let _ = blender::cancel_job(id, progress.id);
        }
        self.blender.pending = None;
        self.blender.sources = Sources::default();
    }

    fn publish_blender(
        &mut self,
        operation: Operation,
        publication: Publication,
    ) -> Result<Stage, String> {
        let command = Command::DoIfRevision {
            expected: self.revision,
            operation,
            token: None,
        };
        self.send_manual_to(MAIN_TIMELINE, command, None)
            .map_err(|e| e.to_string())?;
        Ok(Stage::Publishing(publication))
    }

    fn accept_blender(
        &mut self,
        ctx: &egui::Context,
        request: &Request,
        output: Output,
    ) -> Result<Option<Stage>, String> {
        match output {
            Output::Setup(choice) => return Ok(Some(Stage::Setup(choice))),
            Output::Configured(decision) => {
                let scripts = match (&request.action, decision) {
                    (Action::Setup(Setup::Manual), Some(true)) => Scripts::Allowed,
                    (Action::Setup(Setup::Manual), Some(false)) => Scripts::Off,
                    (Action::Setup(Setup::Manual | Setup::Scripts), None) => Scripts::Ask,
                    _ => return Ok(None),
                };
                return Ok(Some(Stage::Scripts(scripts)));
            }
            Output::Scene(scene, info, allowed) => {
                let previous = request.action.scene();
                let choice = previous
                    .and_then(|old| self.blender.choices.get(&(old.id, old.sha256.clone())));
                let scripts = match allowed {
                    Some(true) => Scripts::Allowed,
                    None if info.scripts || info.blocked => Scripts::Ask,
                    _ => Scripts::Off,
                };
                let panel = Panel::new(scene.clone(), info, choice, scripts)?;
                if matches!(request.action, Action::Inspect(_)) {
                    self.blender.panel = Some(panel);
                } else {
                    let operation = Operation::SetBlenderScene {
                        scene,
                        previous_sha256: previous.map(|old| old.sha256.clone()),
                    };
                    return self
                        .publish_blender(operation, Publication::Scene(Box::new(panel)))
                        .map(Some);
                }
            }
            Output::Scripts(allow) => {
                if let Some(panel) = &mut self.blender.panel {
                    panel.scripts = if allow {
                        panel.blocked = false;
                        Scripts::Allowed
                    } else {
                        Scripts::Off
                    };
                    panel.preview = None;
                    panel.cached = false;
                }
            }
            Output::Preview(image, blocked) => {
                if let Some(panel) = &mut self.blender.panel {
                    panel.cached = false;
                    panel.preview = Some(ctx.load_texture(
                        "Blender test frame",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                    panel.blocked = blocked;
                }
            }
            Output::Asset(mut asset, cached, blocked) => {
                if let Some(panel) = &mut self.blender.panel {
                    panel.blocked = blocked;
                    panel.cached = cached;
                }
                if cached
                    && self
                        .document
                        .media_pool
                        .iter()
                        .any(|a| a.path == asset.path)
                {
                    return Ok(None);
                }
                if asset.id.0 == 0
                    || self.document.asset(asset.id).is_some()
                    || self.pending_timeline_adds.contains(&asset.id)
                {
                    let last = self
                        .document
                        .media_pool
                        .iter()
                        .map(|a| a.id.0)
                        .chain(self.pending_timeline_adds.iter().map(|id| id.0))
                        .max()
                        .unwrap_or(0);
                    asset.id = AssetId(last.checked_add(1).ok_or("No more media IDs available.")?);
                }
                let publication = Publication::Asset(asset.id, asset.path.clone());
                return self
                    .publish_blender(Operation::AddAsset { asset: *asset }, publication)
                    .map(Some);
            }
        }
        Ok(None)
    }

    fn poll_blender_work(&mut self, ctx: &egui::Context) -> Result<(), String> {
        let Some(mut pending) = self.blender.pending.take() else {
            return Ok(());
        };
        // A dropped video advances the revision twice, for the asset and its placement.
        if self.media_placement_pending() {
            self.blender.pending = Some(pending);
            return Ok(());
        }
        if let Stage::Publishing(publication) = pending.stage {
            if !pending.request.access.current(self) {
                return Err(STALE.into());
            }
            match publication {
                Publication::Scene(panel)
                    if self.document.blender_scenes.contains(&panel.scene) =>
                {
                    self.blender.panel = Some(*panel);
                    self.blender.sources = Sources::default();
                }
                Publication::Asset(id, ref path)
                    if self
                        .document
                        .asset(id)
                        .is_some_and(|asset| asset.path == *path) => {}
                _ => return Err(STALE.into()),
            }
            return Ok(());
        }
        if !pending.request.current(self) {
            return Err(STALE.into());
        }
        if let Stage::Working(worker) = &pending.stage {
            worker.grant.check().map_err(|_| STALE)?;
            match worker.rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                _ if worker.cancelled() => return Err("Blender cancelled.".into()),
                Err(TryRecvError::Disconnected) => return Err("Blender stopped.".into()),
                Ok(result) => {
                    let Some(next) = self.accept_blender(ctx, &pending.request, result?)? else {
                        return Ok(());
                    };
                    pending.stage = next;
                }
            }
        }
        self.blender.pending = Some(pending);
        Ok(())
    }
}

impl KinewrightApp {
    pub(crate) fn import_blender(&mut self, path: PathBuf) {
        let scenes = &self.focused().document.blender_scenes;
        let Some(id) = (1..=BlenderScene::ID_MAX)
            .map(BlenderSceneId)
            .find(|id| !scenes.iter().any(|scene| scene.id == *id))
            .filter(|_| scenes.len() < BlenderScene::PROJECT_LIMIT)
        else {
            self.status = "Too many Blender scenes.".into();
            return;
        };
        self.start_blender(Action::Import(path, id));
    }

    fn start_blender(&mut self, action: Action) {
        let session = self.focused();
        let access = match Access::capture(session) {
            Ok(access) => access,
            Err(reason) => {
                self.status = reason;
                return;
            }
        };
        if session.blender_busy() {
            self.status = "Another Blender job is running.".into();
            return;
        }
        self.launch_blender(Request { access, action }, Start::Discover(None));
    }

    fn launch_blender(&mut self, request: Request, start: Start) {
        let session = self.focused_mut();
        if !request.current(session) {
            self.status = STALE.into();
            return;
        }
        let work = request.clone();
        let analysis = session.branch_media().analysis;
        #[cfg(test)]
        let responder = session.blender.responder.clone();
        let result = self.blender_worker(request.access.clone(), move |cancelled| {
            #[cfg(test)]
            if let Some(respond) = responder {
                return respond(&work, start, cancelled);
            }
            work.execute(start, analysis.as_ref(), cancelled)
        });
        let workflow = &mut self.focused_mut().blender;
        workflow.error = None;
        match result {
            Ok(worker) => {
                workflow.pending = Some(Pending {
                    request,
                    stage: Stage::Working(worker),
                });
            }
            Err(error) => workflow.error = Some(error),
        }
    }

    pub(super) fn poll_blender(&mut self, ctx: &egui::Context) {
        let session = self.focused_mut();
        if session.blender.panel.as_ref().is_some_and(|panel| {
            !session.document.blender_scenes.contains(&panel.scene)
                || Access::capture(session).is_err()
        }) {
            session.blender.panel = None;
        }
        if session.blender.pending.is_some() {
            if let Err(error) = session.poll_blender_work(ctx) {
                session.blender.error = Some(error);
            }
            if !session
                .blender
                .pending
                .as_ref()
                .is_some_and(|p| p.stage.waiting_for_user())
            {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
            if session.blender.panel.is_some() && session.blender.pending.is_none() {
                self.show_media_rail = true;
            }
        } else if let Some(request) = session.take_blender_setup() {
            self.launch_blender(request, Start::Discover(None));
            ctx.request_repaint();
        }
    }

    fn check_blender_sources(&mut self, ctx: &egui::Context, access: Access) {
        let session = self.focused_mut();
        let sources = &mut session.blender.sources;
        if let Some((owner, worker)) = &sources.checking {
            match worker.rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(250));
                    return;
                }
                Ok((checks, newer))
                    if owner.project == access.project && owner.grant == access.grant =>
                {
                    sources.checks = checks;
                    sources.newer = newer;
                }
                _ => sources.newer.clear(),
            }
            sources.checking = None;
            sources.defer(ctx);
            return;
        }
        if let Some(delay) = sources
            .next
            .and_then(|next| next.checked_duration_since(Instant::now()))
        {
            ctx.request_repaint_after(delay);
            return;
        }
        let mut checks = std::mem::take(&mut sources.checks);
        let scenes = session.document.blender_scenes.clone();
        let project = access.project.clone();
        match self.blender_worker(access.clone(), move |cancelled| {
            let newer = scenes
                .into_iter()
                .filter(|scene| checks.changed(&project, scene, cancelled))
                .collect();
            (checks, newer)
        }) {
            Ok(worker) => {
                self.focused_mut().blender.sources.checking = Some((access, worker));
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            Err(error) => {
                self.status = error;
                self.focused_mut().blender.sources.defer(ctx);
            }
        }
    }
}
