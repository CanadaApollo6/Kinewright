use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use kinewright_core::{Analysis, BlenderScene, BlenderSceneId, LegacyMediaGrant, MediaAsset};
use kinewright_project::blender::{self, Installation, Job, RenderSettings, SceneInfo};

use crate::project::{ProjectPathHandle, ProjectSession};

pub(super) const STALE: &str = "The project or Blender scene changed. Try again.";

#[derive(Clone)]
pub(super) struct Access {
    pub project: PathBuf,
    pub grant: LegacyMediaGrant,
    path: ProjectPathHandle,
}

impl Access {
    pub fn capture(session: &ProjectSession) -> Result<Self, String> {
        if session.is_owned()
            || session.ja1_read_only()
            || session.source_admission.refusal().is_some()
        {
            return Err("Blender needs a local project.".into());
        }
        let project = session
            .project_io_path()
            .ok_or("Save the project before using Blender.")?;
        let grant = session.legacy_media().ok_or(STALE)?;
        Ok(Self {
            project,
            grant,
            path: Arc::clone(&session.agent_project_path),
        })
    }

    pub fn current(&self, session: &ProjectSession) -> bool {
        Self::capture(session)
            .is_ok_and(|now| now.project == self.project && now.grant == self.grant)
            && self.grant.check().is_ok()
            && self
                .path
                .try_read()
                .is_ok_and(|path| path.as_ref() == Some(&self.project))
    }

    fn changed(&self) -> bool {
        self.grant.check().is_err()
            || !self
                .path
                .read()
                .is_ok_and(|path| path.as_ref() == Some(&self.project))
    }
}

pub(super) struct Worker<T> {
    pub rx: mpsc::Receiver<T>,
    pub grant: LegacyMediaGrant,
    cancel: Arc<AtomicBool>,
}

