//! The number of samples in front of every audio packet of a file.
//!
//! Counting takes one read of the whole file, video included, so it happens
//! once. The analysis that follows an import reads the file anyway and keeps
//! the count ([`Counting`]). It stays on disk beside the other derived data,
//! where other processes and later sessions find it. When it is missing, one
//! reader counts and the others wait for it, except live playback: that starts
//! counting on a thread. Only frame clips can seek by timestamp in the meantime.
use std::{
    collections::VecDeque,
    fs::File,
    io::Read as _,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
    time::{Duration, Instant},
};

use ffmpeg_next as ffmpeg;
use kinewright_core::{AgentCancel, LegacyMediaGrant, MediaError};
use kinewright_media_input::packet_samples::PacketSamples;

use super::{
    AudioDecoder, ReadOptions, check_cancel,
    positioned::Run,
    sample_clock::{IndexedStream, SampleClock, nearest_sample},
};
use crate::{
    derived_cache::{
        CacheDirectory, HashedFile, TempFileStyle, atomic_write, cache_path, stamped_name,
        trim_cache,
    },
    owned_io::{CertifiedSource, LifetimeGuard},
};

// Bump for any change to how packets are counted or stored.
const VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"KWPKTS01";
const DISPUTED_MAGIC: &[u8; 8] = b"KWPKTE02";
// The edit index uses a separate clock and can record a backward timestamp.
const EDIT_PREFIX: &str = "spectral-v3-";
const STAMPED_MAGIC: &[u8; 8] = b"KWPKTS03";
const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// A day of 20 ms packets, or 64 MiB. Beyond this, an edit seek needs
/// proof that timestamps alone place the sound.
const MAX_PACKETS: usize = 1 << 22;
/// The largest file kept for one recording. The most packets, at more bytes
/// each than a recording of gigabytes needs.
const MAX_STORED_BYTES: u64 = 8 * MAX_PACKETS as u64;
/// What the indexes kept in memory may hold together.
const MAX_KEPT_BYTES: u64 = 64 * 1024 * 1024;
/// Limit packets without a decoded frame or a timestamp past a filled window.
pub(super) const MAX_SILENT_PACKETS: usize = 1 << 12;
/// Entries are allocated, and charged to a certified source, this many at a time.
const GROWTH: usize = 1 << 16;
/// How long live playback waits for a count it has just started. Most files
/// are done by then, and playback holds a second of sound in hand.
const LIVE_WAIT: Duration = Duration::from_millis(100);
/// Files counted in the background at once. Each is read from end to end.
const MAX_WORKERS: usize = 2;

/// The sample number at the end of every audio packet, by its byte position.
/// A long PCM NUT file may instead have verified sample stamps.
#[derive(Default)]
pub(super) struct PacketIndex {
    ends: Vec<(u64, i64)>,
    /// Nonzero only in place of a table, after every stamp matched the edit clock.
    stamped_packets: usize,
    /// First native sample for which two packets can claim the same time.
    pub(super) disputed_from: Option<i64>,
}

impl PacketIndex {
    pub(super) fn is_empty(&self) -> bool {
        self.ends.is_empty() && !self.exact_stamps()
    }

    pub(super) const fn exact_stamps(&self) -> bool {
        self.stamped_packets != 0
    }

    pub(super) fn all_packets_read(&self, sent: usize) -> bool {
        self.disputed_from.is_none()
            && sent > 0
            && (self.ends.len() == sent || self.stamped_packets == sent)
    }

    pub(super) fn bytes(&self) -> u64 {
        std::mem::size_of_val(self.ends.as_slice()) as u64
    }

