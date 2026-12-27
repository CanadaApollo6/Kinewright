//! Cheap refreshes of the media bin's “Newer file found” indicator.
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    os::unix::fs::MetadataExt as _,
    path::Path,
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
        let path = Path::new(&scene.source_path);
        !cancelled()
            && scene.validate().is_ok()
            && path.is_absolute()
            && imported_here(project, path, &scene.sha256)
            && files::source(path, MAX_SCENE)
                .ok()
                .and_then(|(file, _)| self.digest(scene.id, file, cancelled))
                .is_some_and(|digest| digest != scene.sha256)
    }

    fn digest(
        &mut self,
        id: BlenderSceneId,
        mut file: File,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<String> {
        let stamp = Stamp::from(file.metadata().ok()?);
        if let Some((seen, digest)) = self.entries.get(&id)
            && *seen == stamp
        {
            return Some(digest.clone());
        }
        let digest = files::sha(&mut file, stamp.length.min(MAX_SCENE), cancelled).ok()?;
        if Stamp::from(file.metadata().ok()?) != stamp {
            return None;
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
