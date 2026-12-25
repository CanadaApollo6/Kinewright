use std::{
    collections::HashMap,
    fs,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex, RwLock},
    thread,
    time::SystemTime,
};

use crossbeam_channel::{Receiver, Sender};
use kinewright_core::{ExportCancellation, MediaError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::sha256::FileStamp;

/// A cache keeps the application boundary, including across later reads/writes.
#[derive(Clone)]
pub(crate) struct CacheDirectory {
    data_root: PathBuf,
    relative: PathBuf,
    path: PathBuf,
}
impl CacheDirectory {
    pub(crate) fn new(data_root: &Path, relative: &Path) -> Result<Self, MediaError> {
        let data_root = crate::data_dir::ensure_root(data_root)?;
        let path = crate::data_dir::data_subdirectory(&data_root, relative)?;
        Ok(Self {
            data_root,
            relative: relative.to_path_buf(),
            path,
        })
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn child(&self, name: &str) -> Result<Self, MediaError> {
        Self::new(&self.data_root, &self.relative.join(name))
    }
    pub(crate) fn check(&self) -> Result<(), MediaError> {
        crate::data_dir::data_subdirectory(&self.data_root, &self.relative).map(|_| ())
    }
    pub(crate) fn inventory(&self) -> Result<CacheStats, MediaError> {
        self.check()?;
        inventory_cache_root(&self.path)
    }
    pub(crate) fn clear(&self) -> Result<CacheStats, MediaError> {
        self.check()?;
        clear_cache_root(&self.path)
    }
}
pub(crate) fn cache_root(
    data_dir: &Path,
    family: &str,
    version: u32,
) -> Result<CacheDirectory, MediaError> {
    CacheDirectory::new(data_dir, &Path::new(family).join(format!("v{version}")))
}

pub(crate) fn spawn_worker<J, F>(
    thread_name: &str,
    worker_label: &str,
    jobs: (Sender<J>, Receiver<J>),
    mut process: F,
) -> Result<crate::worker::OwnedWorker<J>, MediaError>
where
    J: Send + 'static,
    F: FnMut(J) -> bool + Send + 'static,
{
    let (sender, jobs) = jobs;
    thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            while let Ok(job) = jobs.recv() {
                if !process(job) {
                    break;
                }
            }
        })
        .map(|thread| crate::worker::OwnedWorker::new(sender, thread))
        .map_err(|error| {
            MediaError::Backend(format!("could not start {worker_label} worker: {error}"))
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MediaPath {
    authority: Option<kinewright_core::LegacyMediaIdentity>,
    path: PathBuf,
}
impl MediaPath {
    fn current(path: &Path) -> Self {
        Self {
            authority: crate::locator::capture()
                .as_ref()
                .map(kinewright_core::LegacyMediaGrant::identity),
            path: path.to_path_buf(),
        }
    }
}

/// Analysis metadata belongs to the requesting authority and source path.
pub(crate) struct StatusReporter<S> {
    states: Arc<RwLock<HashMap<MediaPath, S>>>,
}

impl<S> Clone for StatusReporter<S> {
    fn clone(&self) -> Self {
        Self {
            states: Arc::clone(&self.states),
        }
    }
}

impl<S> StatusReporter<S> {
    pub(crate) fn new() -> Self {
        Self {
            states: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn update(&self, path: &Path, status: S) {
        if let Ok(mut states) = self.states.write() {
            let key = MediaPath::current(path);
            if states.len() >= 4096
                && !states.contains_key(&key)
                && let Some(oldest) = states.keys().next().cloned()
            {
                states.remove(&oldest);
            }
            states.insert(key, status);
        }
    }

    pub(crate) fn read<R>(&self, path: &Path, inspect: impl FnOnce(Option<&S>) -> R) -> Option<R> {
        let states = self.states.read().ok()?;
        Some(inspect(states.get(&MediaPath::current(path))))
    }
    pub(crate) fn change<R>(
        &self,
        path: &Path,
        evictable: impl Fn(&S) -> bool,
        change: impl FnOnce(Option<S>) -> (Option<S>, R),
    ) -> Option<R> {
        let mut states = self.states.write().ok()?;
        let key = MediaPath::current(path);
        let previous = states.remove(&key);
        let (next, result) = change(previous);
        if let Some(next) = next {
            if evictable(&next)
                && states.values().filter(|value| evictable(value)).count() >= 4096
                && let Some(oldest) = states
                    .iter()
                    .find(|(_, value)| evictable(value))
                    .map(|(key, _)| key.clone())
            {
                states.remove(&oldest);
            }
            states.insert(key, next);
        }
        Some(result)
    }

    pub(crate) fn retire(&self, authority: kinewright_core::LegacyMediaIdentity) {
        if let Ok(mut states) = self.states.write() {
            states.retain(|key, _| key.authority != Some(authority));
        }
    }
}

#[cfg(test)]
impl<S: Clone> StatusReporter<S> {
    pub(crate) fn get_or(&self, path: &Path, default: S) -> S {
        self.states
            .read()
            .ok()
            .and_then(|states| states.get(&MediaPath::current(path)).cloned())
            .unwrap_or(default)
    }
}

enum JobState<S> {
    Active(ExportCancellation, S),
    Done(S),
}

impl<S> JobState<S> {
    fn done(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    fn cancel(&self) -> bool {
        if let Self::Active(token, _) = self {
            token.cancel();
            return true;
        }
        false
    }
}

#[derive(Clone)]
pub(crate) struct JobStates<S> {
    entries: StatusReporter<JobState<S>>,
    cancelled: S,
}

impl<S: Clone> JobStates<S> {
    pub(crate) fn new(cancelled: S) -> Self {
        Self {
            entries: StatusReporter::new(),
            cancelled,
        }
    }

    pub(crate) fn start(
        &self,
        path: &Path,
        queued: S,
        complete: impl FnOnce(&S) -> bool,
    ) -> Option<ExportCancellation> {
        self.entries
            .change(path, JobState::done, |previous| {
                let blocked = match &previous {
                    Some(JobState::Active(token, _)) => !token.is_cancelled(),
                    Some(JobState::Done(status)) => complete(status),
                    None => false,
                };
                if blocked {
                    return (previous, None);
                }
                let token = ExportCancellation::default();
                (Some(JobState::Active(token.clone(), queued)), Some(token))
            })
            .flatten()
    }

    pub(crate) fn get_or(&self, path: &Path, default: S) -> S {
        self.entries
            .read(path, |entry| {
                entry.map(|entry| match entry {
                    JobState::Active(token, _) if token.is_cancelled() => self.cancelled.clone(),
                    JobState::Active(_, status) | JobState::Done(status) => status.clone(),
                })
            })
            .flatten()
            .unwrap_or(default)
    }

    fn update_active(
        &self,
        path: &Path,
        token: &ExportCancellation,
        next: impl FnOnce(ExportCancellation) -> JobState<S>,
    ) {
        self.entries
            .change(path, JobState::done, |previous| match previous {
                Some(JobState::Active(current, _)) if &current == token => {
                    (Some(next(current)), ())
                }
                other => (other, ()),
            });
    }

    pub(crate) fn progress(&self, path: &Path, token: &ExportCancellation, status: S) {
        self.update_active(path, token, |current| JobState::Active(current, status));
    }

    pub(crate) fn finish(&self, path: &Path, token: &ExportCancellation, status: S) {
        self.update_active(path, token, |current| {
            JobState::Done(if current.is_cancelled() {
                self.cancelled.clone()
            } else {
                status
            })
        });
    }

    /// Activation can cancel a queued job before the worker observes its revoked grant.
    pub(crate) fn refuse_admission(&self, path: &Path, token: &ExportCancellation, status: S) {
        self.update_active(path, token, |_| JobState::Done(status));
    }

    pub(crate) fn register(&self, path: &Path, status: S) {
        self.entries.change(path, JobState::done, |previous| {
            if let Some(entry) = previous {
                entry.cancel();
            }
            (Some(JobState::Done(status)), ())
        });
    }

    pub(crate) fn cancel(&self, path: &Path) -> bool {
        self.entries
            .read(path, |entry| entry.is_some_and(JobState::cancel))
            .unwrap_or(false)
    }

    pub(crate) fn cancel_all(&self, all_authorities: bool) {
        let authority = crate::locator::capture()
            .as_ref()
            .map(kinewright_core::LegacyMediaGrant::identity);
        if let Ok(entries) = self.entries.states.read() {
            for (key, entry) in entries.iter() {
                if all_authorities || key.authority == authority {
                    entry.cancel();
                }
            }
        }
    }

    pub(crate) fn retire(&self, authority: kinewright_core::LegacyMediaIdentity) {
        if let Ok(mut entries) = self.entries.states.write() {
            entries.retain(|key, entry| {
                if key.authority == Some(authority) {
                    entry.cancel();
                    false
                } else {
                    true
                }
            });
        }
    }
}

/// Cooperative cancellation tokens for one analysis family, keyed by media path.
#[derive(Clone, Default)]
pub(crate) struct CancellationRegistry {
    active: Arc<Mutex<HashMap<MediaPath, ExportCancellation>>>,
}

impl CancellationRegistry {
    /// Start one job unless the same asset is already queued or running.
    #[cfg(test)]
    pub(crate) fn start(&self, path: &Path) -> Option<ExportCancellation> {
        let mut active = self.active.lock().ok()?;
        if active.contains_key(&MediaPath::current(path)) {
            return None;
        }
        let cancellation = ExportCancellation::default();
        active.insert(MediaPath::current(path), cancellation.clone());
        Some(cancellation)
    }

    pub(crate) fn replace(&self, path: &Path) -> Option<ExportCancellation> {
        let mut active = self.active.lock().ok()?;
        let key = MediaPath::current(path);
        if let Some(previous) = active.get(&key) {
            previous.cancel();
        }
        let cancellation = ExportCancellation::default();
        active.insert(key, cancellation.clone());
        Some(cancellation)
    }

    pub(crate) fn cancel(&self, path: &Path) -> bool {
        self.active.lock().is_ok_and(|active| {
            active
                .get(&MediaPath::current(path))
                .is_some_and(|cancellation| {
                    cancellation.cancel();
                    true
                })
        })
    }

    pub(crate) fn cancel_all(&self) {
        let authority = crate::locator::capture()
            .as_ref()
            .map(kinewright_core::LegacyMediaGrant::identity);
        if let Ok(active) = self.active.lock() {
            for (key, cancellation) in active.iter() {
                if key.authority == authority {
                    cancellation.cancel();
                }
            }
        }
    }

    pub(crate) fn shutdown(&self) {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for cancellation in active.values() {
            cancellation.cancel();
        }
    }

    pub(crate) fn retire(&self, authority: kinewright_core::LegacyMediaIdentity) {
        if let Ok(mut active) = self.active.lock() {
            active.retain(|key, cancellation| {
                if key.authority == Some(authority) {
                    cancellation.cancel();
                    false
                } else {
                    true
                }
            });
        }
    }

    pub(crate) fn finish(&self, path: &Path, cancellation: &ExportCancellation) {
        if let Ok(mut active) = self.active.lock()
            && active
                .get(&MediaPath::current(path))
                .is_some_and(|current| current == cancellation)
        {
            active.remove(&MediaPath::current(path));
        }
    }
}

const SOURCE_SAMPLE_BLOCK: usize = 4096;

#[derive(PartialEq, Eq)]
struct SourceStamp {
    metadata: FileStamp,
    sample: [u8; 32],
}

impl SourceStamp {
    /// Everything this compares except the device number, which a restart can
    /// change.
    fn name(&self) -> String {
        let mut name = self.sample.to_vec();
        name.extend(self.metadata.without_device());
        crate::sha256::sha256_bytes(&name)
    }
}

// Timestamp ticks can contain multiple writes. Sample all of a short file,
// or both edges of a larger one. Same-stamp edits confined to the middle of a
// large file remain indistinguishable.
fn sample_source(file: &mut fs::File, length: u64) -> std::io::Result<[u8; 32]> {
    let mut bytes = [0; 2 * SOURCE_SAMPLE_BLOCK];
    let sample_len =
        usize::try_from(length.min(bytes.len() as u64)).expect("the sample fits in the buffer");
    file.rewind()?;
    if length <= bytes.len() as u64 {
        file.read_exact(&mut bytes[..sample_len])?;
    } else {
        let (head, tail) = bytes.split_at_mut(SOURCE_SAMPLE_BLOCK);
        file.read_exact(head)?;
        file.seek(SeekFrom::Start(length - tail.len() as u64))?;
        file.read_exact(tail)?;
    }
    let mut hasher = kinewright_hash::Sha256::new();
    hasher.update(&bytes[..sample_len]);
    Ok(hasher.finalize())
}

/// A name for the file at `path` as it is now, for data derived from it before
/// its content hash is known. It changes when the file does.
pub(crate) fn stamped_name(path: &Path) -> Option<String> {
    let (mut file, _) = crate::sha256::open_regular_file(path).ok()?;
    let metadata = FileStamp::read(&file)
        .ok()
        .filter(FileStamp::supports_digest_reuse)?;
    let sample = sample_source(&mut file, metadata.length).ok()?;
    Some(SourceStamp { metadata, sample }.name())
}

/// A file's content hash, and which file that was. The path may hold another
/// one by the time the hash is used.
pub(crate) struct HashedFile {
    pub(crate) sha256: String,
    /// Its [`stamped_name`] while it was hashed.
    stamped: Option<String>,
}

impl HashedFile {
    pub(crate) fn was_named(&self, stamped: &str) -> bool {
        self.stamped.as_deref() == Some(stamped)
    }
}

/// Worker-local digests bound to the opened file's metadata and sampled bytes.
#[derive(Default)]
pub(crate) struct ContentHashes {
    entries: HashMap<MediaPath, (SourceStamp, String)>,
}

impl ContentHashes {
    pub(crate) fn get(&mut self, path: &Path) -> Result<HashedFile, MediaError> {
        self.get_with_stamp(path, FileStamp::read)
    }

    fn get_with_stamp(
        &mut self,
        path: &Path,
        read_stamp: impl Fn(&fs::File) -> std::io::Result<FileStamp>,
    ) -> Result<HashedFile, MediaError> {
        let (mut file, _) = crate::sha256::open_regular_file(path)?;
        let Some(metadata) = read_stamp(&file)
            .ok()
            .filter(FileStamp::supports_digest_reuse)
        else {
            // Some filesystems do not supply a native ID or change timestamp.
            return Ok(HashedFile {
                sha256: crate::sha256::sha256_file(path)?,
                stamped: None,
            });
        };
        let sample = |file: &mut fs::File| {
            sample_source(file, metadata.length)
                .map_err(|error| cache_error("sample source", &error))
        };
        let before = SourceStamp {
            metadata,
            sample: sample(&mut file)?,
        };
        let key = MediaPath::current(path);
        if let Some((generation, digest)) = self.entries.get(&key)
            && *generation == before
            && read_stamp(&file).is_ok_and(|current| current == metadata)
        {
            return Ok(HashedFile {
                sha256: digest.clone(),
                stamped: Some(before.name()),
            });
        }
        file.rewind()
            .map_err(|error| cache_error("rewind source", &error))?;
        let digest = crate::sha256::hash_reader(&mut file, path)?;
        if metadata
            != read_stamp(&file)
                .map_err(|error| cache_error("inspect source generation", &error))?
            || before.sample != sample(&mut file)?
        {
            return Err(MediaError::Backend(format!(
                "media {} changed while hashing",
                path.display()
            )));
        }
        if self.entries.len() >= 4096
            && !self.entries.contains_key(&key)
            && let Some(evicted) = self.entries.keys().next().cloned()
        {
            self.entries.remove(&evicted);
        }
        let hashed = HashedFile {
            sha256: digest.clone(),
            stamped: Some(before.name()),
        };
        self.entries.insert(key, (before, digest));
        Ok(hashed)
    }
}

/// Counts regular files below one cache family without following symlinks.
/// Cache roots are application-owned, so a symlink is ignored rather than
/// traversed or deleted outside that root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CacheStats {
    pub(crate) file_count: u64,
    pub(crate) bytes: u64,
}

pub(crate) fn inventory_cache_root(root: &Path) -> Result<CacheStats, MediaError> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CacheStats::default());
        }
        Err(error) => return Err(cache_error("inspect cache", &error)),
    };
    if metadata.file_type().is_symlink() {
        return Err(MediaError::Backend(format!(
            "refusing to inspect cache root symlink {}",
            root.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(MediaError::Backend(format!(
            "cache root is not a directory: {}",
            root.display()
        )));
    }
    inventory_cache_dir(root)
}

fn inventory_cache_dir(root: &Path) -> Result<CacheStats, MediaError> {
    let mut stats = CacheStats::default();
    for entry in fs::read_dir(root).map_err(|error| cache_error("scan cache", &error))? {
        let entry = entry.map_err(|error| cache_error("read cache entry", &error))?;
        let file_type = entry
            .file_type()
            .map_err(|error| cache_error("inspect cache entry", &error))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let child = inventory_cache_dir(&entry.path())?;
            stats.file_count = stats.file_count.saturating_add(child.file_count);
            stats.bytes = stats.bytes.saturating_add(child.bytes);
        } else if file_type.is_file() {
            let bytes = entry
                .metadata()
                .map_err(|error| cache_error("inspect cache file", &error))?
                .len();
            stats.file_count = stats.file_count.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(bytes);
        }
    }
    Ok(stats)
}

/// Remove only regular files below the supplied application-owned cache root.
/// Symlinks are deliberately left untouched and never followed. Empty cache
/// subdirectories are removed, while the family root itself is retained so a
/// subsequent worker can recreate files without changing its ownership shape.
pub(crate) fn clear_cache_root(root: &Path) -> Result<CacheStats, MediaError> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CacheStats::default());
        }
        Err(error) => return Err(cache_error("inspect cache", &error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(MediaError::Backend(format!(
            "refusing to clear non-directory cache root {}",
            root.display()
        )));
    }
    clear_cache_dir(root)
}

fn clear_cache_dir(root: &Path) -> Result<CacheStats, MediaError> {
    let mut stats = CacheStats::default();
    for entry in fs::read_dir(root).map_err(|error| cache_error("scan cache", &error))? {
        let entry = entry.map_err(|error| cache_error("read cache entry", &error))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| cache_error("inspect cache entry", &error))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let child = clear_cache_dir(&path)?;
            stats.file_count = stats.file_count.saturating_add(child.file_count);
            stats.bytes = stats.bytes.saturating_add(child.bytes);
            let _ = fs::remove_dir(&path);
        } else if file_type.is_file() {
            let bytes = entry
                .metadata()
                .map_err(|error| cache_error("inspect cache file", &error))?
                .len();
            fs::remove_file(&path).map_err(|error| cache_error("clear cache file", &error))?;
            stats.file_count = stats.file_count.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(bytes);
        }
    }
    Ok(stats)
}

