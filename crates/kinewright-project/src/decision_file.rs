//! Bounded decision history paired with a particular publication of a local project.
//! The caller admits the project and validates the events before exposing any history.

mod envelope;
mod storage;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::LockfileHandle;
use envelope::Envelope;
use storage::{Stamp, log_path};

const DETACHED: &str = "The decision log belongs to a different project version.";
const STALE: &str = "The project or its decisions changed. Reopen the project.";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    stamp: Stamp,
    filesystem: u64,
    sha256: String,
}

impl Binding {
    fn admitted(writer: &LockfileHandle, bytes: &[u8]) -> Result<Self, String> {
        writer.verify().map_err(|e| e.to_string())?;
        let (_, stamp, filesystem) = storage::open_project(&writer.io_path())?;
        if stamp.length != bytes.len() as u64 {
            return Err(STALE.into());
        }
        Ok(Self {
            filesystem,
            stamp,
            sha256: kinewright_hash::sha256_bytes(bytes),
        })
    }

    fn matches(&self, current: &Self) -> bool {
        // A remounted filesystem can have a different device number. Only
        // relax that comparison on reopen when a filesystem ID is available.
        let mut stored = self.stamp.clone();
        if self.filesystem != 0 {
            stored.device = current.stamp.device;
        }
        self.filesystem == current.filesystem
            && self.sha256 == current.sha256
            && stored == current.stamp
    }
}

#[derive(Debug)]
struct Log {
    stamp: Stamp,
    data: Envelope,
}

/// A view held by one writer claim. Cloning the view does not extend the project lock.
#[derive(Clone, Debug)]
pub struct Snapshot {
    claim_id: String,
    path: PathBuf,
    project: Binding,
    log: Option<Arc<Log>>,
}

