use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use kinewright_core::{
    Analysis, BlenderScene, BlenderSceneId, LegacyMediaGrant, MediaAsset, TimelineRevision,
};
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

#[derive(Clone)]
pub(super) enum Action {
    Import(PathBuf, BlenderSceneId),
    Inspect(BlenderScene),
    Update(BlenderScene),
    Scripts(BlenderScene, bool),
    Render(BlenderScene, RenderSettings, Render, bool),
}

impl Action {
    pub fn scene(&self) -> Option<&BlenderScene> {
        match self {
            Self::Import(..) => None,
            Self::Inspect(scene)
            | Self::Update(scene)
            | Self::Scripts(scene, _)
            | Self::Render(scene, ..) => Some(scene),
        }
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub access: Access,
    pub revision: TimelineRevision,
    pub action: Action,
}

pub(super) enum Start {
    Discover,
    Choose,
    Approve(Installation),
}

pub(super) enum Output {
    Setup(Result<Installation, String>),
    Scene(BlenderScene, SceneInfo, Option<bool>),
    Scripts(bool),
    Preview(eframe::egui::ColorImage, bool),
    Asset(Box<MediaAsset>, bool, bool),
    Dismiss,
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
        self.access.current(session)
            && self
                .action
                .scene()
                .is_none_or(|scene| session.document.blender_scenes.contains(scene))
            && (!matches!(self.action, Action::Update(_) | Action::Import(..))
                || self.revision == session.revision)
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
        let installation = match start {
            Start::Approve(installation) => {
                installation.approve()?;
                installation
            }
            Start::Discover | Start::Choose => {
                let candidate = if matches!(start, Start::Choose) {
                    let Some(path) = rfd::FileDialog::new()
                        .set_title("Choose Blender")
                        .pick_file()
                    else {
                        return Ok(Output::Dismiss);
                    };
                    Some(path)
                } else {
                    None
                };
                match Installation::discover(candidate.as_deref(), cancelled) {
                    Ok(found) if found.approved() => found,
                    choice => return Ok(Output::Setup(choice)),
                }
            }
        };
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
                if !blender::source_changed(project, scene, cancelled) {
                    return Err("The original Blender file is unavailable or unchanged.".into());
                }
                let imported = job.import(scene.source_path.as_ref(), scene.id)?;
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
            Action::Scripts(..) => unreachable!(),
        }
    }
}
