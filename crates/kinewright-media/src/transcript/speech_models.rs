//! Recognition model downloads the person has approved.
//!
//! Queued recognition never fetches weights by itself: a missing model stops a job at
//! [`TranscriptStatus::AwaitingModel`], and only [`SpeechModels::download`] (one approval, one
//! attempt) or an unattended tool's explicit opt-in reaches the network.
use super::{ExportCancellation, Path, PathBuf, TranscriptStatus};
use crate::recognizer::{self, Error, ModelSpec};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::SystemTime,
};

/// Whether one recognition model is on this computer, and what its download is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechModelState {
    Missing,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    /// The last approved download stopped with this reason. Nothing retries it by itself.
    Failed(String),
    /// File metadata matches. Recognition verifies the contents before use.
    Present,
}

type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);
type Install = Arc<
    dyn Fn(&'static ModelSpec, &Path, &ExportCancellation, Progress<'_>) -> Result<PathBuf, Error>
        + Send
        + Sync,
>;
/// The installed file as last seen: a change means a refused job may try again.
type Stamp = Option<(u64, Option<SystemTime>)>;

struct Download {
    model: &'static ModelSpec,
    cancellation: ExportCancellation,
    downloaded_bytes: u64,
}
#[derive(Default)]
struct Downloads {
    active: Option<Download>,
    failed: Option<(&'static str, String)>,
    installs: u64,
    closed: bool,
    threads: Vec<JoinHandle<()>>,
}
struct Shared {
    data_dir: PathBuf,
    install: Mutex<Install>,
    unattended: AtomicBool,
    downloads: Mutex<Downloads>,
    refused: Mutex<HashMap<String, Stamp>>,
}

/// A handle to one engine's model downloads. Clones share the same downloads.
#[derive(Clone)]
pub struct SpeechModels {
    shared: Arc<Shared>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn provision(
    model: &'static ModelSpec,
    data_dir: &Path,
    cancellation: &ExportCancellation,
    progress: Progress<'_>,
) -> Result<PathBuf, Error> {
    recognizer::provision(model, data_dir, cancellation, progress)
}

impl SpeechModels {
    pub(super) fn new(data_dir: PathBuf) -> Self {
        let install: Install = Arc::new(provision);
        Self {
            shared: Arc::new(Shared {
                data_dir,
                install: Mutex::new(install),
                unattended: AtomicBool::new(false),
                downloads: Mutex::default(),
                refused: Mutex::default(),
            }),
        }
    }

    /// What the person should see for `model`. This reads file metadata only.
    #[must_use]
    pub fn state(&self, model: &'static ModelSpec) -> SpeechModelState {
        let downloads = locked(&self.shared.downloads);
        if let Some(active) = &downloads.active
            && active.model.id == model.id
        {
            return SpeechModelState::Downloading {
                downloaded_bytes: active.downloaded_bytes,
                total_bytes: model.download_bytes(),
            };
        }
        let stamp = self.stamp(model);
        if stamp.is_some_and(|(length, _)| length == model.files[0].bytes)
            && locked(&self.shared.refused).get(model.id) != Some(&stamp)
        {
            return SpeechModelState::Present;
        }
        match &downloads.failed {
            Some((id, reason)) if *id == model.id => SpeechModelState::Failed(reason.clone()),
            _ => SpeechModelState::Missing,
        }
    }

    /// Download `model` after the person approved it. The approval covers this attempt only.
    /// This does nothing while another download is running or the engine is closing.
    pub fn download(&self, model: &'static ModelSpec) {
        let mut downloads = locked(&self.shared.downloads);
        if downloads.closed || downloads.active.is_some() {
            return;
        }
        downloads.failed = None;
        downloads.threads.retain(|thread| !thread.is_finished());
        let cancellation = ExportCancellation::default();
        let worker = self.clone();
        let token = cancellation.clone();
        match std::thread::Builder::new()
            .name("kinewright-speech-model".into())
            .spawn(move || worker.run(model, &token))
        {
            Ok(thread) => {
                downloads.threads.push(thread);
                downloads.active = Some(Download {
                    model,
                    cancellation,
                    downloaded_bytes: 0,
                });
            }
            Err(error) => downloads.failed = Some((model.id, error.to_string())),
        }
    }