    /// Steady packets repeat their length, so most entries take three bytes.
    /// `None` for timestamps so absurd that they cannot be told apart.
    fn encode(&self) -> Option<Vec<u8>> {
        if self.exact_stamps() {
            let mut bytes = STAMPED_MAGIC.to_vec();
            push_number(&mut bytes, self.stamped_packets as u64);
            return Some(bytes);
        }
        let mut bytes = if let Some(first) = self.disputed_from {
            let mut header = DISPUTED_MAGIC.to_vec();
            push_number(&mut header, zigzag(first));
            header
        } else {
            MAGIC.to_vec()
        };
        push_number(&mut bytes, self.ends.len() as u64);
        let (mut position, mut end, mut length) = (0, 0, 0);
        for (next, next_end) in &self.ends {
            let next_length = next_end.checked_sub(end)?;
            push_number(&mut bytes, next.checked_sub(position)?);
            push_number(&mut bytes, zigzag(next_length.checked_sub(length)?));
            (position, end, length) = (*next, *next_end, next_length);
        }
        Some(bytes)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if let Some(mut rest) = bytes.strip_prefix(STAMPED_MAGIC) {
            let stamped_packets = usize::try_from(take_number(&mut rest)?).ok()?;
            return (stamped_packets != 0 && rest.is_empty()).then_some(Self {
                stamped_packets,
                ..Self::default()
            });
        }
        let (mut rest, disputed_from) = if let Some(mut rest) = bytes.strip_prefix(DISPUTED_MAGIC) {
            let first = unzigzag(take_number(&mut rest)?);
            (rest, Some(first))
        } else {
            (bytes.strip_prefix(MAGIC)?, None)
        };
        let count = usize::try_from(take_number(&mut rest)?).ok()?;
        if count > MAX_PACKETS || count > rest.len() / 2 {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        let (mut position, mut end, mut length) = (0_u64, 0_i64, 0_i64);
        for _ in 0..count {
            position = position.checked_add(take_number(&mut rest)?)?;
            length = length.checked_add(unzigzag(take_number(&mut rest)?))?;
            end = end.checked_add(length)?;
            entries.push((position, end));
        }
        rest.is_empty().then_some(Self {
            ends: entries,
            stamped_packets: 0,
            disputed_from,
        })
    }
}

fn push_number(bytes: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        bytes.push(number.to_le_bytes()[0] | 0x80);
        number >>= 7;
    }
    bytes.push(number.to_le_bytes()[0]);
}

fn take_number(bytes: &mut &[u8]) -> Option<u64> {
    let mut number = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        number |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(number);
        }
    }
    None
}

const fn zigzag(number: i64) -> u64 {
    ((number << 1) ^ (number >> 63)).cast_unsigned()
}

const fn unzigzag(number: u64) -> i64 {
    (number >> 1).cast_signed() ^ -(number & 1).cast_signed()
}

/// Follows a read through the index by packet position.
pub(super) struct PacketCursor {
    index: Arc<PacketIndex>,
    state: CursorState,
    _charge: Option<LifetimeGuard>,
}

enum CursorState {
    BeforeFirst,
    At(usize),
    Lost,
}

impl PacketCursor {
    pub(super) fn new(
        index: Arc<PacketIndex>,
        source: Option<&CertifiedSource>,
    ) -> Result<Self, MediaError> {
        let charge = source
            .map(|source| source.charge(index.bytes()))
            .transpose()?;
        Ok(Self {
            index,
            state: CursorState::BeforeFirst,
            _charge: charge,
        })
    }

    /// Note the next packet of the stream after a seek. A packet the index
    /// does not know ends its use.
    pub(super) fn follow(&mut self, position: isize) {
        let position = u64::try_from(position).unwrap_or(u64::MAX);
        let ends = &self.index.ends;
        let next = match self.state {
            CursorState::BeforeFirst => ends.partition_point(|(at, _)| *at < position),
            CursorState::At(at) => at + 1,
            CursorState::Lost => return,
        };
        self.state = match ends.get(next) {
            Some(&(expected, _)) if expected == position => CursorState::At(next),
            _ => CursorState::Lost,
        };
    }

    /// The sample number just after the last packet noted.
    pub(super) fn end(&self) -> Option<i64> {
        match self.state {
            CursorState::At(at) => Some(self.index.ends[at].1),
            CursorState::BeforeFirst | CursorState::Lost => None,
        }
    }
}

/// Which recording an index describes, by each name it is known under.
#[derive(Clone)]
pub(super) struct Recording {
    /// The content hash, or for an ordinary file its stamp and sampled edges.
    /// An analysis that has hashed an ordinary file knows both.
    names: Vec<String>,
    path: Option<PathBuf>,
    stream: usize,
}

