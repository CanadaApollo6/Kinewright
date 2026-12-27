use super::{Author, Change, History, admission};
use crate::{LockfileHandle, bundle::BundleWriteAdmission, decision_file::Snapshot};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// The validated history observed by a local project writer. A copy holds no lock.
#[derive(Clone, Debug)]
pub struct Log {
    snapshot: Snapshot,
    history: Arc<History>,
}

impl Log {
    /// Reads every event, including retired ones, before making any available.
    ///
    /// # Errors
    /// Refuses unsupported projects, damaged files and unavailable writers.
    pub fn open(owner: &LockfileHandle, admitted: &BundleWriteAdmission) -> Result<Self, String> {
        admission::check(owner, admitted)?;
        let snapshot = Snapshot::read(owner, admitted.raw_bytes())?;
        let history = Arc::new(History::decode(snapshot.body())?);
        Self { snapshot, history }.note_reclaim(owner)
    }

    fn note_reclaim(mut self, owner: &LockfileHandle) -> Result<Self, String> {
        if self.snapshot.is_bound() && self.snapshot.needs_warning(&owner.claim) {
            self.snapshot = self.snapshot.replace(owner, self.snapshot.body())?;
        }
        Ok(self)
    }

    /// The latest local lock notice, kept outside the editorial history.
    #[must_use]
    pub fn warning(&self) -> Option<serde_json::Value> {
        self.snapshot.warning()
    }

    /// Returns the history and its paging token from the same observation.
    ///
    /// # Errors
    /// Refuses a detached log, changed files or lost authority.
    pub fn view(&self, owner: &LockfileHandle) -> Result<(String, Arc<History>), String> {
        self.snapshot.verify(owner)?;
        if !self.snapshot.is_bound() {
            return Err(
                "Decisions are detached. Review them with the decisions reattach command.".into(),
            );
        }
        Ok((self.snapshot.head(), Arc::clone(&self.history)))
    }

    /// Returns all versions for terminal review before explicit reattachment.
    ///
    /// # Errors
    /// Refuses a bound log, changed files or lost authority.
    pub fn detached_history(&self, owner: &LockfileHandle) -> Result<Arc<History>, String> {
        self.snapshot.verify(owner)?;
        if self.snapshot.is_bound() {
            return Err("There are no detached decisions to review.".into());
        }
        Ok(Arc::clone(&self.history))
    }

    fn check_admission(
        &self,
        owner: &LockfileHandle,
        admitted: &BundleWriteAdmission,
    ) -> Result<(), String> {
        admission::check(owner, admitted)?;
        self.snapshot.check_bytes(admitted.raw_bytes())
    }

    /// Publishes one validated change using the host clock and returns the new log.
    ///
    /// # Errors
    /// Refuses a stale project or history, invalid changes and failed writes.
    pub fn apply(
        &self,
        owner: &LockfileHandle,
        admitted: &BundleWriteAdmission,
        change: Change,
        via: Author,
    ) -> Result<Self, String> {
        self.check_admission(owner, admitted)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        let next = self.history.apply(change, via, time.as_secs())?;
        let snapshot = self.snapshot.replace(owner, &next.encode())?;
        Ok(Self {
            snapshot,
            history: Arc::new(next),
        })
    }

    /// Pairs the reviewed, intact history to this project with a fresh identity.
    ///
    /// # Errors
    /// Refuses a bound or changed log, a different project or a failed write.
    pub fn reattach(
        &self,
        owner: &LockfileHandle,
        admitted: &BundleWriteAdmission,
    ) -> Result<Self, String> {
        self.check_admission(owner, admitted)?;
        let snapshot = self.snapshot.reattach(owner)?;
        Ok(Self {
            snapshot,
            history: Arc::clone(&self.history),
        })
    }

    /// Establishes an empty history after the first successful local save.
    ///
    /// # Errors
    /// Refuses to adopt any file already present at the destination.
    pub fn first_save(writer: &LockfileHandle, published: &[u8]) -> Result<Self, String> {
        let snapshot = Snapshot::read(writer, published)?;
        if snapshot.exists() {
            return Err("The saved project already has a decision file.".into());
        }
        Self {
            snapshot,
            history: Arc::default(),
        }
        .note_reclaim(writer)
    }

    /// Pairs a saved timeline to the current history while both owners are held.
    ///
    /// # Errors
    /// Refuses a stale source, an occupied destination or a failed write.
    pub fn after_save(
        &self,
        source: &LockfileHandle,
        writer: &LockfileHandle,
        published: &[u8],
    ) -> Result<Self, String> {
        let fork = source.resolved_identity() != writer.resolved_identity();
        if fork {
            self.snapshot.verify(source)?;
        }
        let snapshot = self.snapshot.after_save(writer, published, fork)?;
        Self {
            snapshot,
            history: Arc::clone(&self.history),
        }
        .note_reclaim(writer)
    }
}

#[cfg(test)]
mod tests;
