//! Machine choices live outside the project. A different executable or a
//! different saved project cannot inherit a confirmation from an import.
use std::{
    fs::File,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use super::{
    Version,
    files::{self, Directory, err},
    launch::Stage,
};
use kinewright_hash::sha256_bytes;
use serde::{Deserialize, Serialize};

fn private() -> Result<PathBuf, String> {
    let data = kinewright_media::default_data_dir().map_err(err)?;
    kinewright_media::data_subdirectory(&data, Path::new("blender")).map_err(err)
}

pub(super) fn reserve() -> Result<File, String> {
    let file = File::open(private()?).map_err(err)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "Another Blender job is running.")?;
    Ok(file)
}

fn preference_key(project: &Path) -> Result<String, String> {
    let path = project.canonicalize().map_err(err)?;
    if !path.is_file() {
        return Err("Save this project first.".into());
    }
    Ok(sha256_bytes(path.as_os_str().as_encoded_bytes()))
}

fn setting(name: &str) -> Result<Vec<u8>, String> {
    Directory::open(&private()?)?.read(name, 16 * 1024)
}

fn set(name: &str, value: &[u8]) -> Result<(), String> {
    crate::project::write_file_atomic(&private()?.join(name), value).map_err(err)
}

/// Whether this user has allowed Blender scripts for this saved project.
#[must_use]
pub fn scripts_allowed(project: &Path) -> bool {
    script_decision(project) == Some(true)
}

/// The choice made here for this project, if one has been recorded.
#[must_use]
pub fn script_decision(project: &Path) -> Option<bool> {
    let key = preference_key(project).ok()?;
    match setting(&format!("scripts-{key}")).ok()?.as_slice() {
        b"yes" => Some(true),
        b"no" => Some(false),
        _ => None,
    }
}

/// Record an explicit decision in the user's settings.
///
/// # Errors
/// Refuses unsaved projects or an unavailable settings directory.
pub fn set_scripts_allowed(project: &Path, allowed: bool) -> Result<(), String> {
    let key = preference_key(project)?;
    set(
        &format!("scripts-{key}"),
        if allowed { b"yes" } else { b"no" },
    )
}

fn trusted_source(project: &Path, source: &Path, digest: &str) -> Result<String, String> {
    let key = preference_key(project)?;
    let path = sha256_bytes(source.as_os_str().as_encoded_bytes());
    Ok(format!(
        "source-{key}-{path}-{}",
        sha256_bytes(digest.as_bytes())
    ))
}

pub(super) fn remember(project: &Path, source: &Path, digest: &str) -> Result<(), String> {
    set(
        &trusted_source(project, source, digest)?,
        source.as_os_str().as_encoded_bytes(),
    )
}

pub(super) fn imported_here(project: &Path, source: &Path, digest: &str) -> bool {
    trusted_source(project, source, digest)
        .and_then(|name| setting(&name))
        .is_ok_and(|data| data == source.as_os_str().as_encoded_bytes())
}

/// The installation checked by the sandbox. The digest covers the executable
/// as well as the version and build identifier shown to the user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    pub path: PathBuf,
    pub version: Version,
    digest: String,
}

const APPROVED: &str = "installation.json";

fn chosen() -> Option<Installation> {
    serde_json::from_slice(&setting(APPROVED).ok()?).ok()
}

fn discover_path() -> Option<PathBuf> {
    if let Some(installation) = chosen()
        && installation.path.is_file()
    {
        return Some(installation.path);
    }
    let system = PathBuf::from("/usr/bin/blender");
    if system.is_file() {
        return Some(system);
    }
    let archive =
        PathBuf::from(std::env::var_os("HOME")?).join(".local/opt/blender-5.2.6-linux-x64/blender");
    archive.is_file().then_some(archive)
}

fn executable(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    let (mut binary, len) = files::source(path, 1 << 30)?;
    if binary.metadata().map_err(err)?.permissions().mode() & 0o111 == 0 {
        return Err("Choose a Blender executable.".into());
    }
    files::sha(&mut binary, len, cancelled)
}

impl Installation {
    /// Run the isolated version check. A custom path comes from a file picker.
    ///
    /// # Errors
    /// Returns an error on cancellation, unsupported versions, isolation failure,
    /// or a changed or missing Blender installation.
    pub fn discover(
        candidate: Option<&Path>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        let path = candidate
            .map(Path::to_path_buf)
            .or_else(discover_path)
            .ok_or("Choose Blender 5.2 LTS or 5.3.")?
            .canonicalize()
            .map_err(err)?;
        let _lock = reserve()?;
        let digest = executable(&path, cancelled)?;
        Self::probe(path, digest, cancelled)
    }

    /// Recheck the installation the user chose. Never launch a new or changed
    /// program in response to a background request.
    ///
    /// # Errors
    /// Returns an error if the isolated version check cannot run.
    pub fn confirmed(cancelled: &dyn Fn() -> bool) -> Result<Option<Self>, String> {
        let Some(saved) = chosen() else {
            return Ok(None);
        };
        let _lock = reserve()?;
        if saved.verify(cancelled).is_err() {
            files::check(cancelled)?;
            return Ok(None);
        }
        let found = Self::probe(saved.path, saved.digest, cancelled)?;
        Ok(found.approved().then_some(found))
    }

    fn probe(path: PathBuf, digest: String, cancelled: &dyn Fn() -> bool) -> Result<Self, String> {
        let result = Stage::new()?.run(&path, None, cancelled, &mut |_| {})?;
        result.report.check("verify this installation")?;
        let version = Version::parse(&result.report.output)?;
        let installation = Self {
            path,
            version,
            digest,
        };
        installation.verify(cancelled)?;
        Ok(installation)
    }

    /// Test the exact installation against the user's last confirmation.
    #[must_use]
    pub fn approved(&self) -> bool {
        chosen().as_ref() == Some(self)
    }

    /// Call after the person confirms this installation.
    ///
    /// # Errors
    /// Refuses changes since discovery or failure to persist the decision.
    pub fn approve(&self) -> Result<(), String> {
        self.verify(&|| false)?;
        set(APPROVED, &serde_json::to_vec(self).map_err(err)?)
    }

    pub(super) fn verify(&self, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
        if self.path.canonicalize().map_err(err)? != self.path
            || executable(&self.path, cancelled)? != self.digest
        {
            return Err("Blender changed. Check the installation again.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