impl Recording {
    /// `None` where the file system cannot tell a changed file. Make it before
    /// opening the file to read or count: a file that takes its place later has
    /// another name, and [`Self::unchanged`] sees that. The content hash counts only
    /// if it was taken from the file that is there now.
    pub(super) fn new(
        path: &Path,
        source: Option<&CertifiedSource>,
        content: Option<&HashedFile>,
        stream: usize,
    ) -> Option<Self> {
        let (name, path) = if let Some(source) = source {
            (hex(source.identity().source_sha256), None)
        } else {
            (stamped_name(path)?, Some(path.to_path_buf()))
        };
        let content = content
            .filter(|content| content.was_named(&name))
            .map(|content| content.sha256.clone());
        Some(Self {
            names: std::iter::once(name).chain(content).collect(),
            path,
            stream,
        })
    }

    pub(super) fn on_stream(self, stream: usize) -> Self {
        Self { stream, ..self }
    }

    pub(super) fn for_edits(mut self) -> Self {
        for name in &mut self.names {
            name.insert_str(0, EDIT_PREFIX);
        }
        self
    }

    fn is(&self, other: &Self) -> bool {
        self.stream == other.stream && self.names.iter().any(|name| other.names.contains(name))
    }

    /// Whether the path still holds the file it held when this was made.
    pub(super) fn unchanged(&self) -> bool {
        self.path.as_deref().is_none_or(|path| {
            let name = &self.names[0];
            stamped_name(path).as_deref() == Some(name.strip_prefix(EDIT_PREFIX).unwrap_or(name))
        })
    }
}

fn hex(digest: [u8; 32]) -> String {
    use std::fmt::Write as _;
    digest.iter().fold(String::new(), |mut name, byte| {
        let _ = write!(name, "{byte:02x}");
        name
    })
}

struct Kept {
    recording: Recording,
    index: Arc<PacketIndex>,
}

/// A count for a thread to make when it has time.
struct Job {
    path: PathBuf,
    source: Option<CertifiedSource>,
    recording: Recording,
    grant: Option<LegacyMediaGrant>,
}

/// What is known about a recording's index.
pub(super) enum Found {
    Ready(Arc<PacketIndex>),
    /// Someone is counting.
    Busy,
    /// Nobody is. Whoever wants to has to [`Indexes::claim`] it.
    Missing,
}

struct State {
    data_dir: Option<PathBuf>,
    kept: Vec<Kept>,
    counting: Vec<Recording>,
    /// Counts that wait for a thread. An exact reader does not wait for them:
    /// it counts for itself.
    queued: VecDeque<Job>,
    workers: usize,
}

impl State {
    fn is_kept(&self, recording: &Recording) -> bool {
        (self.kept.iter()).any(|kept| kept.recording.is(recording))
    }

    fn is_counting(&self, recording: &Recording) -> bool {
        (self.counting.iter()).any(|other| other.is(recording))
    }

    /// Whether a count that has not ended may still bring the index.
    fn is_coming(&self, recording: &Recording) -> bool {
        !self.is_kept(recording)
            && (self.is_counting(recording)
                || (self.queued.iter()).any(|job| job.recording.is(recording)))
    }

    /// The index in memory, and the names it was not known under before.
    fn take_kept(&mut self, recording: &Recording) -> Option<(Arc<PacketIndex>, Vec<String>)> {
        let at = (self.kept.iter()).position(|kept| kept.recording.is(recording))?;
        let mut kept = self.kept.remove(at);
        let news = (recording.names.iter())
            .filter(|name| !kept.recording.names.contains(name))
            .cloned()
            .collect::<Vec<_>>();
        kept.recording.names.extend(news.iter().cloned());
        let index = Arc::clone(&kept.index);
        self.kept.push(kept);
        Some((index, news))
    }

    fn keep(&mut self, recording: Recording, index: Arc<PacketIndex>) {
        self.kept.retain(|kept| !kept.recording.is(&recording));
        self.kept.push(Kept { recording, index });
        let mut bytes = self.kept.iter().map(|kept| kept.index.bytes()).sum::<u64>();
        while bytes > MAX_KEPT_BYTES && self.kept.len() > 1 {
            bytes -= self.kept.remove(0).index.bytes();
        }
    }
}

