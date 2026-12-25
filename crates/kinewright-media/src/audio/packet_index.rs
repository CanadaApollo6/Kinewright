//! The number of samples in front of every audio packet of a file.
//!
//! Counting takes one read of the whole file, video included, so it happens
//! once. The analysis that follows an import reads the file anyway and keeps
//! the count ([`Counting`]). It stays on disk beside the other derived data,
//! where other processes and later sessions find it. When it is missing, one
//! reader counts and the others wait for it, except live playback: that starts
//! with the file's timestamps and leaves the counting to a thread.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
    time::{Duration, Instant},
};

use ffmpeg_next as ffmpeg;
use kinewright_core::{AgentCancel, MediaError};
use kinewright_media_input::packet_samples::PacketSamples;

use super::{
    AudioDecoder, ReadOptions, check_cancel,
    sample_clock::{IndexedStream, SampleClock, nearest_sample},
};
use crate::{
    derived_cache::{CacheDirectory, TempFileStyle, atomic_write, cache_path, trim_cache},
    owned_io::{CertifiedSource, LifetimeGuard, ReadAuthority},
};

// Bump for any change to how packets are counted or stored.
const VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"KWPKTS01";
const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// A day of 20 ms packets, or 64 MiB. A file with more is placed by its
/// timestamps.
const MAX_PACKETS: usize = 1 << 22;
/// What the indexes kept in memory may hold together.
const MAX_KEPT_BYTES: u64 = 64 * 1024 * 1024;
/// Packets that may pass before one of them decodes.
const MAX_SILENT_PACKETS: usize = 1 << 12;
/// Entries are allocated, and charged to a certified source, this many at a time.
const GROWTH: usize = 1 << 16;
/// How long live playback waits for a count it has just started. Most files
/// are done by then, and playback holds a second of sound in hand.
const LIVE_WAIT: Duration = Duration::from_millis(100);

/// The sample number at the end of every audio packet, by its byte position.
/// Empty when the packets cannot be counted, so timestamps have to do.
#[derive(Default)]
pub(super) struct PacketIndex(Vec<(u64, i64)>);

impl PacketIndex {
    pub(super) fn bytes(&self) -> u64 {
        std::mem::size_of_val(self.0.as_slice()) as u64
    }

