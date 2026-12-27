use super::{Author, Change, Log, read_local_project};
use crate::{LockfileHandle, SidecarMode, bundle::BundleWriteAdmission, sidecar::digest_bytes};

/// One tab's decisions. A restored edit cannot read or copy the original's
/// history. It can preserve the history when saving back to the original.
#[derive(Clone, Debug)]
pub struct Local(State);

#[derive(Clone, Debug)]
enum State {
    New,
    Unopened,
    Restoring(Result<Log, String>),
    Current(Result<Log, String>),
}

impl Local {
    pub(crate) fn new(
        mode: &SidecarMode,
        suspended: bool,
        owner: Option<&LockfileHandle>,
        saved_digest: &str,
    ) -> Self {
        if suspended {
            return Self(State::Current(Err(
                "Sidecar writes are suspended for this project.".into(),
            )));
        }
        match (mode, owner) {
            (SidecarMode::Load { .. }, _) => Self(State::Unopened),
            (SidecarMode::RecoveryNoDigest, Some(owner)) if !saved_digest.is_empty() => {
                // Pin both files now. A replacement before Save must not be adopted.
                let original = read_local_project(owner).and_then(|admission| {
                    if digest_bytes(admission.raw_bytes()) != saved_digest {
                        return Err("The saved project changed during recovery.".into());
                    }
                    Log::open(owner, &admission)
                });
                Self(State::Restoring(original))
            }
            _ => Self(State::New),
        }
    }

    /// Observe the log only once. A change elsewhere never replaces this tab's view.
    pub fn load(&mut self, writer: &LockfileHandle, admission: &BundleWriteAdmission) {
        if matches!(self.0, State::Unopened) && admission.source().is_some() {
            self.0 = State::Current(Log::open(writer, admission));
        }
    }

    pub(crate) fn open_source(
        &mut self,
        writer: &LockfileHandle,
        admission: &BundleWriteAdmission,
        recovery: &std::path::Path,
    ) -> Option<LockfileHandle> {
        let source = admission.source()?;
        if !matches!(self.0, State::Unopened) || writer.names_project(source) {
            return None;
        }
        match crate::lockfile::acquire_project_lock_with_policy(
            source,
            crate::LockMode::Headless,
            "",
            recovery,
            1,
            std::time::Duration::ZERO,
        ) {
            Ok(claim) => Some(claim.handle),
            Err(error) => {
                self.0 = State::Current(Err(error.to_string()));
                None
            }
        }
    }

    /// # Errors
    /// Returns the reason why this project has no local log.
    pub fn log(&self) -> Result<&Log, String> {
        let State::Current(result) = &self.0 else {
            return Err("Save the project to record decisions.".into());
        };
        result.as_ref().map_err(Clone::clone)
    }

    /// Publish one local composer command.
    ///
    /// # Errors
    /// Refuses an unavailable log, a stale edit or failed publication.
    pub fn record(
        &mut self,
        writer: &LockfileHandle,
        admission: &BundleWriteAdmission,
        change: Change,
    ) -> Result<(), String> {
        let next = self
            .log()?
            .apply(writer, admission, change, Author::Composer)?;
        self.saved(Ok(next));
        Ok(())
    }

    pub(crate) fn source<'a>(
        &'a self,
        owner: Option<&'a LockfileHandle>,
        same_project: bool,
    ) -> Result<Option<(&'a Log, &'a LockfileHandle)>, String> {
        let result = match &self.0 {
            State::Current(result) => result,
            State::Restoring(result) if same_project => result,
            _ => return Ok(None),
        };
        let log = result.as_ref().map_err(Clone::clone)?;
        let writer = owner.ok_or("The original project is no longer open.")?;
        log.view(writer)?;
        Ok(Some((log, writer)))
    }

    pub(crate) fn saved(&mut self, next: Result<Log, String>) {
        self.0 = State::Current(next);
    }
}