/// Shared by every reader in the process, whichever engine opened it. The lock
/// is held only to look and to note: never while the disk is used, nor while a
/// [`Counting`] or a [`Job`] is dropped.
pub(super) struct Indexes {
    state: Mutex<State>,
    /// Told whenever a count ends, whether or not it succeeded.
    ended: Condvar,
}

pub(super) static INDEXES: Indexes = Indexes::new();

/// Keep indexes under this application data root from now on.
pub(crate) fn keep_in(data_dir: &Path) {
    INDEXES.state().data_dir = Some(data_dir.to_path_buf());
}

/// Forget the indexes in memory. Their files go with the derived analysis.
pub(crate) fn forget() {
    INDEXES.state().kept.clear();
}

impl Indexes {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                data_dir: None,
                kept: Vec::new(),
                counting: Vec::new(),
                queued: VecDeque::new(),
                workers: 0,
            }),
            ended: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The index in memory, stored under any name that is new to it.
    fn kept(&self, recording: &Recording) -> Option<Arc<PacketIndex>> {
        let mut state = self.state();
        let (index, news) = state.take_kept(recording)?;
        let data_dir = state.data_dir.clone();
        drop(state);
        if !news.is_empty() {
            save(data_dir.as_deref(), &news, recording.stream, &index);
        }
        Some(index)
    }

    /// Look in memory and then on disk. This claims nothing, so nobody takes a
    /// look for a count.
    pub(super) fn find(&self, recording: &Recording) -> Found {
        if let Some(index) = self.kept(recording) {
            return Found::Ready(index);
        }
        let data_dir = {
            let state = self.state();
            if state.is_counting(recording) {
                return Found::Busy;
            }
            state.data_dir.clone()
        };
        let stored = load(data_dir.as_deref(), recording).map(Arc::new);
        // Others may have looked or counted in the meantime.
        if let Some(index) = self.kept(recording) {
            return Found::Ready(index);
        }
        let mut state = self.state();
        if let Some(index) = stored {
            state.keep(recording.clone(), Arc::clone(&index));
            Found::Ready(index)
        } else if state.is_counting(recording) {
            Found::Busy
        } else {
            Found::Missing
        }
    }

    /// The right to count a recording, unless it was counted since it was
    /// looked for or someone is at it.
    pub(super) fn claim(&'static self, recording: &Recording) -> Option<Counting> {
        let mut state = self.state();
        if state.is_kept(recording) || state.is_counting(recording) {
            return None;
        }
        state.counting.push(recording.clone());
        Some(Counting {
            indexes: self,
            recording: recording.clone(),
        })
    }

    /// The index of a recording, for a reader that has to be exact and has
    /// `found` that much. It counts the packets itself or waits for whoever is
    /// counting. It is empty when the packets cannot be counted, and a read that
    /// fails is an error. The file may have been replaced in the meantime.
    pub(super) fn exact(
        &'static self,
        path: &Path,
        recording: &Recording,
        options: &ReadOptions<'_>,
        mut found: Found,
    ) -> Result<Arc<PacketIndex>, MediaError> {
        loop {
            check_wanted(options.cancel.as_ref())?;
            match found {
                Found::Ready(index) => return Ok(index),
                Found::Missing => {
                    if let Some(counting) = self.claim(recording) {
                        return count(path, options.source, options.cancel.as_ref(), counting);
                    }
                }
                // The timeout is for a cancellation, which wakes nobody.
                Found::Busy => self.wait(recording, Duration::from_millis(20)),
            }
            found = self.find(recording);
        }
    }

    /// The index of a recording, for playback that must not stop. If it does
    /// not come in time it is empty, and a thread counts for the next play.
    pub(super) fn live(
        &'static self,
        path: &Path,
        recording: &Recording,
        source: Option<&CertifiedSource>,
    ) -> Arc<PacketIndex> {
        if let Some(index) = self.start_live(path, recording, source) {
            return index;
        }
        self.wait(recording, LIVE_WAIT);
        self.kept(recording).unwrap_or_default()
    }

    pub(super) fn start_live(
        &'static self,
        path: &Path,
        recording: &Recording,
        source: Option<&CertifiedSource>,
    ) -> Option<Arc<PacketIndex>> {
        match self.find(recording) {
            Found::Ready(index) => return Some(index),
            Found::Busy => {}
            Found::Missing => self.count_soon(path, source, recording, true),
        }
        None
    }

    /// Return once no count of this recording is under way or waiting for a
    /// thread, or after `longest`.
    fn wait(&self, recording: &Recording, longest: Duration) {
        #[cfg(test)]
        tests::reach(tests::Point::Wait);
        let until = Instant::now() + longest;
        let mut state = self.state();
        while state.is_coming(recording) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = (self.ended.wait_timeout(state, left))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Have a thread count a recording. What is being played goes `first`.
    pub(super) fn count_soon(
        &'static self,
        path: &Path,
        source: Option<&CertifiedSource>,
        recording: &Recording,
        first: bool,
    ) {
        let job = Job {
            path: path.to_path_buf(),
            source: source.cloned(),
            recording: recording.clone(),
            grant: crate::locator::capture(),
        };
        // Declared before the lock is taken, so dropped after it is released.
        let _replaced;
        let mut state = self.state();
        if state.is_kept(recording) || state.is_counting(recording) {
            return;
        }
        let queued = (state.queued.iter()).position(|other| other.recording.is(recording));
        if queued.is_some() && !first {
            return;
        }
        _replaced = queued.and_then(|at| state.queued.remove(at));
        if first {
            state.queued.push_front(job);
        } else {
            state.queued.push_back(job);
        }
        if state.workers == MAX_WORKERS {
            return;
        }
        state.workers += 1;
        drop(state);
        let started = std::thread::Builder::new()
            .name("kinewright-packets".to_owned())
            .spawn(|| self.work());
        if started.is_err() {
            let mut state = self.state();
            state.workers -= 1;
            let abandoned = if state.workers == 0 {
                std::mem::take(&mut state.queued)
            } else {
                VecDeque::new()
            };
            drop(state);
            drop(abandoned);
            self.ended.notify_all();
        }
    }

    /// Nothing waits for this thread. It ends when nothing is queued.
    fn work(&'static self) {
        while let Some((job, counting)) = self.next_job() {
            // Whatever goes wrong with one file, the next can still be counted.
            let _ = catch_unwind(AssertUnwindSafe(|| job.run(counting)));
        }
    }

    fn next_job(&'static self) -> Option<(Job, Counting)> {
        // Declared before the lock is taken, so dropped after it is released.
        let mut done = Vec::new();
        let mut state = self.state();
        while let Some(job) = state.queued.pop_front() {
            if state.is_kept(&job.recording) || state.is_counting(&job.recording) {
                done.push(job);
                continue;
            }
            state.counting.push(job.recording.clone());
            let counting = Counting {
                indexes: self,
                recording: job.recording.clone(),
            };
            return Some((job, counting));
        }
        state.workers -= 1;
        None
    }
}

