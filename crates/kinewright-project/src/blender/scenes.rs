//! The source is opened once. Blender inspects the exact bytes we store.
//! Inspection never runs embedded scripts, even on a script-enabled project.
use std::{fs::File, path::Path};

use kinewright_core::{BlenderScene, BlenderSceneId};
use kinewright_media::LutStore;

use super::{
    INSPECT_REQUEST, Job, SceneInfo,
    files::{self, Directory, MAX_SCENE, err},
    launch::{Device, Report, Stage},
    preferences::{remember, scripts_allowed},
};

pub(super) const DRIVER: &str = include_str!("driver.py");

const CREATE: &str = r"import bpy, json
with open('/run/request.json', encoding='utf-8') as request:
    source = json.load(request)
exec(compile(source, '<scene>', 'exec'), {'bpy': bpy, '__name__': '__main__'})
bpy.ops.wm.save_as_mainfile(filepath='/out/created.blend', check_existing=False)
";

/// A verified immutable copy and the scene information for the editor.
#[derive(Clone, Debug)]
pub struct Inspected {
    pub scene: BlenderScene,
    pub info: SceneInfo,
}

fn stored(root: &Path, digest: &str, length: u64) -> Result<File, String> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !(1..=MAX_SCENE).contains(&length)
    {
        return Err("Invalid Blender scene identity.".into());
    }
    Directory::under(root, "scenes", false)?
        .find(&format!("{digest}.blend"), length)?
        .ok_or_else(|| "The stored Blender scene is missing.".into())
}

pub(crate) fn copy_scene(
    previous: &LutStore,
    next: &LutStore,
    digest: &str,
    length: u64,
) -> Result<(), String> {
    let mut input = stored(previous.root(), digest, length)?;
    if previous.root() == next.root() {
        if input.metadata().map_err(err)?.len() != length
            || files::sha(&mut input, length, &|| false)? != digest
        {
            return Err("The stored Blender scene has changed.".into());
        }
        return Ok(());
    }
    Directory::under(next.root(), "scenes", true)?.copy_scene(input, digest, length, &|| false)
}

impl Report {
    pub(super) fn check(&self, action: &str) -> Result<(), String> {
        if self.oom {
            return Err("Blender ran out of memory.".into());
        }
        if self.timed_out {
            return Err("Blender timed out.".into());
        }
        if self.interrupted {
            return Err("Blender cancelled.".into());
        }
        if !self.status.success() {
            return Err(format!("Blender could not {action}."));
        }
        Ok(())
    }
}

