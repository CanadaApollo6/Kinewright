//! A local session owns its own view of the active job. The directory lock
//! also serializes Blender across editor and headless processes.
use super::{
    Installation,
    files::{check, err},
    preferences::reserve,
};
use kinewright_core::{Analysis, LegacyMediaIdentity};
use kinewright_media::LutStore;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};

static ACTIVE: Mutex<Option<Arc<Running>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Running {
    owner: LegacyMediaIdentity,
    id: u64,
    cancelled: AtomicBool,
    total: AtomicU32,
    done: AtomicU32,
}

/// Progress within the requested frame range, including reused frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub id: u64,
    pub completed: u32,
    pub total: u32,
}

fn active(identity: LegacyMediaIdentity) -> Option<Arc<Running>> {
    ACTIVE
        .lock()
        .ok()?
        .as_ref()
        .filter(|job| job.owner == identity)
        .cloned()
}

/// Only the session that started a job may see it.
#[must_use]
pub fn active_job(identity: LegacyMediaIdentity) -> Option<Progress> {
    let job = active(identity)?;
    let total = job.total.load(Ordering::Acquire);
    Some(Progress {
        id: job.id,
        total,
        completed: job.done.load(Ordering::Relaxed).min(total),
    })
}

/// Request cancellation of this exact job, including its subprocesses.
#[must_use]
pub fn cancel_job(identity: LegacyMediaIdentity, id: u64) -> bool {
    if let Some(job) = active(identity).filter(|job| job.id == id) {
        job.cancelled.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// A synchronous worker reservation. Drop it before publishing the result.
/// The caller also checks the saved path and revision before an edit.
pub struct Job<'a> {
    pub(super) project: PathBuf,
    pub(super) root: PathBuf,
    pub(super) installation: &'a Installation,
    pub(super) analysis: &'a dyn Analysis,
    running: Arc<Running>,
    external: &'a dyn Fn() -> bool,
    _lock: File,
}

impl<'a> Job<'a> {
    /// Reserve a slot in an active, saved local project.
    ///
    /// # Errors
    /// Rejects revoked sessions, cancellation, an installation change or
    /// unapproved installation, an unsaved project, and concurrent jobs.
    pub fn start(
        project: &Path,
        installation: &'a Installation,
        analysis: &'a dyn Analysis,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<Self, String> {
        check(cancelled)?;
        let owner = analysis
            .visual_cache_identity()
            .ok_or("Blender needs a local project.")?;
        let project = project.canonicalize().map_err(err)?;
        if !project.is_file() {
            return Err("Save this project first.".into());
        }
        let root = LutStore::for_project(&project)
            .map_err(err)?
            .root()
            .to_owned();
        let lock = reserve()?;
        if !installation.approved() {
            return Err("Confirm the Blender installation first.".into());
        }
        let running = Arc::new(Running {
            owner,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            cancelled: AtomicBool::new(false),
            total: AtomicU32::new(0),
            done: AtomicU32::new(0),
        });
        let mut active = ACTIVE.lock().map_err(|_| "Blender job list unavailable.")?;
        if active.is_some() {
            return Err("Another Blender job is running.".into());
        }
        *active = Some(Arc::clone(&running));
        drop(active);
        let job = Self {
            project,
            root,
            installation,
            analysis,
            running,
            external: cancelled,
            _lock: lock,
        };
        installation.verify(&|| job.cancelled())?;
        Ok(job)
    }

    pub(super) fn cancelled(&self) -> bool {
        self.running.cancelled.load(Ordering::Acquire) || (self.external)() || self.session_lost()
    }

    pub(super) fn session_lost(&self) -> bool {
        self.analysis.visual_cache_identity() != Some(self.running.owner)
    }

    pub(super) fn check(&self) -> Result<(), String> {
        check(&|| self.cancelled())
    }

    pub(super) fn with_progress<T>(&self, count: u32, render: impl FnOnce() -> T) -> T {
        self.range(count);
        let result = render();
        self.range(0);
        result
    }
    fn range(&self, count: u32) {
        self.running.done.store(0, Ordering::Relaxed);
        self.running.total.store(count, Ordering::Release);
    }
    pub(super) fn progress(&self, count: u32) {
        self.running.done.fetch_max(count, Ordering::Relaxed);
    }
}
impl Drop for Job<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock()
            && active
                .as_ref()
                .is_some_and(|job| Arc::ptr_eq(job, &self.running))
        {
            *active = None;
        }
    }
}