impl Job {
    /// Ends early when the project loses its right to the file.
    fn run(self, counting: Counting) {
        let access = crate::locator::enter_retained(self.grant.as_ref());
        if access.is_ok() && self.recording.unchanged() {
            // The next exact read reports what is wrong with the file.
            let _ = count(&self.path, self.source.as_ref(), None, counting);
        }
    }
}

/// Keep a frame clip's choice of index or timestamps for the entire play.
/// Switching clocks when a count finishes would make the sound jump at a cut.
#[derive(Default)]
pub(crate) struct LiveRun(Mutex<Vec<(Recording, Arc<PacketIndex>)>>);

impl LiveRun {
    pub(super) fn index(
        &self,
        path: &Path,
        recording: &Recording,
        source: Option<&CertifiedSource>,
    ) -> Arc<PacketIndex> {
        let chosen = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier = (chosen().iter())
            .find(|(other, _)| other.is(recording))
            .map(|(_, index)| Arc::clone(index));
        earlier.unwrap_or_else(|| {
            let index = INDEXES.live(path, recording, source);
            chosen().push((recording.clone(), Arc::clone(&index)));
            index
        })
    }
}

/// Where the indexes are stored. This creates the folder, but not a data root
/// that has gone.
fn directory(data_dir: Option<&Path>) -> Option<CacheDirectory> {
    let data_dir = data_dir.filter(|path| path.is_dir())?;
    crate::derived::cache_directory(data_dir)
        .and_then(|root| root.child("packet-index"))
        .and_then(|root| root.child(&format!("v{VERSION}")))
        .ok()
}

