use crate::project::ProjectSession;
use kinewright_project::{
    LockfileHandle,
    decisions::{Change, History},
};
use std::sync::Arc;

impl ProjectSession {
    fn decision_owner(&self) -> Result<&LockfileHandle, String> {
        if self.is_owned()
            || self.ja1_read_only()
            || self.studio_host_managed()
            || self.sidecar_suspended
            || self.recovery_suspended
        {
            return Err("Decisions require a local project.".into());
        }
        let writer = self
            .sidecar
            .authority
            .as_ref()
            .ok_or("Save the project to record decisions.")?;
        if !self
            .project_path
            .as_deref()
            .is_some_and(|path| writer.names_project(path))
            || !self
                .legacy_media()
                .is_some_and(|grant| grant.check().is_ok())
        {
            return Err("Reopen the project to use decisions.".into());
        }
        Ok(writer)
    }

    pub(crate) fn standing_decisions(&self) -> Result<Arc<History>, String> {
        let owner = self.decision_owner()?;
        self.sidecar
            .decisions
            .log()?
            .view(owner)
            .map(|(_, history)| history)
    }

    pub(crate) fn record_decision(&mut self, change: Change) -> Result<(), String> {
        let owner = self.decision_owner()?.clone();
        self.sidecar
            .decisions
            .record(&owner, &self.source_admission, change)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