impl<T> Worker<T> {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl super::KinewrightApp {
    pub(super) fn blender_worker<T: Send + 'static>(
        &mut self,
        access: Access,
        work: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static,
    ) -> Result<Worker<T>, String> {
        #[cfg(test)]
        if self.focused().blender.refuse_spawn {
            return Err("Blender worker unavailable".into());
        }
        let (tx, rx) = mpsc::channel();
        let worker = Worker {
            rx,
            grant: access.grant.clone(),
            cancel: Arc::default(),
        };
        let cancel = Arc::clone(&worker.cancel);
        self.spawn_media_worker("kinewright-blender", move || {
            let cancelled = || cancel.load(Ordering::Acquire) || access.changed();
            let Ok(_lease) = access.grant.begin() else {
                return;
            };
            if !cancelled() {
                let _ = tx.send(work(&cancelled));
            }
        })
        .map_err(|e| e.to_string())?;
        Ok(worker)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Render {
    Test,
    Normal,
    Fresh,
}

#[derive(Clone, Copy)]
pub(super) enum Setup {
    Installation,
    Scripts,
    Manual,
}

#[derive(Clone)]
pub(super) enum Action {
    Setup(Setup),
    Import(PathBuf, BlenderSceneId),
    Inspect(BlenderScene),
    Update(BlenderScene),
    Scripts(Option<BlenderScene>, bool),
    Render(BlenderScene, RenderSettings, Render, bool),
}

impl Action {
    pub fn scene(&self) -> Option<&BlenderScene> {
        match self {
            Self::Setup(_) | Self::Import(..) => None,
            Self::Scripts(scene, _) => scene.as_ref(),
            Self::Inspect(scene) | Self::Update(scene) | Self::Render(scene, ..) => Some(scene),
        }
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub access: Access,
    pub action: Action,
}

pub(super) enum Start {
    Discover(Option<PathBuf>),
    Approve(Installation),
}

pub(super) enum Output {
    Setup(Result<Installation, String>),
    Configured(Option<bool>),
    Scene(BlenderScene, SceneInfo, Option<bool>),
    Scripts(bool),
    Preview(eframe::egui::ColorImage, bool),
    Asset(Box<MediaAsset>, bool, bool),
}

impl Output {
    pub fn preview(image: &kinewright_core::RgbaImage, blocked: bool) -> Result<Self, String> {
        let size = [image.width as usize, image.height as usize];
        if size.contains(&0)
            || size[0].checked_mul(size[1]).and_then(|n| n.checked_mul(4))
                != Some(image.pixels.len())
        {
            return Err("Invalid Blender preview.".into());
        }
        Ok(Self::Preview(
            eframe::egui::ColorImage::from_rgba_unmultiplied(size, &image.pixels),
            blocked,
        ))
    }
}

impl Request {
    pub fn current(&self, session: &ProjectSession) -> bool {
        let scenes = &session.document.blender_scenes;
        self.access.current(session)
            && match &self.action {
                Action::Import(_, id) => {
                    scenes.len() < BlenderScene::PROJECT_LIMIT
                        && !scenes.iter().any(|scene| scene.id == *id)
                }
                Action::Setup(_) | Action::Scripts(None, _) => {
                    session.studio.mode == crate::studio::Mode::Editor
                }
                _ => self
                    .action
                    .scene()
                    .is_some_and(|scene| scenes.contains(scene)),
            }
    }

    pub fn execute(
        &self,
        start: Start,
        analysis: &dyn Analysis,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Output, String> {
        let project = &self.access.project;
        if let Action::Scripts(_, allow) = self.action {
            blender::set_scripts_allowed(project, allow)?;
            return Ok(Output::Scripts(allow));
        }
        if matches!(self.action, Action::Setup(Setup::Scripts))
            && matches!(start, Start::Discover(None))
            && let Some(allowed) = blender::script_decision(project)
        {
            return Ok(Output::Configured(Some(allowed)));
        }
        let installation = match start {
            Start::Approve(installation) => {
                installation.approve()?;
                installation
            }
            Start::Discover(None)
                if matches!(
                    self.action,
                    Action::Setup(Setup::Installation | Setup::Scripts)
                ) =>
            {
                let Some(confirmed) = Installation::confirmed(cancelled)? else {
                    return Ok(Output::Setup(Err("Choose Blender 5.2 LTS or 5.3.".into())));
                };
                confirmed
            }
            Start::Discover(candidate) => {
                match Installation::discover(candidate.as_deref(), cancelled) {
                    Ok(found) if found.approved() => found,
                    choice => return Ok(Output::Setup(choice)),
                }
            }
        };
        if matches!(self.action, Action::Setup(_)) {
            return Ok(Output::Configured(blender::script_decision(project)));
        }
        let job = Job::start(project, &installation, analysis, cancelled)?;
        let scripts = blender::script_decision(project);
        match &self.action {
            Action::Import(path, id) => {
                let imported = job.import(path, *id)?;
                Ok(Output::Scene(imported.scene, imported.info, scripts))
            }
            Action::Inspect(scene) => {
                Ok(Output::Scene(scene.clone(), job.inspect(scene)?, scripts))
            }
            Action::Update(scene) => {
                let imported = job.update(scene)?;
                Ok(Output::Scene(imported.scene, imported.info, scripts))
            }
            Action::Render(scene, settings, purpose, allowed) => {
                if scripts.unwrap_or(false) != *allowed {
                    return Err("Script settings changed. Reopen the scene.".into());
                }
                let result = job.render(scene, settings, *purpose == Render::Fresh)?;
                if *purpose == Render::Test {
                    Output::preview(&blender::preview(&result.asset, analysis)?, result.blocked)
                } else {
                    Ok(Output::Asset(
                        Box::new(result.asset),
                        result.cached,
                        result.blocked,
                    ))
                }
            }
            Action::Scripts(..) | Action::Setup(_) => unreachable!(),
        }
    }
}