#[derive(Clone, Copy)]
pub(crate) enum TempFileStyle {
    AppendToExtension,
    ReplaceExtension,
}

#[derive(Serialize, Deserialize)]
struct Versioned<S> {
    version: u32,
    #[serde(flatten)]
    stored: S,
}

pub(crate) struct JsonCache {
    root: CacheDirectory,
    version: u32,
    label: &'static str,
    write_label: &'static str,
    temp_file_style: TempFileStyle,
}

impl JsonCache {
    pub(crate) fn new(root: CacheDirectory, version: u32, label: &'static str) -> Self {
        Self {
            root,
            version,
            label,
            write_label: label,
            temp_file_style: TempFileStyle::AppendToExtension,
        }
    }

    pub(crate) fn with_write_options(
        mut self,
        write_label: &'static str,
        temp_file_style: TempFileStyle,
    ) -> Self {
        self.write_label = write_label;
        self.temp_file_style = temp_file_style;
        self
    }

    pub(crate) fn root(&self) -> &Path {
        self.root.path()
    }

    pub(crate) fn path_for(&self, content_sha256: &str, config_key: &str) -> PathBuf {
        cache_path(self.root.path(), content_sha256, config_key, "json")
    }

    pub(crate) fn load<S, P>(
        &self,
        path: &Path,
        restore: impl FnOnce(S) -> Option<P>,
    ) -> Result<Option<P>, MediaError>
    where
        S: DeserializeOwned,
    {
        self.root.check()?;
        let Some(bytes) = read_cache(path, self.label)? else {
            return Ok(None);
        };
        let Ok(entry) = serde_json::from_slice::<Versioned<S>>(&bytes) else {
            return Ok(None);
        };
        if entry.version != self.version {
            return Ok(None);
        }
        Ok(restore(entry.stored))
    }

