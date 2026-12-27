use std::{
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
};

use kinewright_core::{MediaError, ModelAsset, ModelAssetId, validate_model_asset};
use rustix::io::Errno;

use crate::{
    LutStore, decode::backend, lut_store::is_canonical_sha256, sha256::FileStamp, sha256_bytes,
};

mod files;
#[cfg(test)]
mod tests;

/// Self-contained GLBs beside a local project. Only imports and explicit
/// source checks may open a selected original.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStore {
    root: PathBuf,
}

fn file_name(sha256: &str) -> Result<String, MediaError> {
    if !is_canonical_sha256(sha256) {
        return Err(backend("Invalid model digest"));
    }
    Ok(format!("{sha256}.glb"))
}

fn selected_source(source: &Path) -> Result<Option<Vec<u8>>, MediaError> {
    files::authorize()?;
    if !source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("glb"))
    {
        return Err(backend("Choose a .glb file"));
    }
    let source = std::path::absolute(source).map_err(backend)?;
    let invalid = || backend("Invalid model file name");
    let name = source.file_name().ok_or_else(invalid)?;
    let directory = match files::parent(source.parent().ok_or_else(invalid)?) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(err) => return Err(backend(err)),
    };
    let file = match files::open(&directory, name) {
        Ok(file) => file,
        Err(Errno::NOENT) => return Ok(None),
        Err(err) => return Err(backend(err)),
    };
    files::read(&directory, name, file, &|| false).map(Some)
}

impl ModelStore {
    /// # Errors
    /// Rejects an invalid project path or an inaccessible asset root.
    pub fn for_project(project_path: &Path) -> Result<Self, MediaError> {
        files::authorize()?;
        LutStore::for_project(project_path)
            .map(|store| Self::from_lut_store(&store))
            .map_err(backend)
    }

    #[must_use]
    pub fn from_lut_store(store: &LutStore) -> Self {
        Self {
            root: store.root().to_owned(),
        }
    }

    /// # Errors
    /// Rejects any name other than a canonical SHA-256 digest.
    pub fn path_for(&self, sha256: &str) -> Result<PathBuf, MediaError> {
        Ok(self.root.join("models").join(file_name(sha256)?))
    }

    /// Import a file selected by the caller under its local media grant.
    ///
    /// # Errors
    /// Refuses invalid or changing files and conflicting stored content.
    pub fn import(&self, source: &Path, id: ModelAssetId) -> Result<ModelAsset, MediaError> {
        let source_path = source
            .to_str()
            .ok_or_else(|| backend("Choose a UTF-8 model path"))?;
        let title = source
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| backend("Invalid model name"))?;
        let bytes =
            selected_source(source)?.ok_or_else(|| backend("The selected model is missing"))?;
        let scene = super::decode(&bytes, &|| false)?;
        files::authorize()?;
        let asset = ModelAsset {
            id,
            sha256: sha256_bytes(&bytes),
            title: title.to_owned(),
            byte_len: bytes.len() as u64,
            source_path: source_path.to_owned(),
            parts: None,
            triangles: scene.triangles,
            animation: scene.animation,
            ignored_extensions: scene.ignored_extensions,
        };
        validate_model_asset(&asset).map_err(backend)?;
        files::install(&self.root, OsStr::new(&file_name(&asset.sha256)?), &bytes)?;
        Ok(asset)
    }

    /// # Errors
    /// Returns an error for a missing, altered or misdescribed stored model.
    pub fn verify(&self, asset: &ModelAsset) -> Result<(), MediaError> {
        self.load(asset, &|| false).map(drop)
    }

    /// Compare only a source the caller still has explicit permission to open.
    /// A missing original supplies no update. Project provenance alone grants no access.
    ///
    /// # Errors
    /// Returns an error if an available original cannot be read consistently.
    pub fn source_changed(&self, asset: &ModelAsset) -> Result<bool, MediaError> {
        validate_model_asset(asset).map_err(backend)?;
        if asset.source_path.is_empty() {
            return Ok(false);
        }
        Ok(selected_source(Path::new(&asset.source_path))?
            .is_some_and(|bytes| sha256_bytes(&bytes) != asset.sha256))
    }

    fn stored(&self, name: &OsStr) -> Result<(File, File), MediaError> {
        let directory = files::directory(&self.root, false)
            .map_err(|error| backend(format!("Cannot open the project model folder ({error})")))?;
        let file = files::open(&directory, name)
            .map_err(|error| backend(format!("Cannot open the saved model ({error})")))?;
        Ok((directory, file))
    }

    pub(crate) fn stamp(&self, asset: &ModelAsset) -> Result<FileStamp, MediaError> {
        let (_, file) = self.stored(OsStr::new(&file_name(&asset.sha256)?))?;
        let stamp = FileStamp::read(&file).map_err(backend)?;
        if stamp.length != asset.byte_len {
            return Err(backend("The saved model has a different size"));
        }
        Ok(stamp)
    }

    fn checked_bytes(
        &self,
        sha256: &str,
        length: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, MediaError> {
        files::check(cancelled)?;
        let name = file_name(sha256)?;
        let (dir, file) = self.stored(OsStr::new(&name))?;
        let bytes = files::read(&dir, OsStr::new(&name), file, cancelled)?;
        if bytes.len() as u64 != length
            || kinewright_hash::sha256_reader_observed(
                &mut bytes.as_slice(),
                |_| files::check(cancelled),
                backend,
            )? != sha256
        {
            return Err(backend("The saved model no longer matches the project"));
        }
        files::check(cancelled)?;
        Ok(bytes)
    }

    /// Copy one retained content identity during Save As, including models
    /// reachable only through Undo or Redo.
    ///
    /// # Errors
    /// Refuses missing or changed bytes and conflicting destinations.
    pub fn copy_to(&self, next: &Self, sha256: &str, byte_len: u64) -> Result<(), MediaError> {
        let bytes = self.checked_bytes(sha256, byte_len, &|| false)?;
        if self == next {
            return Ok(());
        }
        files::install(&next.root, OsStr::new(&file_name(sha256)?), &bytes)
    }

    pub(crate) fn load(
        &self,
        asset: &ModelAsset,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<super::Scene, MediaError> {
        validate_model_asset(asset).map_err(backend)?;
        let bytes = self.checked_bytes(&asset.sha256, asset.byte_len, cancelled)?;
        let scene = super::decode(&bytes, cancelled)?;
        files::check(cancelled)?;
        if scene.triangles != asset.triangles
            || scene.animation != asset.animation
            || scene.ignored_extensions != asset.ignored_extensions
        {
            return Err(backend("The saved model has different scene metadata"));
        }
        Ok(scene)
    }
}