    fn run(&self, model: &'static ModelSpec, cancellation: &ExportCancellation) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.install(model, cancellation, &mut |bytes, _| {
                if let Some(active) = &mut locked(&self.shared.downloads).active
                    && active.cancellation == *cancellation
                {
                    active.downloaded_bytes = bytes;
                }
            })
        }))
        .unwrap_or(Err(Error::WorkerPanicked));
        let mut downloads = locked(&self.shared.downloads);
        if result.is_ok() {
            downloads.installs += 1;
        }
        // A cancelled download already left this slot, and its successor may hold it now.
        if downloads
            .active
            .as_ref()
            .is_some_and(|active| active.cancellation == *cancellation)
        {
            downloads.active = None;
            if let Err(error) = result
                && !matches!(error, Error::Cancelled)
            {
                downloads.failed = Some((model.id, error.to_string()));
            }
        }
    }

    /// Stop the running download. Its partial file is removed.
    pub fn cancel(&self) {
        if let Some(active) = locked(&self.shared.downloads).active.take() {
            active.cancellation.cancel();
        }
    }

    /// The model an approved download is fetching now.
    #[must_use]
    pub fn active(&self) -> Option<&'static ModelSpec> {
        locked(&self.shared.downloads)
            .active
            .as_ref()
            .map(|active| active.model)
    }

    /// How many approved downloads finished in this session.
    #[must_use]
    pub fn installs(&self) -> u64 {
        locked(&self.shared.downloads).installs
    }

    /// Let recognition jobs fetch missing models themselves. This is for command-line tools and
    /// opt-in tests whose operator already asked for real recognition, never for the app.
    pub fn allow_unattended_downloads(&self) {
        self.shared.unattended.store(true, Ordering::Release);
    }
    pub(super) fn unattended(&self) -> bool {
        self.shared.unattended.load(Ordering::Acquire)
    }

    pub(super) fn install(
        &self,
        model: &'static ModelSpec,
        cancellation: &ExportCancellation,
        progress: Progress<'_>,
    ) -> Result<PathBuf, Error> {
        let install = Arc::clone(&locked(&self.shared.install));
        install(model, &self.shared.data_dir, cancellation, progress)
    }

    pub(super) fn stamp(&self, model: &ModelSpec) -> Stamp {
        let path = self
            .shared
            .data_dir
            .join("models")
            .join(model.id)
            .join(model.files[0].name);
        let metadata = std::fs::symlink_metadata(path).ok()?;
        metadata
            .is_file()
            .then(|| (metadata.len(), metadata.modified().ok()))
    }

    /// Remember the file a job was refused for. Take `seen` before verifying it, so an
    /// installation that lands during the check still counts as a change.
    pub(super) fn refuse(&self, model: &ModelSpec, seen: Stamp) {
        locked(&self.shared.refused).insert(model.id.into(), seen);
    }

    /// Refine an `AwaitingModel` status: `None` once the weights changed and the job may retry.
    pub(super) fn refine(&self, status: TranscriptStatus) -> Option<TranscriptStatus> {
        let TranscriptStatus::AwaitingModel {
            model_id,
            model_name,
            ..
        } = &status
        else {
            return Some(status);
        };
        let Some(model) = recognizer::model_by_id(model_id) else {
            return Some(status);
        };
        if let SpeechModelState::Downloading {
            downloaded_bytes,
            total_bytes,
        } = self.state(model)
        {
            return Some(TranscriptStatus::DownloadingModel {
                model_name: model_name.clone(),
                downloaded_bytes,
                total_bytes: Some(total_bytes),
            });
        }
        let refused = locked(&self.shared.refused).get(model_id).copied();
        (refused == Some(self.stamp(model))).then_some(status)
    }

    /// Cancel and join the downloads, so no partial file outlives the engine.
    pub(super) fn shutdown(&self) {
        let threads = {
            let mut downloads = locked(&self.shared.downloads);
            downloads.closed = true;
            std::mem::take(&mut downloads.threads)
        };
        self.cancel();
        for thread in threads {
            let _ = thread.join();
        }
    }

    /// Replace the network installer, so a test can approve a download without one.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_test_installer(
        &self,
        install: impl Fn(
            &'static ModelSpec,
            &Path,
            &ExportCancellation,
            &mut dyn FnMut(u64, Option<u64>),
        ) -> Result<PathBuf, Error>
        + Send
        + Sync
        + 'static,
    ) {
        *locked(&self.shared.install) = Arc::new(install);
    }
}