fn file(root: &CacheDirectory, name: &str, stream: usize) -> PathBuf {
    cache_path(root.path(), name, &format!("-{stream}"), "packets")
}

/// A cache that cannot be read is a miss, and the count is made again.
fn load(data_dir: Option<&Path>, recording: &Recording) -> Option<PacketIndex> {
    #[cfg(test)]
    tests::reach(tests::Point::Disk);
    let root = directory(data_dir)?;
    let read = |name: &String| read_index(&file(&root, name, recording.stream));
    let at = (0..recording.names.len()).find_map(|at| Some((at, read(&recording.names[at])?)));
    let (at, index) = at?;
    let others = (recording.names.iter().enumerate())
        .filter(|(other, name)| *other != at && !file(&root, name, recording.stream).exists())
        .map(|(_, name)| name.clone())
        .collect::<Vec<_>>();
    if !others.is_empty() {
        save(data_dir, &others, recording.stream, &index);
    }
    Some(index)
}

fn read_index(path: &Path) -> Option<PacketIndex> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_STORED_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    // It may have grown since.
    (File::open(path).ok()?.take(MAX_STORED_BYTES))
        .read_to_end(&mut bytes)
        .ok()?;
    PacketIndex::decode(&bytes)
}

/// Sound does not depend on the cache, so a full disk is not an error.
fn save(data_dir: Option<&Path>, names: &[String], stream: usize, index: &PacketIndex) {
    #[cfg(test)]
    tests::reach(tests::Point::Disk);
    let Some(root) = directory(data_dir) else {
        return;
    };
    let bytes = index.encode();
    let Some(bytes) = bytes.filter(|bytes| bytes.len() as u64 <= MAX_STORED_BYTES) else {
        return;
    };
    for name in names {
        let path = file(&root, name, stream);
        let _ = atomic_write(
            &path,
            &bytes,
            "packet index",
            TempFileStyle::ReplaceExtension,
        );
    }
    let _ = trim_cache(root.path(), MAX_FILES, MAX_FILE_BYTES);
}

/// The right to count one recording. Dropped without a result, it passes to
/// the next reader that asks.
pub(super) struct Counting {
    indexes: &'static Indexes,
    recording: Recording,
}

impl Counting {
    fn finish(self, index: PacketIndex) -> Arc<PacketIndex> {
        let index = Arc::new(index);
        if self.recording.unchanged() {
            let recording = self.recording.clone();
            let data_dir = {
                let mut state = self.indexes.state();
                state.keep(recording.clone(), Arc::clone(&index));
                state.data_dir.clone()
            };
            // Whoever waits needs only the copy in memory.
            drop(self);
            save(
                data_dir.as_deref(),
                &recording.names,
                recording.stream,
                &index,
            );
        }
        index
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        let mut state = self.indexes.state();
        if let Some(at) = (state.counting.iter()).position(|other| other.is(&self.recording)) {
            state.counting.remove(at);
        }
        drop(state);
        self.indexes.ended.notify_all();
    }
}

struct Packet {
    position: u64,
    stamp: Option<i64>,
    samples: Option<u32>,
}

enum PacketClock {
    Playback(SampleClock),
    Edit(Run),
    Ambiguous(i64),
}

/// Numbers packets while a read from the start of the file passes them.
pub(super) struct PacketCount {
    counting: Counting,
    source: Option<CertifiedSource>,
    charges: Vec<LifetimeGuard>,
    stream: IndexedStream,
    lengths: PacketSamples,
    /// Packets that passed before the first one decoded.
    silent: Vec<Packet>,
    /// Set by the first decoded frame, with its length.
    clock: Option<(PacketClock, i64)>,
    /// The decoder turned down a packet before the first frame.
    undecodable: bool,
    /// A mismatch anywhere in the file rules out seeking by timestamp.
    stamped_packets: Option<usize>,
    /// None when the packet table is full or unreliable.
    ends: Option<Vec<(u64, i64)>>,
    #[cfg(test)]
    packet_limit: usize,
}

