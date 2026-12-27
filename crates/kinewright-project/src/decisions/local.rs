use super::{Author, Change, Log};
use crate::{LockfileHandle, bundle::BundleWriteAdmission};

/// One tab's decisions. Recovery copies and new documents start without a source.
#[derive(Clone, Debug)]
pub struct Local {
    can_load: bool,
    current: Option<Result<Log, String>>,
}

impl Local {
    pub(crate) fn new(can_load: bool, suspended: bool) -> Self {
        Self {
            can_load,
            current: suspended
                .then(|| Err("Sidecar writes are suspended for this project.".into())),
        }
    }

    /// Observe the log only once. A change elsewhere never replaces this tab's view.
    pub fn load(&mut self, writer: &LockfileHandle, admission: &BundleWriteAdmission) {
        if self.can_load && self.current.is_none() && admission.source().is_some() {
            self.current = Some(Log::open(writer, admission));
        }
    }

    pub(crate) fn open_source(
        &mut self,
        writer: &LockfileHandle,
        admission: &BundleWriteAdmission,
        recovery: &std::path::Path,
    ) -> Option<LockfileHandle> {
        let source = admission.source()?;
        if !self.can_load || self.current.is_some() || writer.names_project(source) {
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
                self.current = Some(Err(error.to_string()));
                None
            }
        }
    }

    /// # Errors
    /// Returns the reason why this project has no local log.
    pub fn log(&self) -> Result<&Log, String> {
        self.current
            .as_ref()
            .ok_or("Save the project to record decisions.")?
            .as_ref()
            .map_err(Clone::clone)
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
        self.current = Some(Ok(next));
        Ok(())
    }

    pub(crate) fn source<'a>(
        &'a self,
        owner: Option<&'a LockfileHandle>,
    ) -> Result<Option<(&'a Log, &'a LockfileHandle)>, String> {
        let Some(result) = &self.current else {
            return Ok(None);
        };
        let log = result.as_ref().map_err(Clone::clone)?;
        let writer = owner.ok_or("The original project is no longer open.")?;
        log.view(writer)?;
        Ok(Some((log, writer)))
    }

    pub(crate) fn saved(&mut self, next: Result<Log, String>) {
        self.current = Some(next);
    }
}