impl Snapshot {
    /// Read without creating a log. A detached log is for explicit inspection only.
    /// # Errors
    /// Refuses lost ownership, different project bytes, unsafe paths or corrupt logs.
    pub fn read(writer: &LockfileHandle, admitted: &[u8]) -> Result<Self, String> {
        let project = Binding::admitted(writer, admitted)?;
        let path = writer.io_path();
        storage::check_project(&path, &project)?;
        let log = match storage::read_log(&log_path(&path)?)? {
            Some((stamp, bytes)) => Some(Arc::new(Log {
                stamp,
                data: Envelope::decode(bytes)?,
            })),
            None => None,
        };
        writer.verify().map_err(|e| e.to_string())?;
        if Stamp::at(&path)? != project.stamp {
            return Err(STALE.into());
        }
        Ok(Self {
            claim_id: writer.claim.claim_id.clone(),
            path: writer.resolved_identity().to_owned(),
            project,
            log,
        })
    }

    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.log
            .as_ref()
            .is_none_or(|log| log.data.project().matches(&self.project))
    }

    #[must_use]
    pub fn exists(&self) -> bool {
        self.log.is_some()
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        self.log.as_ref().map_or(&[], |log| log.data.body())
    }

    #[must_use]
    pub fn head(&self) -> String {
        self.log.as_ref().map_or_else(
            || envelope::digest(b"absent:", self.path.as_os_str().as_encoded_bytes()),
            |log| log.data.head.clone(),
        )
    }

    #[must_use]
    pub fn warning(&self) -> Option<serde_json::Value> {
        self.log.as_ref()?.data.warning()
    }

    pub(crate) fn check_bytes(&self, admitted: &[u8]) -> Result<(), String> {
        if self.project.sha256 != kinewright_hash::sha256_bytes(admitted) {
            return Err(STALE.into());
        }
        Ok(())
    }

    pub(crate) fn needs_warning(&self, claim: &crate::LockfileClaim) -> bool {
        claim.reclaimed_from.is_some()
            && self
                .log
                .as_ref()
                .is_none_or(|log| !log.data.has_warning(claim))
    }

    fn check_claim(&self, writer: &LockfileHandle) -> Result<(), String> {
        if self.claim_id != writer.claim.claim_id || self.path != writer.resolved_identity() {
            return Err(STALE.into());
        }
        writer.verify().map_err(|e| e.to_string())
    }

    fn check_files(&self, path: &Path) -> Result<(), String> {
        if Stamp::at(path)? != self.project.stamp {
            return Err(STALE.into());
        }
        match (&self.log, storage::read_log(&log_path(path)?)?) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err("A decision log already exists beside this project.".into()),
            (Some(log), Some((stamp, bytes))) if log.stamp == stamp && log.data.bytes == bytes => {
                Ok(())
            }
            _ => Err(STALE.into()),
        }
    }

    /// Check the live claim, project metadata and exact log, including observed absence.
    /// # Errors
    /// Refuses any change to these observations.
    pub fn verify(&self, writer: &LockfileHandle) -> Result<(), String> {
        self.check_claim(writer)?;
        self.check_files(&writer.io_path())
    }

    /// Atomically replace the complete history under this project's lock.
    /// # Errors
    /// Refuses detached or stale snapshots, invalid framing and publication failures.
    pub fn replace(&self, writer: &LockfileHandle, body: &[u8]) -> Result<Self, String> {
        if !self.is_bound() {
            return Err(DETACHED.into());
        }
        self.verify(writer)?;
        self.publish(writer, body, false, None)
    }

    /// Pair a previously inspected, detached log with this project under a new log ID.
    /// # Errors
    /// Refuses an already bound or stale snapshot and publication failures.
    pub fn reattach(&self, writer: &LockfileHandle) -> Result<Self, String> {
        if self.is_bound() {
            return Err("The decisions are already attached.".into());
        }
        self.verify(writer)?;
        self.publish(writer, self.body(), true, None)
    }

    /// Pair a successful save, or fork the history into an unoccupied Save As destination.
    /// The caller keeps both writers locked during Save As.
    /// # Errors
    /// Refuses detached or changed history, different bytes, lost ownership and IO failures.
    pub fn after_save(
        &self,
        source: &LockfileHandle,
        writer: &LockfileHandle,
        published: &[u8],
    ) -> Result<Self, String> {
        if !self.is_bound() {
            return Err(DETACHED.into());
        }
        self.check_claim(source)?;
        let save_as = source.resolved_identity() != writer.resolved_identity();
        if save_as {
            self.check_files(&source.io_path())?;
        } else {
            self.check_claim(writer)?;
        }
        let target = Self {
            project: Binding::admitted(writer, published)?,
            claim_id: writer.claim.claim_id.clone(),
            path: writer.resolved_identity().to_owned(),
            log: if save_as { None } else { self.log.clone() },
        };
        target.verify(writer)?;
        if !self.exists() || (save_as && self.body().is_empty()) {
            storage::check_project(&writer.io_path(), &target.project)?;
            if save_as {
                self.verify(source)?;
            }
            target.verify(writer)?;
            return Ok(target);
        }
        target.publish(
            writer,
            self.body(),
            save_as,
            save_as.then_some((self, source)),
        )
    }

    fn publish(
        &self,
        writer: &LockfileHandle,
        body: &[u8],
        fresh_id: bool,
        source: Option<(&Self, &LockfileHandle)>,
    ) -> Result<Self, String> {
        let previous = self.log.as_ref().map(|log| &log.data);
        let data = Envelope::encode(previous, &writer.claim, &self.project, body, fresh_id)?;
        let path = writer.io_path();
        let stamp = storage::publish(
            &log_path(&path)?,
            &data.bytes,
            self.exists(),
            || {
                if let Some((snapshot, owner)) = source {
                    storage::check_project(&owner.io_path(), &snapshot.project)?;
                }
                storage::check_project(&path, &self.project)
            },
            || {
                if let Some((snapshot, owner)) = source {
                    snapshot.verify(owner)?;
                }
                self.verify(writer)
            },
        )?;
        Ok(Self {
            log: Some(Arc::new(Log { stamp, data })),
            ..self.clone()
        })
    }
}

/// An in-place fallback can preserve the entire identity of an unrelated project.
pub(crate) fn require_vacant(project: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    match std::fs::symlink_metadata(log_path(project).map_err(Error::other)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(Error::new(
            ErrorKind::AlreadyExists,
            "A file with this name already has decisions. Choose another name.",
        )),
    }
}
