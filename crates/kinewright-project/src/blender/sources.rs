//! Cheap refreshes of the media bin's “Newer file found” indicator.
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    os::unix::fs::MetadataExt as _,
    path::Path,
    time::SystemTime,
};

use kinewright_core::{BlenderScene, BlenderSceneId};

use super::{
    files::{self, MAX_SCENE},
    preferences::imported_here,
};

#[derive(PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Metadata> for Stamp {
    fn from(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            length: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

pub(super) fn original(project: &Path, scene: &BlenderScene) -> Result<(File, u64), String> {
    let path = Path::new(&scene.source_path);
    if scene.validate().is_err()
        || !path.is_absolute()
        || !imported_here(project, path, &scene.sha256)
    {
        return Err("Import this Blender scene in the current project first.".into());
    }
    files::source(path, MAX_SCENE)
}

/// Session-local hints for the bin. Explicit updates always read the source again.
#[derive(Default)]
pub struct SourceChecks {
    entries: HashMap<BlenderSceneId, (Stamp, String)>,
}

impl SourceChecks {
    /// Only check files explicitly imported here, even on a cache hit.
    pub fn changed(
        &mut self,
        project: &Path,
        scene: &BlenderScene,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        self.changed_at(project, scene, cancelled, SystemTime::now())
    }

    pub(super) fn changed_at(
        &mut self,
        project: &Path,
        scene: &BlenderScene,
        cancelled: &dyn Fn() -> bool,
        now: SystemTime,
    ) -> bool {
        !cancelled()
            && original(project, scene)
                .ok()
                .and_then(|(file, _)| self.digest(scene.id, file, cancelled, now))
                .is_some_and(|digest| digest != scene.sha256)
    }

    fn digest(
        &mut self,
        id: BlenderSceneId,
        mut file: File,
        cancelled: &dyn Fn() -> bool,
        now: SystemTime,
    ) -> Option<String> {
        let stamp = Stamp::from(file.metadata().ok()?);
        if !(1..=MAX_SCENE).contains(&stamp.length) {
            return None;
        }
        if let Some((seen, digest)) = self.entries.get(&id)
            && *seen == stamp
        {
            return Some(digest.clone());
        }
        let digest = files::sha(&mut file, stamp.length, cancelled).ok()?;
        if Stamp::from(file.metadata().ok()?) != stamp {
            return None;
        }
        // A second write within one filesystem clock tick can keep the same stamp.
        let now = now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
        let latest = stamp.changed.0.max(stamp.modified.0).cast_unsigned();
        if now.saturating_sub(latest) < 2 {
            self.entries.remove(&id);
            return Some(digest);
        }
        if self.entries.len() >= BlenderScene::PROJECT_LIMIT && !self.entries.contains_key(&id) {
            self.entries.clear();
        }
        self.entries.insert(id, (stamp, digest.clone()));
        Some(digest)
    }
}

/// Recheck the source bytes before an explicit Update, regardless of bin status.
pub fn source_changed(project: &Path, scene: &BlenderScene, cancelled: &dyn Fn() -> bool) -> bool {
    SourceChecks::default().changed(project, scene, cancelled)
}