impl PacketCount {
    pub(super) fn new(
        counting: Counting,
        source: Option<CertifiedSource>,
        stream: IndexedStream,
        parameters: &ffmpeg::codec::Parameters,
    ) -> Result<Self, MediaError> {
        // A decoder is open with these parameters, so nothing is wrong with them.
        let lengths = PacketSamples::new(parameters).map_err(crate::decode::backend)?;
        Ok(Self {
            counting,
            source,
            charges: Vec::new(),
            stream,
            lengths,
            silent: Vec::new(),
            clock: None,
            undecodable: false,
            stamped_packets: None,
            ends: Some(Vec::new()),
            #[cfg(test)]
            packet_limit: MAX_PACKETS,
        })
    }

    pub(super) const fn waits_for_sound(&self) -> bool {
        self.clock.is_none()
    }

    /// The decoder turned a packet down. These are the errors that are about
    /// the packet. After any other the same sound may decode the next time.
    pub(super) fn turned_down(&mut self, error: ffmpeg::Error) {
        self.undecodable = self.waits_for_sound()
            && matches!(
                error,
                ffmpeg::Error::InvalidData
                    | ffmpeg::Error::PatchWelcome
                    | ffmpeg::Error::Other {
                        errno: ffmpeg::error::EINVAL
                    }
            );
    }

    /// Whether the sound does not decode from its start. It then has no count,
    /// and its timestamps are all there is.
    pub(super) const fn is_undecodable(&self) -> bool {
        self.undecodable
    }

    pub(super) fn packet(&mut self, packet: &ffmpeg::Packet) -> Result<(), MediaError> {
        let packet = Packet {
            position: u64::try_from(packet.position()).unwrap_or(u64::MAX),
            stamp: packet.pts().map(|at| {
                nearest_sample(
                    at.saturating_sub(self.stream.start),
                    self.stream.time_base,
                    self.stream.rate,
                )
            }),
            samples: self.lengths.of(packet),
        };
        if self.clock.is_some() {
            return self.number(&packet);
        }
        self.silent.push(packet);
        if self.silent.len() > MAX_SILENT_PACKETS {
            self.silent.clear();
            self.ends = None;
        }
        Ok(())
    }

    /// The read decoded its first frame, which begins at sample `start`.
    pub(super) fn first_frame(
        &mut self,
        start: i64,
        samples: usize,
        rate: u32,
    ) -> Result<(), MediaError> {
        if rate != self.stream.rate {
            self.ends = None;
        }
        let decoded = i64::try_from(samples).unwrap_or(i64::MAX);
        let silent = std::mem::take(&mut self.silent);
        // More sound than the packet says it holds: its length means something
        // else, as with a codec that doubles the sample rate as it decodes.
        if (silent.last())
            .is_some_and(|packet| (packet.samples).is_some_and(|told| i64::from(told) < decoded))
        {
            self.ends = None;
        }
        // Codec delay is trimmed from the front, so work back from the end.
        let length = |packet: &Packet| packet.samples.map_or(decoded, i64::from);
        let before = silent.iter().map(length).sum::<i64>();
        let begin = start.saturating_add(decoded).saturating_sub(before);
        let clock = if self.counting.recording.names[0].starts_with(EDIT_PREFIX) {
            PacketClock::Edit(Run::starting_at(begin, self.stream))
        } else {
            PacketClock::Playback(SampleClock::starting_at(begin, self.stream.rate))
        };
        // Only a single, untrimmed PCM packet can verify its own first stamp.
        let first_matches = self.stream.nut_pcm
            && matches!(clock, PacketClock::Edit(_))
            && matches!(silent.as_slice(), [first] if first.stamp == Some(start)
                && first.samples.map(i64::from) == Some(decoded));
        self.clock = Some((clock, decoded));
        for mut packet in silent {
            // The frame has placed these, whatever their own stamps say.
            packet.stamp = None;
            self.number(&packet)?;
        }
        if first_matches && self.ends.is_some() {
            self.stamped_packets = Some(1);
        }
        Ok(())
    }