    /// Steady packets repeat their length, so most entries take three bytes.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        push_number(&mut bytes, self.0.len() as u64);
        let (mut position, mut end, mut length) = (0, 0, 0);
        for (next, next_end) in &self.0 {
            let next_length = next_end - end;
            push_number(&mut bytes, next - position);
            push_number(&mut bytes, zigzag(next_length - length));
            (position, end, length) = (*next, *next_end, next_length);
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes.strip_prefix(MAGIC)?;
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
        rest.is_empty().then_some(Self(entries))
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

/// Follows a read through the index until its first frame is placed.
pub(super) struct PacketCursor {
    index: Arc<PacketIndex>,
    at: Option<usize>,
    began: bool,
    _charge: Option<LifetimeGuard>,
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
            at: None,
            began: false,
            _charge: charge,
        })
    }

    /// Note the next packet of the stream after a seek. A packet the index
    /// does not know ends its use.
    pub(super) fn follow(&mut self, position: isize) {
        let position = u64::try_from(position).unwrap_or(u64::MAX);
        let next = if self.began {
            self.at.map(|at| at + 1)
        } else {
            Some(self.index.0.partition_point(|(at, _)| *at < position))
        };
        self.began = true;
        self.at = next.filter(|next| {
            (self.index.0.get(*next)).is_some_and(|(expected, _)| *expected == position)
        });
    }

    /// The sample number just after the last packet noted.
    pub(super) fn end(&self) -> Option<i64> {
        self.index.0.get(self.at?).map(|(_, end)| *end)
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
    /// `None` where the file system cannot tell a changed file.
    pub(super) fn new(
        path: &Path,
        source: Option<&CertifiedSource>,
        content: Option<&str>,
        stream: usize,
    ) -> Option<Self> {
        let (name, path) = if let Some(source) = source {
            (hex(source.identity().source_sha256), None)
        } else {
            let name = crate::derived_cache::stamped_name(path)?;
            (name, Some(path.to_path_buf()))
        };
        Some(Self {
            names: std::iter::once(name)
                .chain(content.map(str::to_owned))
                .collect(),
            path,
            stream,
        })
    }

    fn is(&self, other: &Self) -> bool {
        self.stream == other.stream && self.names.iter().any(|name| other.names.contains(name))
    }

    fn unchanged(&self) -> bool {
        (self.path.as_deref()).is_none_or(|path| {
            crate::derived_cache::stamped_name(path).as_ref() == self.names.first()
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

/// Shared by every reader in the process, whichever engine opened it.
struct Indexes {
    data_dir: Option<PathBuf>,
    kept: Vec<Kept>,
    counting: Vec<Recording>,
}

static INDEXES: Mutex<Indexes> = Mutex::new(Indexes {
    data_dir: None,
    kept: Vec::new(),
    counting: Vec::new(),
});
/// Told whenever a count ends, whether or not it succeeded.
static ENDED: Condvar = Condvar::new();

fn indexes() -> MutexGuard<'static, Indexes> {
    INDEXES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keep indexes under this application data root from now on.
pub(crate) fn keep_in(data_dir: &Path) {
    indexes().data_dir = Some(data_dir.to_path_buf());
}

/// Forget the indexes in memory. Their files go with the derived analysis.
pub(crate) fn forget() {
    indexes().kept.clear();
}

/// What is known about a recording's index.
enum Found {
    Ready(Arc<PacketIndex>),
    /// Someone is counting.
    Busy,
    /// Nobody is, and the caller now has to.
    Missing(Counting),
}

impl Indexes {
    fn directory(&self) -> Option<CacheDirectory> {
        // Asking for a directory creates it, and a data root that has gone
        // must stay gone.
        let data_dir = self.data_dir.as_deref().filter(|path| path.is_dir())?;
        crate::derived::cache_directory(data_dir)
            .and_then(|root| root.child("packet-index"))
            .and_then(|root| root.child(&format!("v{VERSION}")))
            .ok()
    }

    fn keep(&mut self, recording: Recording, index: Arc<PacketIndex>) {
        self.kept.retain(|kept| !kept.recording.is(&recording));
        self.kept.push(Kept { recording, index });
        let mut bytes = self.kept.iter().map(|kept| kept.index.bytes()).sum::<u64>();
        while bytes > MAX_KEPT_BYTES && self.kept.len() > 1 {
            bytes -= self.kept.remove(0).index.bytes();
        }
    }

    fn find(&mut self, recording: &Recording) -> Found {
        if let Some(at) = (self.kept.iter()).position(|kept| kept.recording.is(recording)) {
            let mut kept = self.kept.remove(at);
            let index = Arc::clone(&kept.index);
            let news = (recording.names.iter())
                .filter(|name| !kept.recording.names.contains(name))
                .cloned()
                .collect::<Vec<_>>();
            save(self.directory().as_ref(), &news, recording.stream, &index);
            kept.recording.names.extend(news);
            self.kept.push(kept);
            return Found::Ready(index);
        }
        if (self.counting.iter()).any(|other| other.is(recording)) {
            return Found::Busy;
        }
        let directory = self.directory();
        if let Some(index) = directory.as_ref().and_then(|root| load(root, recording)) {
            let index = Arc::new(index);
            self.keep(recording.clone(), Arc::clone(&index));
            return Found::Ready(index);
        }
        self.counting.push(recording.clone());
        Found::Missing(Counting(recording.clone()))
    }
}

fn file(root: &CacheDirectory, name: &str, stream: usize) -> PathBuf {
    cache_path(root.path(), name, &format!("-{stream}"), "packets")
}

/// A cache that cannot be read is a miss, and the count is made again.
fn load(root: &CacheDirectory, recording: &Recording) -> Option<PacketIndex> {
    let read = |name: &String| {
        let bytes = std::fs::read(file(root, name, recording.stream)).ok()?;
        PacketIndex::decode(&bytes)
    };
    let at = (0..recording.names.len()).find_map(|at| Some((at, read(&recording.names[at])?)));
    let (at, index) = at?;
    let others = (recording.names.iter().enumerate())
        .filter(|(other, name)| *other != at && !file(root, name, recording.stream).exists())
        .map(|(_, name)| name.clone())
        .collect::<Vec<_>>();
    save(Some(root), &others, recording.stream, &index);
    Some(index)
}

/// Sound does not depend on the cache, so a full disk is not an error.
fn save(root: Option<&CacheDirectory>, names: &[String], stream: usize, index: &PacketIndex) {
    let Some(root) = root.filter(|_| !names.is_empty()) else {
        return;
    };
    let bytes = index.encode();
    for name in names {
        let path = file(root, name, stream);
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
pub(super) struct Counting(Recording);

impl Counting {
    fn finish(self, index: PacketIndex) -> Arc<PacketIndex> {
        let index = Arc::new(index);
        if self.0.unchanged() {
            let recording = self.0.clone();
            let root = {
                let mut indexes = indexes();
                indexes.keep(recording.clone(), Arc::clone(&index));
                indexes.directory()
            };
            // Whoever waits needs only the copy in memory.
            drop(self);
            save(root.as_ref(), &recording.names, recording.stream, &index);
        }
        index
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        let mut indexes = indexes();
        if let Some(at) = (indexes.counting.iter()).position(|other| other.is(&self.0)) {
            indexes.counting.remove(at);
        }
        drop(indexes);
        ENDED.notify_all();
    }
}

struct Packet {
    position: u64,
    stamp: Option<i64>,
    samples: Option<u32>,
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
    clock: Option<(SampleClock, i64)>,
    /// `None` once the packets turn out not to be countable.
    ends: Option<Vec<(u64, i64)>>,
}

impl PacketCount {
    /// `None` for a codec whose packets cannot be counted.
    pub(super) fn new(
        counting: Counting,
        source: Option<CertifiedSource>,
        stream: IndexedStream,
        parameters: &ffmpeg::codec::Parameters,
    ) -> Option<Self> {
        let Ok(lengths) = PacketSamples::new(parameters) else {
            counting.finish(PacketIndex::default());
            return None;
        };
        Some(Self {
            counting,
            source,
            charges: Vec::new(),
            stream,
            lengths,
            silent: Vec::new(),
            clock: None,
            ends: Some(Vec::new()),
        })
    }

    pub(super) const fn waits_for_sound(&self) -> bool {
        self.clock.is_none()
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
        self.clock = Some((SampleClock::starting_at(begin, self.stream.rate), decoded));
        for mut packet in silent {
            // The frame has placed these, whatever their own stamps say.
            packet.stamp = None;
            self.number(&packet)?;
        }
        Ok(())
    }

    fn number(&mut self, packet: &Packet) -> Result<(), MediaError> {
        let (Some((clock, decoded)), Some(ends)) = (&mut self.clock, &mut self.ends) else {
            return Ok(());
        };
        let ordered = ends.last().is_none_or(|(last, _)| *last <= packet.position);
        if packet.position == u64::MAX || !ordered || ends.len() == MAX_PACKETS {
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
        // Packets that cannot say how long they are all match the first frame.
        let samples = packet.samples.map_or(*decoded, i64::from);
        let start = clock.place(packet.stamp, usize::try_from(samples).unwrap_or(0));
        ends.push((packet.position, start.saturating_add(samples)));
        Ok(())
    }

    /// The read has passed the last packet, or found no sound it can decode.
    pub(super) fn finish(self) -> Arc<PacketIndex> {
        let ends = self.ends.filter(|_| self.clock.is_some());
        let mut ends = ends.unwrap_or_default();
        ends.shrink_to_fit();
        self.counting.finish(PacketIndex(ends))
    }
}

/// The index of a recording, if it has been counted.
pub(super) fn ready(recording: &Recording) -> Option<Arc<PacketIndex>> {
    let found = indexes().find(recording);
    match found {
        Found::Ready(index) => Some(index),
        Found::Missing(_) | Found::Busy => None,
    }
}

/// The right to count a recording, unless it is counted or someone is at it.
pub(super) fn missing(recording: &Recording) -> Option<Counting> {
    let found = indexes().find(recording);
    match found {
        Found::Missing(counting) => Some(counting),
        Found::Ready(_) | Found::Busy => None,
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

/// The index of a recording, for a reader that has to be exact. It counts the
/// packets itself or waits for whoever is counting. When the file cannot be
/// read to its end, the index is empty and nothing is kept.
pub(super) fn exact(
    path: &Path,
    recording: &Recording,
    options: &ReadOptions<'_>,
) -> Result<Arc<PacketIndex>, MediaError> {
    loop {
        check_wanted(options.cancel.as_ref())?;
        let found = indexes().find(recording);
        match found {
            Found::Ready(index) => return Ok(index),
            Found::Missing(counting) => {
                return count(path, options.source, options.cancel.as_ref(), counting);
            }
            // The timeout is for a cancellation, which wakes nobody.
            Found::Busy => wait(recording, Duration::from_millis(20)),
        }
    }
}

/// The index of a recording, for playback that must not stop. If it is not
/// there yet it is empty, and a thread counts for the next read that asks.
pub(super) fn live(
    path: &Path,
    recording: &Recording,
    options: &ReadOptions<'_>,
) -> Arc<PacketIndex> {
    let found = indexes().find(recording);
    let counting = match found {
        Found::Ready(index) => return index,
        Found::Busy => return Arc::default(),
        Found::Missing(counting) => counting,
    };
    count_in_background(path, options.source.cloned(), counting);
    wait(recording, LIVE_WAIT);
    let indexes = indexes();
    (indexes.kept.iter())
        .find(|kept| kept.recording.is(recording))
        .map_or_else(Arc::default, |kept| Arc::clone(&kept.index))
}

/// Return once nobody is counting this recording, or after `longest`.
fn wait(recording: &Recording, longest: Duration) {
    let until = Instant::now() + longest;
    let mut indexes = indexes();
    while (indexes.counting.iter()).any(|other| other.is(recording)) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        indexes = (ENDED.wait_timeout(indexes, left))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// Nothing waits for this thread. It ends early when the project loses its
/// right to the file.
pub(super) fn count_in_background(
    path: &Path,
    source: Option<CertifiedSource>,
    counting: Counting,
) {
    let path = path.to_path_buf();
    let grant = crate::locator::capture();
    let _ = std::thread::Builder::new()
        .name("kinewright-packets".to_owned())
        .spawn(move || {
            let access = crate::locator::enter_retained(grant.as_ref());
            if access.is_ok() {
                // The next exact read reports what is wrong with the file.
                let _ = count(&path, source.as_ref(), None, counting);
            }
        });
}

fn count(
    path: &Path,
    source: Option<&CertifiedSource>,
    cancel: Option<&Arc<AtomicBool>>,
    counting: Counting,
) -> Result<Arc<PacketIndex>, MediaError> {
    #[cfg(test)]
    tests::note_scan(path);
    let options = ReadOptions {
        source,
        cancel: cancel.cloned(),
        ..ReadOptions::default()
    };
    let mut reader = AudioDecoder::open_with(path, 48_000, 1, 0..u64::MAX, &options)?;
    kinewright_media_input::packet_samples::read_only(&mut reader.input, reader.stream.index);
    reader.count_with(counting, source);
    let index = reader.finish_count(|| check_wanted(cancel))?;
    match index {
        Some(index) => Ok(index),
        // The caller may try again, which a read by timestamps would hide.
        None if reader.input.interrupted() => Err(ReadAuthority::temporarily_unavailable()),
        None => Ok(Arc::default()),
    }
}

#[cfg(test)]
#[path = "packet_index_tests.rs"]
pub(crate) mod tests;