impl Job<'_> {
    fn stage_source(&self, input: File, length: u64) -> Result<(Stage, String), String> {
        self.check()?;
        let stage = Stage::new()?;
        let mut copy = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(stage.scene())
            .map_err(err)?;
        let digest = files::copy(input, &mut copy, length, &|| self.cancelled())?;
        Ok((stage, digest))
    }

    pub(super) fn stage_scene(&self, scene: &BlenderScene) -> Result<Stage, String> {
        scene.validate().map_err(err)?;
        let input = stored(&self.root, &scene.sha256, scene.byte_len)?;
        let (stage, digest) = self.stage_source(input, scene.byte_len)?;
        if digest != scene.sha256 {
            return Err("The stored Blender scene has changed.".into());
        }
        Ok(stage)
    }

    fn examine(&self, stage: Stage) -> Result<(SceneInfo, File), String> {
        stage.prepare(DRIVER, INSPECT_REQUEST)?;
        let file = File::open(stage.scene()).map_err(err)?;
        let stopped = stage.run(
            &self.installation.path,
            Some((Device::Inspect, false)),
            &|| self.cancelled(),
            &mut |_| {},
        )?;
        self.check()?;
        stopped.report.check("read this scene")?;
        let info = SceneInfo::parse(&stopped.read("result.json", 65_536)?)?;
        Ok((info, file))
    }

    /// Read the stored copy after verifying its digest and length.
    ///
    /// # Errors
    /// Refuses unavailable or changed scenes, invalid replies and cancelled jobs.
    pub fn inspect(&self, scene: &BlenderScene) -> Result<SceneInfo, String> {
        self.examine(self.stage_scene(scene)?).map(|(info, _)| info)
    }

    fn save(
        &self,
        staged: (Stage, String),
        length: u64,
        id: BlenderSceneId,
        title: String,
        source_path: String,
        previous: Option<&str>,
    ) -> Result<Inspected, String> {
        let (stage, sha256) = staged;
        if previous == Some(&sha256) {
            return Err("The Blender scene has not changed.".into());
        }
        let scene = BlenderScene {
            id,
            title,
            source_path,
            sha256,
            byte_len: length,
        };
        scene.validate().map_err(err)?;
        let (info, file) = self.examine(stage)?;
        Directory::under(&self.root, "scenes", true)?.copy_scene(
            file,
            &scene.sha256,
            length,
            &|| self.cancelled(),
        )?;
        self.check()?;
        Ok(Inspected { scene, info })
    }

    /// Copy and inspect a user-selected or explicitly approved scene file.
    ///
    /// # Errors
    /// Refuses oversized, malformed or unreadable files and interrupted imports.
    pub fn import(&self, path: &Path, id: BlenderSceneId) -> Result<Inspected, String> {
        self.import_if(path, |_| Some(id))?
            .ok_or_else(|| "Choose a Blender scene to import.".into())
    }

    /// Choose an ID after hashing the staged bytes. Returning `None` skips
    /// inspection, installation and source tracking.
    ///
    /// # Errors
    /// Refuses oversized, malformed or unreadable files and interrupted imports.
    pub fn import_if(
        &self,
        path: &Path,
        choose: impl FnOnce(&str) -> Option<BlenderSceneId>,
    ) -> Result<Option<Inspected>, String> {
        self.check()?;
        let path = path.canonicalize().map_err(err)?;
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("blend"))
        {
            return Err("Choose a .blend file.".into());
        }
        let (file, length) = files::source(&path, MAX_SCENE)?;
        let title = path
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or("Invalid scene name.")?;
        let staged = self.stage_source(file, length)?;
        let Some(id) = choose(&staged.1) else {
            return Ok(None);
        };
        let inspected = self.save(
            staged,
            length,
            id,
            title.into(),
            path.to_str().ok_or("Choose a UTF-8 scene path.")?.into(),
            None,
        )?;
        remember(&self.project, &path, &inspected.scene.sha256)?;
        Ok(Some(inspected))
    }

    /// Read an updated source from the path originally approved for this project.
    ///
    /// # Errors
    /// Refuses unrecognized sources, unchanged files, and failed imports.
    pub fn update(&self, scene: &BlenderScene) -> Result<Inspected, String> {
        self.check()?;
        let (file, length) = super::sources::original(&self.project, scene)?;
        let inspected = self.save(
            self.stage_source(file, length)?,
            length,
            scene.id,
            scene.title.clone(),
            scene.source_path.clone(),
            Some(&scene.sha256),
        )?;
        remember(
            &self.project,
            Path::new(&scene.source_path),
            &inspected.scene.sha256,
        )?;
        Ok(inspected)
    }

    /// Build a new scene in a separate CPU job. Inspect its output afresh.
    ///
    /// # Errors
    /// Requires explicit script authorization and a valid, bounded result.
    pub fn create(&self, script: &str, id: BlenderSceneId) -> Result<Inspected, String> {
        self.check()?;
        if script.trim().is_empty() || script.len() > 65_536 || script.contains('\0') {
            return Err("Supply a Blender script up to 64 KiB.".into());
        }
        if !scripts_allowed(&self.project) {
            return Err("Allow Blender scripts for this project first.".into());
        }
        let stage = Stage::new()?;
        File::create_new(stage.scene()).map_err(err)?;
        stage.prepare(CREATE, &serde_json::to_vec(script).map_err(err)?)?;
        let stopped = stage.run(
            &self.installation.path,
            Some((Device::Cpu, true)),
            &|| self.cancelled() || !scripts_allowed(&self.project),
            &mut |_| {},
        )?;
        stopped.report.check("create this scene")?;
        let (file, length) = stopped.open("created.blend", MAX_SCENE)?;
        self.save(
            self.stage_source(file, length)?,
            length,
            id,
            "Generated scene".into(),
            "Generated in Blender".into(),
            None,
        )
    }
}