    pub(crate) fn save<S: Serialize>(&self, path: &Path, stored: &S) -> Result<(), MediaError> {
        self.root.check()?;
        let bytes = serde_json::to_vec(&Versioned {
            version: self.version,
            stored,
        })
        .map_err(|error| {
            MediaError::Backend(format!("could not encode {} cache: {error}", self.label))
        })?;
        atomic_write(path, &bytes, self.write_label, self.temp_file_style)
    }
}

pub(crate) fn cache_path(
    root: &Path,
    content_sha256: &str,
    config_key: &str,
    extension: &str,
) -> PathBuf {
    root.join(format!("{content_sha256}{config_key}.{extension}"))
}

pub(crate) fn read_cache(path: &Path, label: &str) -> Result<Option<Vec<u8>>, MediaError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(cache_error(&format!("read {label}"), &error)),
    }
}

pub(crate) fn atomic_write(
    path: &Path,
    bytes: &[u8],
    label: &str,
    style: TempFileStyle,
) -> Result<(), MediaError> {
    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let extension = match style {
        TempFileStyle::AppendToExtension => path.extension().map_or_else(
            || format!("tmp-{}-{sequence}", std::process::id()),
            |extension| {
                format!(
                    "{}.tmp-{}-{sequence}",
                    extension.to_string_lossy(),
                    std::process::id()
                )
            },
        ),
        TempFileStyle::ReplaceExtension => format!("tmp-{}-{sequence}", std::process::id()),
    };
    let temporary = path.with_extension(extension);
    fs::write(&temporary, bytes).map_err(|error| cache_error(&format!("write {label}"), &error))?;
    if path.exists() {
        fs::remove_file(path).map_err(|error| cache_error(&format!("replace {label}"), &error))?;
    }
    fs::rename(&temporary, path).map_err(|error| cache_error(&format!("commit {label}"), &error))
}