    fn number(&mut self, packet: &Packet) -> Result<(), MediaError> {
        let Some((clock, decoded)) = &mut self.clock else {
            return Ok(());
        };
        if self.ends.is_none() && !self.stream.nut_pcm {
            return Ok(());
        }
        // Packets that cannot say how long they are all match the first frame.
        let samples = packet.samples.map_or(*decoded, i64::from);
        let end = match clock {
            PacketClock::Playback(clock) => {
                let start = clock.place(packet.stamp, usize::try_from(samples).unwrap_or(0));
                start.saturating_add(samples)
            }
            PacketClock::Edit(run) => {
                // A packet can move back into the preceding packet. A read
                // ending there may never decode this conflicting packet.
                let next = run.next_sample();
                let Ok(end) = run.advance(packet.stamp, samples) else {
                    *clock = PacketClock::Ambiguous(packet.stamp.unwrap_or(next).min(next));
                    return Ok(());
                };
                if let Some(count) = self.stamped_packets {
                    self.stamped_packets = (packet.samples.is_some()
                        && packet.stamp == Some(end - samples))
                    .then_some(count + 1);
                }
                end
            }
            PacketClock::Ambiguous(first) => {
                if let Some(stamp) = packet.stamp {
                    *first = (*first).min(stamp);
                }
                return Ok(());
            }
        };
        let Some(ends) = &mut self.ends else {
            return Ok(());
        };
        let ordered = ends.last().is_none_or(|(last, _)| *last <= packet.position);
        #[cfg(test)]
        let full = ends.len() == self.packet_limit;
        #[cfg(not(test))]
        let full = ends.len() == MAX_PACKETS;
        let invalid = packet.position == u64::MAX || !ordered;
        if invalid || full {
            if invalid {
                self.stamped_packets = None;
            }
            self.ends = None;
            self.charges.clear();
            return Ok(());
        }
        if ends.len() == ends.capacity() {
            if let Some(source) = &self.source {
                let bytes = GROWTH * std::mem::size_of::<(u64, i64)>();
                self.charges.push(source.charge(bytes as u64)?);
            }
            ends.reserve_exact(GROWTH);
        }
        ends.push((packet.position, end));
        Ok(())
    }

    /// The read has passed the last packet, or found no sound it can decode.
    pub(super) fn finish(self) -> Arc<PacketIndex> {
        let ends = self.ends.filter(|_| self.clock.is_some());
        let mut ends = ends.unwrap_or_default();
        ends.shrink_to_fit();
        let disputed_from = match self.clock {
            Some((PacketClock::Ambiguous(first), _)) => Some(first),
            _ => None,
        };
        let stamped_packets = if ends.is_empty() && disputed_from.is_none() {
            self.stamped_packets.unwrap_or(0)
        } else {
            0
        };
        self.counting.finish(PacketIndex {
            ends,
            stamped_packets,
            disputed_from,
        })
    }
}

/// Stops a reader that waits or counts when whoever asked for it gives up.
pub(super) fn check_wanted(cancel: Option<&Arc<AtomicBool>>) -> Result<(), MediaError> {
    check_cancel(cancel)?;
    if AgentCancel::current().is_some_and(|cancel| cancel.is_cancelled()) {
        return Err(MediaError::Cancelled);
    }
    crate::locator::check()
}

fn count(
    path: &Path,
    source: Option<&CertifiedSource>,
    cancel: Option<&Arc<AtomicBool>>,
    counting: Counting,
) -> Result<Arc<PacketIndex>, MediaError> {
    #[cfg(test)]
    tests::note_scan(path);
    // Playback may hold a decoder of its own for each stream of the source,
    // and one memory limit is set for them all.
    let sound = source
        .map(|source| source.only_audio(counting.recording.stream))
        .transpose()?;
    let source = sound.as_ref();
    let options = ReadOptions {
        source,
        cancel: cancel.cloned(),
        ..ReadOptions::default()
    };
    let mut reader = AudioDecoder::open_with(path, 48_000, 1, 0..u64::MAX, &options)?;
    kinewright_media_input::packet_samples::read_only(&mut reader.input, reader.stream.index);
    reader.count_with(counting, source)?;
    // There is none if FFmpeg stepped over damage. Its timestamps are then all
    // the file has. Whatever else went wrong is an error.
    let index = reader.finish_count(|| check_wanted(cancel))?;
    Ok(index.unwrap_or_default())
}

#[cfg(test)]
#[path = "packet_index_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
pub(super) fn wait_for_background_count(recording: &Recording) {
    INDEXES.wait(recording, Duration::from_secs(60));
    assert!(matches!(INDEXES.find(recording), Found::Ready(_)));
}