pub(crate) fn trim_cache(
    root: &Path,
    maximum_files: usize,
    maximum_bytes: u64,
) -> Result<(), MediaError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(cache_error("scan visual asset", &error)),
    };
    let mut files = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata.is_file().then(|| {
                (
                    entry.path(),
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    metadata.len(),
                )
            })
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|(_, modified, _)| *modified);
    let mut total_bytes = files.iter().map(|(_, _, bytes)| *bytes).sum::<u64>();
    let mut file_count = files.len();
    for (path, _, bytes) in files {
        if file_count <= maximum_files && total_bytes <= maximum_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            file_count = file_count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }
    Ok(())
}

fn cache_error(action: &str, error: &std::io::Error) -> MediaError {
    MediaError::Backend(format!("could not {action} cache: {error}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn c6a_retire_analysis_cancels_only_inactive_authority() {
        let reporter = super::StatusReporter::new();
        let registry = super::CancellationRegistry::default();
        let origin_a = kinewright_core::MediaSourceOrigin::new_project();
        let a = origin_a.legacy_media().unwrap();
        let origin_b = kinewright_core::MediaSourceOrigin::new_project();
        let b = origin_b.legacy_media().unwrap();
        let path = std::path::Path::new("same-path.wav");
        let token_a = {
            let _scope = crate::locator::LocatorAuthority::enter(&a);
            reporter.update(path, 1);
            registry.start(path).unwrap()
        };
        let token_b = {
            let _scope = crate::locator::LocatorAuthority::enter(&b);
            reporter.update(path, 2);
            registry.start(path).unwrap()
        };
        registry.retire(a.identity());
        reporter.retire(a.identity());
        assert!(token_a.is_cancelled());
        assert!(!token_b.is_cancelled());
        {
            let _scope = crate::locator::LocatorAuthority::enter(&a);
            assert_eq!(reporter.get_or(path, 0), 0);
            assert!(registry.start(path).is_some(), "focus can request again");
        }
        let _scope = crate::locator::LocatorAuthority::enter(&b);
        assert_eq!(reporter.get_or(path, 0), 2);
    }

    use std::fs;

    use super::*;
    use crate::sha256::sha256_file;
    use crate::test_support::TempDirectory;

    #[test]
    fn content_hash_cache_invalidates_when_file_size_changes() {
        let directory = TempDirectory::new("content-hash-stale");
        let path = directory.path("source.bin");
        fs::write(&path, b"first").unwrap();
        let mut hashes = ContentHashes::default();
        let first = hashes.get(&path).unwrap().sha256;
        assert_eq!(first, sha256_file(&path).unwrap());

        fs::write(&path, b"replacement-with-a-different-size").unwrap();
        let second = hashes.get(&path).unwrap().sha256;
        assert_ne!(first, second);
        assert_eq!(second, sha256_file(&path).unwrap());
    }

    #[test]
    fn content_hashes_do_not_trust_same_size_same_mtime_replacement() {
        let directory = TempDirectory::new("content-hash-same-size");
        let path = directory.path("source.bin");
        fs::write(&path, b"first").unwrap();
        let original_modified = fs::metadata(&path).unwrap().modified().unwrap();
        let stamp = crate::sha256::FileStamp::read(&fs::File::open(&path).unwrap()).unwrap();
        assert!(stamp.supports_digest_reuse());
        let mut hashes = ContentHashes::default();
        // Filesystems can report the original change time after the rewrite.
        let first = hashes.get_with_stamp(&path, |_| Ok(stamp)).unwrap().sha256;

        fs::write(&path, b"other").unwrap();
        // Windows refuses set_modified on a read-only File::open.
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(original_modified)
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            original_modified
        );

        let second = hashes.get_with_stamp(&path, |_| Ok(stamp)).unwrap().sha256;
        assert_ne!(first, second);
        assert_eq!(second, sha256_file(&path).unwrap());
    }

    #[test]
    fn content_hashes_recheck_the_end_of_a_file_rewritten_in_one_timestamp_tick() {
        use std::io::{Seek as _, SeekFrom, Write as _};

        let directory = TempDirectory::new("content-hash-same-tick");
        let path = directory.path("source.bin");
        fs::write(&path, [0; 12 * 1024]).unwrap();
        let stamp = crate::sha256::FileStamp::read(&fs::File::open(&path).unwrap()).unwrap();
        assert!(stamp.supports_digest_reuse());
        let mut hashes = ContentHashes::default();
        // Report the same timestamp tick for both reads, independent of the host clock.
        let first = hashes.get_with_stamp(&path, |_| Ok(stamp)).unwrap().sha256;

        let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(&[1]).unwrap();
        drop(file);

        let second = hashes.get_with_stamp(&path, |_| Ok(stamp)).unwrap().sha256;
        assert_ne!(first, second);
        assert_eq!(second, sha256_file(&path).unwrap());
    }

    #[test]
    fn cache_inventory_and_clear_are_scoped_and_idempotent() {
        let directory = TempDirectory::new("cache-scope");
        let root = directory.path("visual-assets/v1");
        fs::create_dir_all(root.join("thumbnails")).unwrap();
        fs::write(root.join("waveform.json"), b"1234").unwrap();
        fs::write(root.join("thumbnails/frame.rgba"), b"567890").unwrap();
        let outside = directory.path("source.mp4");
        fs::write(&outside, b"source").unwrap();

        assert_eq!(
            inventory_cache_root(&root).unwrap(),
            CacheStats {
                file_count: 2,
                bytes: 10,
            }
        );
        assert_eq!(
            clear_cache_root(&root).unwrap(),
            CacheStats {
                file_count: 2,
                bytes: 10,
            }
        );
        assert_eq!(inventory_cache_root(&root).unwrap(), CacheStats::default());
        assert_eq!(clear_cache_root(&root).unwrap(), CacheStats::default());
        assert_eq!(fs::read(&outside).unwrap(), b"source");
        assert!(root.is_dir());
    }

    #[test]
    fn missing_cache_root_is_an_empty_inventory_and_clear() {
        let directory = TempDirectory::new("cache-missing");
        let root = directory.path("does-not-exist/v1");
        assert_eq!(inventory_cache_root(&root).unwrap(), CacheStats::default());
        assert_eq!(clear_cache_root(&root).unwrap(), CacheStats::default());
    }
    #[test]
    fn persistent_cache_refuses_links_at_creation_and_after_its_family_is_replaced() {
        let temp = crate::test_support::TempDirectory::new("cache-boundary");
        let outside = crate::test_support::TempDirectory::new("cache-boundary-outside");
        let data = crate::data_dir::ensure_root(temp.path("data")).unwrap();
        crate::data_dir::directory_link(outside.root(), &data.join("transcripts"));
        assert!(
            matches!(
                cache_root(&data, "transcripts", 4),
                Err(MediaError::DataDirectory(_))
            ),
            "DATA_ROOT_CACHE_LINK_REFUSED_AT_CREATION"
        );
        assert_eq!(fs::read_dir(outside.root()).unwrap().count(), 0);
        // Remove only the fixture's junction/link, never its target.
        #[cfg(unix)]
        fs::remove_file(data.join("transcripts")).unwrap();
        #[cfg(windows)]
        fs::remove_dir(data.join("transcripts")).unwrap();
        let directory = cache_root(&data, "transcripts", 4).unwrap();
        let cache = JsonCache::new(directory.clone(), 4, "fixture");
        let path = cache.path_for("content", "");
        cache
            .save(&path, &serde_json::json!({"payload":"inside"}))
            .unwrap();
        fs::remove_dir_all(data.join("transcripts")).unwrap();
        fs::create_dir(outside.path("v4")).unwrap();
        let outside_file = outside.path("v4/content.json");
        let original = br#"{"version":4,"payload":"outside"}"#;
        fs::write(&outside_file, original).unwrap();
        crate::data_dir::directory_link(outside.root(), &data.join("transcripts"));
        let load = cache.load::<serde_json::Value, _>(&path, Some);
        assert!(
            matches!(load, Err(MediaError::DataDirectory(_))),
            "DATA_ROOT_CACHE_ORIGINAL_BOUNDARY_ON_READ"
        );
        assert!(
            matches!(
                cache.save(&path, &serde_json::json!({"payload":"bad"})),
                Err(MediaError::DataDirectory(_))
            ),
            "DATA_ROOT_CACHE_ORIGINAL_BOUNDARY_ON_WRITE"
        );
        assert!(matches!(
            directory.inventory(),
            Err(MediaError::DataDirectory(_))
        ));
        assert!(matches!(
            directory.clear(),
            Err(MediaError::DataDirectory(_))
        ));
        assert_eq!(
            fs::read(&outside_file).unwrap(),
            original,
            "DATA_ROOT_CACHE_OUTSIDE_BYTES_UNCHANGED"
        );
    }
}
