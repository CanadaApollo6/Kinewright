//! Who counts a file's packets, how often, and where the count is kept.
use std::{
    cell::RefCell,
    sync::{
        Barrier,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use super::*;
use crate::{
    audio::decode_audio_peaks,
    derived_cache::ContentHashes,
    owned_io::{CHUNK_BYTES, ReadAuthority},
    test_support::{GeneratedMedia, TempDirectory},
};

/// Every scan made only to count, by file.
static SCANS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(super) fn note_scan(path: &Path) {
    SCANS.lock().unwrap().push(path.to_path_buf());
    let gate = (GATES.lock().unwrap().iter())
        .find(|(gated, _)| gated == path)
        .map(|(_, gate)| Arc::clone(gate));
    if std::thread::current().name() == Some("kinewright-packets")
        && let Some(gate) = gate
    {
        gate.wait();
        gate.wait();
    }
}

/// A thread that is to count one of these files meets the test there twice.
static GATES: Mutex<Vec<(PathBuf, Arc<Barrier>)>> = Mutex::new(Vec::new());

fn gate(path: &Path) -> Arc<Barrier> {
    let gate = Arc::new(Barrier::new(2));
    let gated = (path.to_path_buf(), Arc::clone(&gate));
    GATES.lock().unwrap().push(gated);
    gate
}

/// Moments at which a test can make something else happen on the same thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Point {
    /// The index cache on disk is about to be used.
    Disk,
    /// A reader is about to wait for a count.
    Wait,
    /// A file has just been opened.
    Opened,
    /// A packet is about to be read.
    Packet,
}

type Hook = Box<dyn FnMut(Point)>;
thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(crate) fn reach(point: Point) {
    // Taken out while it runs, so that it can reach points itself.
    if let Some(mut hook) = HOOK.take() {
        hook(point);
        HOOK.set(Some(hook));
    }
}

pub(crate) fn hooked<T>(hook: impl FnMut(Point) + 'static, run: impl FnOnce() -> T) -> T {
    HOOK.set(Some(Box::new(hook)));
    let result = run();
    HOOK.set(None);
    result
}

fn ready(recording: &Recording) -> Option<Arc<PacketIndex>> {
    match INDEXES.find(recording) {
        Found::Ready(index) => Some(index),
        Found::Busy | Found::Missing => None,
    }
}

fn missing(recording: &Recording) -> Option<Counting> {
    assert!(matches!(INDEXES.find(recording), Found::Missing));
    INDEXES.claim(recording)
}

pub(in crate::audio) fn exact(
    path: &Path,
    recording: &Recording,
    options: &ReadOptions<'_>,
) -> Result<Arc<PacketIndex>, MediaError> {
    INDEXES.exact(path, recording, options, INDEXES.find(recording))
}

/// Indexes of its own, as another process would have.
fn session(data_dir: Option<&Path>) -> &'static Indexes {
    let session = Box::leak(Box::new(Indexes::new()));
    session.state().data_dir = data_dir.map(Path::to_path_buf);
    session
}

fn hashed(path: &Path) -> HashedFile {
    ContentHashes::default().get(path).unwrap()
}

pub(crate) fn scans(path: &Path) -> usize {
    (SCANS.lock().unwrap().iter())
        .filter(|scanned| *scanned == path)
        .count()
}

/// A recording whose bytes no other test has, so that its count is its own.
fn recording(title: &str, seconds: u32) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let sound = format!("aevalsrc=exprs=0.3*sin(2*PI*(150*t+20*t*t)):s=48000:d={seconds}");
    let title = format!("title={title}");
    GeneratedMedia::ffmpeg(
        "packet-index",
        &[
            "-f",
            "lavfi",
            "-i",
            &sound,
            "-c:a",
            "pcm_s16le",
            "-metadata",
            &title,
        ],
        "mkv",
    )
}

pub(in crate::audio) fn named(path: &Path, source: Option<&CertifiedSource>) -> Recording {
    let opened = AudioDecoder::open_with_source(path, 48_000, 1, 0, 1, source).unwrap();
    Recording::new(path, source, None, opened.stream.index).unwrap()
}

fn read(path: &Path, from: u64, options: &ReadOptions<'_>) -> Result<Vec<f32>, MediaError> {
    let mut decoder = AudioDecoder::open_with(path, 48_000, 1, from..from + 4_800, options)?;
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.next_chunk()? {
        samples.extend(chunk);
    }
    Ok(samples)
}

/// What a read from the start has at `from`.
fn in_context(path: &Path, from: u64) -> Vec<f32> {
    let mut decoder = AudioDecoder::open(path, 48_000, 1, 0, from + 4_800).unwrap();
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        samples.extend(chunk);
    }
    samples.split_off(usize::try_from(from).unwrap())
}

/// The memory that the decoders of a source may hold.
struct Room {
    now: Arc<AtomicU64>,
    most: Arc<AtomicU64>,
    most_allowed: Arc<AtomicU64>,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            now: Arc::default(),
            most: Arc::default(),
            most_allowed: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }
}

struct Held(Arc<AtomicU64>, u64);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

impl Room {
    fn reserve(&self) -> Arc<crate::owned_io::CursorReservation> {
        let (now, most) = (Arc::clone(&self.now), Arc::clone(&self.most));
        let most_allowed = Arc::clone(&self.most_allowed);
        Arc::new(move |bytes| {
            let held = now.fetch_add(bytes, Ordering::AcqRel) + bytes;
            let guard = Held(Arc::clone(&now), bytes);
            if held > most_allowed.load(Ordering::Acquire) {
                return Err("no room".to_owned());
            }
            most.fetch_max(held, Ordering::AcqRel);
            Ok(Arc::new(guard) as LifetimeGuard)
        })
    }
}

pub(crate) fn certify(
    path: &Path,
    reserve: Arc<crate::owned_io::CursorReservation>,
) -> CertifiedSource {
    let digest = |bytes: &[u8]| {
        let mut hash = kinewright_hash::Sha256::new();
        hash.update(bytes);
        hash.finalize()
    };
    let bytes = std::fs::read(path).unwrap();
    let chunks: Arc<[[u8; 32]]> = bytes.chunks(CHUNK_BYTES).map(digest).collect();
    CertifiedSource::verify(
        std::fs::File::open(path).unwrap(),
        digest(&bytes),
        bytes.len() as u64,
        digest(chunks.as_flattened()),
        chunks,
        Arc::new(()),
        reserve,
    )
    .unwrap()
}

#[test]
fn an_imported_recording_is_never_scanned_again() {
    let file = recording("import", 6);
    let end = kinewright_core::TimeCode(180);
    let fps = kinewright_core::Rational::new(30, 1).unwrap();
    decode_audio_peaks(file.path(), &hashed(file.path()), fps, end, 16_000, 64).unwrap();

    let found = ready(&named(file.path(), None)).expect("the import counted the packets");
    assert!(!found.ends.is_empty());
    let from = 3 * 48_000 + 1;
    let run = LiveRun::default();
    let live = ReadOptions {
        live: Some(&run),
        ..ReadOptions::default()
    };
    let whole = in_context(file.path(), from);
    assert_eq!(read(file.path(), from, &live).unwrap(), whole);
    assert_eq!(
        read(file.path(), from, &ReadOptions::default()).unwrap(),
        whole
    );
    assert_eq!(scans(file.path()), 0);
}

#[test]
fn another_session_finds_the_count_on_disk() {
    let file = recording("sessions", 6);
    let mut name = named(file.path(), None);
    let index = exact(file.path(), &name, &ReadOptions::default()).unwrap();
    let data = TempDirectory::new("packet-index");
    let session = || session(Some(data.root()));
    let stored = |name: &str| {
        let root = directory(Some(data.root())).unwrap();
        super::file(&root, name, 0)
    };
    name.names.push("5e551045".to_owned());
    save(Some(data.root()), &name.names, name.stream, &index);

    for known in 0..2 {
        // A reader knows the file by its stamp, an analysis by its content.
        let name = Recording {
            names: vec![name.names[known].clone()],
            ..name.clone()
        };
        let Found::Ready(found) = session().find(&name) else {
            panic!("the count is on disk");
        };
        assert_eq!(found.ends, index.ends);
        let other_stream = Recording { stream: 7, ..name };
        assert!(matches!(session().find(&other_stream), Found::Missing));
    }
    let stored = stored(&name.names[0]);
    let bytes = std::fs::read(&stored).unwrap();
    for damaged in [&bytes[..bytes.len() - 1], &bytes[1..], &[]] {
        std::fs::write(&stored, damaged).unwrap();
        let name = Recording {
            names: vec![name.names[0].clone()],
            ..name.clone()
        };
        assert!(matches!(session().find(&name), Found::Missing));
    }
    let root = crate::derived::cache_directory(data.root()).unwrap();
    root.clear().unwrap();
    assert!(matches!(session().find(&name), Found::Missing));
}

#[test]
fn a_changed_file_has_another_name() {
    let file = recording("changed", 2);
    let before = named(file.path(), None);
    assert!(before.unchanged());
    let mut bytes = std::fs::read(file.path()).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(file.path(), bytes).unwrap();
    assert!(!before.unchanged());
}

#[test]
fn one_scan_serves_every_reader() {
    let file = recording("readers", 20);
    let from = 11 * 48_000 + 1;
    let whole = in_context(file.path(), from);
    let start = Barrier::new(4);
    std::thread::scope(|threads| {
        for _ in 0..4 {
            threads.spawn(|| {
                start.wait();
                let part = read(file.path(), from, &ReadOptions::default()).unwrap();
                assert_eq!(part, whole);
            });
        }
    });
    assert_eq!(scans(file.path()), 1);
}

#[test]
fn a_waiting_reader_can_give_up_or_take_over() {
    let file = recording("take-over", 6);
    let name = named(file.path(), None);
    let from = 3 * 48_000 + 1;
    let whole = in_context(file.path(), from);
    let counting = missing(&name).unwrap();
    std::thread::scope(|threads| {
        let cancel = Arc::new(AtomicBool::new(false));
        let options = ReadOptions {
            cancel: Some(Arc::clone(&cancel)),
            ..ReadOptions::default()
        };
        let agent = AgentCancel::default();
        let path = file.path();
        let exported = threads.spawn(move || read(path, from, &options));
        let asked = threads.spawn({
            let agent = agent.clone();
            let path = file.path();
            move || agent.scope(|| read(path, from, &ReadOptions::default()))
        });
        cancel.store(true, Ordering::Release);
        agent.cancel();
        assert!(matches!(
            exported.join().unwrap(),
            Err(MediaError::Cancelled)
        ));
        assert!(matches!(asked.join().unwrap(), Err(MediaError::Cancelled)));

        let patient = threads.spawn(|| read(file.path(), from, &ReadOptions::default()));
        // Whoever was counting gives up, and the reader does it instead.
        drop(counting);
        assert_eq!(patient.join().unwrap().unwrap(), whole);
    });
    assert_eq!(scans(file.path()), 1);
}

#[test]
fn a_cancelled_count_is_not_kept() {
    let file = recording("cancelled", 6);
    let name = named(file.path(), None);
    let mut reader = AudioDecoder::open(file.path(), 48_000, 1, 0, u64::MAX).unwrap();
    reader.count_with(missing(&name).unwrap(), None).unwrap();
    let steps = AtomicUsize::new(0);
    let stopped = reader.finish_count(|| match steps.fetch_add(1, Ordering::Relaxed) {
        0..20 => Ok(()),
        _ => Err(MediaError::Cancelled),
    });
    assert!(matches!(stopped, Err(MediaError::Cancelled)));
    drop(reader);
    assert!(ready(&name).is_none());
}

#[test]
fn live_playback_starts_before_the_count_and_is_exact_after_it() {
    let file = recording("live", 6);
    let name = named(file.path(), None);
    let from = 3 * 48_000 + 1;
    let run = LiveRun::default();
    let live = ReadOptions {
        live: Some(&run),
        ..ReadOptions::default()
    };
    let counting = missing(&name).unwrap();
    // Would never return if it waited for the end, because nobody is counting.
    assert_eq!(read(file.path(), from, &live).unwrap().len(), 4_800);
    drop(counting);

    let run = LiveRun::default();
    let live = ReadOptions {
        live: Some(&run),
        ..ReadOptions::default()
    };
    read(file.path(), from, &live).unwrap();
    INDEXES.wait(&name, Duration::from_secs(60));
    let run = LiveRun::default();
    let live = ReadOptions {
        live: Some(&run),
        ..ReadOptions::default()
    };
    let part = read(file.path(), from, &live).unwrap();
    assert_eq!(part, in_context(file.path(), from));
    assert_eq!(scans(file.path()), 1);
}

/// One read that fails for a moment must not leave a wrong count behind.
#[test]
fn a_count_with_a_failed_read_is_not_kept() {
    let file = recording("failed-read", 6);
    let plain = named(file.path(), None);
    let right = exact(file.path(), &plain, &ReadOptions::default()).unwrap();
    let mut refused = 0;
    for failing in (1..400).step_by(9) {
        let checks = Arc::new(AtomicUsize::new(usize::MAX / 2));
        let origin = kinewright_core::MediaSourceOrigin::new_project();
        let left = Arc::clone(&checks);
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "failed-read".into(),
            Arc::new(move || match left.fetch_sub(1, Ordering::AcqRel) {
                1 => Err(ReadAuthority::temporarily_unavailable()),
                _ => Ok(()),
            }),
        );
        let source = certify(file.path(), Arc::new(|_| Ok(Arc::new(()) as LifetimeGuard)))
            .with_read_authority(authority)
            .unwrap();
        let name = named(file.path(), Some(&source));
        let options = ReadOptions {
            source: Some(&source),
            ..ReadOptions::default()
        };
        checks.store(failing, Ordering::Release);
        let counted = exact(file.path(), &name, &options);
        checks.store(usize::MAX / 2, Ordering::Release);
        if let Some(kept) = ready(&name) {
            assert!(
                kept.ends == right.ends,
                "kept a wrong count after check {failing}"
            );
        } else {
            assert!(counted.is_err(), "check {failing}");
            refused += 1;
        }
        INDEXES
            .state()
            .kept
            .retain(|kept| !kept.recording.is(&name));
    }
    assert!(refused > 0, "no read failed during a count");
}

#[test]
fn a_damaged_file_is_not_counted() {
    let file = recording("damaged", 30);
    let source = certify(file.path(), Arc::new(|_| Ok(Arc::new(()) as LifetimeGuard)));
    let name = named(file.path(), Some(&source));
    let mut bytes = std::fs::read(file.path()).unwrap();
    assert!(bytes.len() > 2 * CHUNK_BYTES);
    let late = bytes.len() - 1_000;
    bytes[late] ^= 1;
    std::fs::write(file.path(), bytes).unwrap();
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    assert!(exact(file.path(), &name, &options).is_err());
    assert!(ready(&name).is_none());
}

/// A source's memory limit holds one decoder, so counting must not need two.
#[test]
fn counting_and_reading_never_hold_two_decoders() {
    let file = recording("memory", 6);
    let room = Room::default();
    let source = certify(file.path(), room.reserve());
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    let mut peaks = [0, 0];
    for peak in &mut peaks {
        room.most.store(0, Ordering::Release);
        read(file.path(), 3 * 48_000 + 1, &options).unwrap();
        *peak = room.most.load(Ordering::Acquire);
    }
    let growth = (GROWTH * std::mem::size_of::<(u64, i64)>()) as u64;
    let [counting, counted] = peaks;
    assert!(counted > 0);
    assert!(counting <= counted + growth, "{counting} after {counted}");
}

#[test]
fn a_file_of_tiny_packets_does_not_grow_its_count_for_ever() {
    let file = recording("tiny", 1);
    let mut reader = AudioDecoder::open(file.path(), 48_000, 1, 0, u64::MAX).unwrap();
    reader
        .count_with(missing(&named(file.path(), None)).unwrap(), None)
        .unwrap();
    let mut count = reader.count.take().unwrap();
    count.first_frame(0, 1, 48_000).unwrap();
    count.ends = Some(vec![(0, 0); MAX_PACKETS]);
    let packet = Packet {
        position: 1,
        stamp: None,
        samples: Some(1),
    };
    count.number(&packet).unwrap();
    assert!(count.ends.is_none());
}

/// Two clocks that part slowly must not make the count jump once they are
/// 100 ms apart, or a cut there would repeat or drop that much sound.
#[test]
fn a_drifting_clock_is_followed_without_a_jump() {
    for (title, drift) in [("fast", "1.0008"), ("slow", "0.9992")] {
        let steady = recording(title, 160);
        let filter = format!("setts=ts=TS*{drift}");
        let arguments = [
            "-i",
            steady.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            &filter,
        ];
        let drifting = GeneratedMedia::ffmpeg("packet-drift", &arguments, "mkv");
        let name = named(drifting.path(), None);
        let index = exact(drifting.path(), &name, &ReadOptions::default()).unwrap();
        let ends = index.ends.iter().map(|(_, end)| *end).collect::<Vec<_>>();
        let packet = ends[0];
        let moves = (ends.windows(2))
            .map(|pair| pair[1] - pair[0] - packet)
            .take(ends.len() - 2)
            .collect::<Vec<_>>();
        assert!(moves.iter().all(|step| step.abs() <= packet / 1_000 + 1));
        // 128 ms apart at the end, and the count stays within 100 ms.
        let followed = moves.iter().sum::<i64>().abs();
        assert!((1_000..1_800).contains(&followed), "{title}: {followed}");
        for from in [120, 140, 155].map(|second| second * 48_000 + 1) {
            let part = read(drifting.path(), from, &ReadOptions::default()).unwrap();
            assert_eq!(part.len(), 4_800, "{title} at {from}");
        }
    }
}

#[test]
fn the_disk_is_never_used_under_the_lock() {
    let file = recording("lock", 2);
    let name = named(file.path(), None);
    let index = exact(file.path(), &name, &ReadOptions::default()).unwrap();
    let data = TempDirectory::new("packet-index-lock");
    let session = session(Some(data.root()));
    let used = Arc::new(AtomicUsize::new(0));
    let hook = {
        let used = Arc::clone(&used);
        move |point| {
            assert_eq!(point, Point::Disk);
            // Nobody else knows this session.
            assert!(session.state.try_lock().is_ok(), "the lock is held");
            used.fetch_add(1, Ordering::AcqRel);
        }
    };
    hooked(hook, || {
        assert!(matches!(session.find(&name), Found::Missing));
        session.claim(&name).unwrap().finish(PacketIndex {
            ends: index.ends.clone(),
            disputed_from: index.disputed_from,
            ..PacketIndex::default()
        });
        let mut renamed = name.clone();
        renamed.names.push("1ock".to_owned());
        assert!(matches!(session.find(&renamed), Found::Ready(_)));
        session.state().kept.clear();
        assert!(matches!(session.find(&renamed), Found::Ready(_)));
    });
    assert_eq!(used.load(Ordering::Acquire), 4);
}

#[test]
fn a_stored_count_of_any_size_is_not_read() {
    let data = TempDirectory::new("packet-index-size");
    let name = Recording {
        names: vec!["5123".to_owned()],
        path: None,
        stream: 0,
    };
    let stored = super::file(&directory(Some(data.root())).unwrap(), "5123", 0);
    // Numbers may be written longer than they need to be.
    let long = |number: u8| [&[number | 0x80][..], &[0x80; 8], &[0]].concat();
    let store = |entries: u32| {
        let mut bytes = MAGIC.to_vec();
        push_number(&mut bytes, u64::from(entries));
        bytes.extend([long(1), long(0)].concat().repeat(entries as usize));
        std::fs::write(&stored, &bytes).unwrap();
        bytes.len() as u64
    };
    assert!(store(1_000) < MAX_STORED_BYTES);
    let session = session(Some(data.root()));
    assert!(matches!(session.find(&name), Found::Ready(index) if index.ends.len() == 1_000));
    session.state().kept.clear();
    assert!(store(1_700_000) > MAX_STORED_BYTES);
    assert!(matches!(session.find(&name), Found::Missing));
}

/// Somebody who looks at the same time must not take the look for a count.
#[test]
fn looking_for_a_count_does_not_claim_it() {
    let file = recording("look", 6);
    let name = named(file.path(), None);
    let used = Arc::new(Mutex::new(Vec::new()));
    let hook = {
        let (name, used) = (name.clone(), Arc::clone(&used));
        move |point| {
            if point == Point::Disk {
                used.lock().unwrap().push(INDEXES.claim(&name).is_some());
            }
        }
    };
    hooked(hook, || {
        read(file.path(), 3 * 48_000 + 1, &ReadOptions::default()).unwrap();
    });
    // One look, during which another could have claimed it, and one save.
    assert_eq!(*used.lock().unwrap(), [true, false]);
    assert_eq!(scans(file.path()), 1);
}

#[test]
fn live_playback_waits_for_a_count_that_someone_else_makes() {
    let file = recording("busy", 6);
    let name = named(file.path(), None);
    let mut counting = missing(&name);
    let path = file.path().to_path_buf();
    let hook = move |point| {
        if point == Point::Wait
            && let Some(counting) = counting.take()
        {
            count(&path, None, None, counting).unwrap();
        }
    };
    let index = hooked(hook, || LiveRun::default().index(file.path(), &name, None));
    assert!(!index.ends.is_empty());
}

/// Both halves of a split clip have to be placed the same way.
#[test]
fn a_count_that_ends_during_playback_is_used_from_the_next_play() {
    use kinewright_core::TimeCode;

    crate::initialize_ffmpeg().unwrap();
    let late = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/seek/late-packets-opus-music.webm");
    let copy = ["-i", late.to_str().unwrap(), "-c", "copy"];
    let file = GeneratedMedia::ffmpeg("packet-index-run", &copy, "webm");
    let name = named(file.path(), None);
    let asset = crate::decode::probe_path(file.path(), kinewright_core::AssetId(1)).unwrap();
    let one_second = |asset: &kinewright_core::MediaAsset| {
        TimeCode(i64::from(asset.fps.numerator() / asset.fps.denominator()))
    };
    let second = one_second(&asset);
    let whole = crate::test_support::single_clip_document(asset);
    // The third second of the file, then the fourth, or only one of them.
    let document = |seconds: std::ops::Range<i64>| {
        let mut document = whole.clone();
        let clip = document.tracks[0].clips.pop().unwrap();
        for (at, from) in seconds.clone().enumerate() {
            let at = i64::try_from(at).unwrap();
            document.tracks[0].clips.push(kinewright_core::Clip {
                id: kinewright_core::ClipId(u64::try_from(at).unwrap() + 1),
                source_range: TimeCode(from * second.0)..TimeCode((from + 1) * second.0),
                timeline_start: TimeCode(at * second.0),
                ..clip.clone()
            });
        }
        document.duration = TimeCode((seconds.end - seconds.start) * second.0);
        document
    };
    let play = |seconds| {
        crate::audio::AudioMixer::open(&document(seconds), TimeCode::ZERO, 48_000, 2, None).unwrap()
    };

    let counting = missing(&name).unwrap();
    let by_stamps = play(3..4).render_remaining().unwrap();
    let mut playing = play(2..4);
    let mut first = Vec::new();
    while first.len() < 48_000 {
        first.extend(playing.next_chunk().unwrap().unwrap());
    }
    let index = count(file.path(), None, None, counting).unwrap();
    assert!(!index.ends.is_empty());
    first.extend(playing.render_remaining().unwrap());
    let exact = play(3..4).render_remaining().unwrap();
    assert!(by_stamps != exact, "the stamps of this file are off");
    assert_eq!(by_stamps.len(), 96_000);
    assert!(
        first[96_000..] == by_stamps,
        "the clips are placed differently"
    );
    let next = play(2..4).render_remaining().unwrap();
    assert!(next[96_000..] == exact, "the next play is exact");
}

/// Read a file to its end the way an analysis does.
fn analyse(path: &Path, content: &HashedFile) {
    let mut decoder = AudioDecoder::open_counting(path, content, 16_000, u64::MAX, None).unwrap();
    while decoder.next_chunk().unwrap().is_some() {}
    decoder.finish_packets(|| Ok(())).unwrap();
}

#[test]
fn a_file_replaced_after_it_was_hashed_is_not_counted_as_the_old_one() {
    let (old, new) = (recording("hashed", 6), recording("unhashed", 4));
    let content = hashed(old.path());
    std::fs::rename(new.path(), old.path()).unwrap();
    analyse(old.path(), &content);
    let old_content = Recording {
        names: vec![content.sha256.clone()],
        path: None,
        stream: 0,
    };
    assert!(
        ready(&old_content).is_none(),
        "the old file has the new count"
    );
    let now = ready(&named(old.path(), None)).expect("the new file was counted");
    assert!((now.ends.last().unwrap().1 - 4 * 48_000).abs() < 1_000);

    // An unchanged file is known by its content too.
    let content = hashed(old.path());
    let known = Recording::new(old.path(), None, Some(&content), 0).unwrap();
    assert_eq!(known.names.len(), 2);
}

#[test]
fn a_file_replaced_after_it_was_opened_does_not_get_the_old_count() {
    let (old, new) = (recording("opened", 6), recording("unopened", 4));
    let content = hashed(old.path());
    let mut replacement = Some((new.path().to_path_buf(), old.path().to_path_buf()));
    let replace = move |point| {
        if point == Point::Opened
            && let Some((from, to)) = replacement.take()
        {
            std::fs::rename(from, to).unwrap();
        }
    };
    hooked(replace, || analyse(old.path(), &content));
    let now = named(old.path(), None);
    assert!(ready(&now).is_none(), "the new file has the old count");
}

/// Playback keeps its picture and sound decoders while a thread counts.
#[test]
fn a_count_needs_no_room_for_the_picture() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "packet-index-room",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=640x480:r=10:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=6",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let room = Room::default();
    let source = certify(file.path(), room.reserve());
    let name = named(file.path(), Some(&source));
    let hold = |source: &CertifiedSource| {
        let _open = AudioDecoder::open_with_source(file.path(), 48_000, 1, 0, 1, Some(source));
        room.now.load(Ordering::Acquire)
    };
    let playing = hold(&source);
    let counting = hold(&source.only_audio(name.stream).unwrap());
    assert!(2 * counting < playing, "{counting} of {playing}");
    let play = || {
        let run = LiveRun::default();
        let live = ReadOptions {
            source: Some(&source),
            live: Some(&run),
            ..ReadOptions::default()
        };
        assert_eq!(
            read(file.path(), 3 * 48_000 + 1, &live).unwrap().len(),
            4_800
        );
        INDEXES.wait(&name, Duration::from_secs(60));
    };

    // With no room to count, it plays by the file's stamps.
    room.most_allowed.store(playing, Ordering::Release);
    play();
    assert!(ready(&name).is_none());
    // The next play tries again, and does not need room for two pictures.
    room.most_allowed.store(2 * playing - 1, Ordering::Release);
    play();
    assert!(!ready(&name).expect("it was counted").ends.is_empty());
}

#[test]
fn few_files_are_counted_in_the_background_at_once() {
    let files = ["one", "two", "three", "four", "played"].map(|title| recording(title, 1));
    let names = files.each_ref().map(|file| named(file.path(), None));
    let gates = files.each_ref().map(|file| gate(file.path()));
    let session = session(None);
    let later = |at: usize, first| session.count_soon(files[at].path(), None, &names[at], first);
    later(0, false);
    later(1, false);
    gates[0].wait();
    gates[1].wait();
    for at in [2, 3, 3, 4] {
        later(at, false);
    }
    // Playback asks for one of them, and it goes first.
    later(4, true);
    {
        let state = session.state();
        assert_eq!(state.workers, 2);
        assert_eq!(state.counting.len(), 2);
        let queued = state.queued.iter().map(|job| &job.path).collect::<Vec<_>>();
        assert_eq!(queued, [files[4].path(), files[2].path(), files[3].path()]);
    }
    // An export does not wait in that queue.
    let options = ReadOptions::default();
    let found = session.find(&names[3]);
    let index = (session.exact(files[3].path(), &names[3], &options, found)).unwrap();
    assert!(!index.ends.is_empty());

    gates[0].wait();
    for at in [4, 2] {
        gates[at].wait();
        gates[at].wait();
    }
    gates[1].wait();
    for name in &names {
        session.wait(name, Duration::from_secs(60));
        assert!(session.state().is_kept(name));
    }
    assert!(files.iter().all(|file| scans(file.path()) == 1));
}

#[test]
fn a_count_that_ends_early_lets_the_next_one_begin() {
    let file = recording("gone", 1);
    let name = named(file.path(), None);
    let session = session(None);
    std::fs::remove_file(file.path()).unwrap();
    session.count_soon(file.path(), None, &name, true);
    session.wait(&name, Duration::from_secs(60));
    assert!(session.claim(&name).is_some());
}

#[test]
fn a_seek_cannot_rejoin_the_index_after_a_missing_position() {
    let index = PacketIndex {
        ends: vec![(10, 1_024), (20, 2_048)],
        ..PacketIndex::default()
    };
    let mut cursor = PacketCursor::new(Arc::new(index), None).unwrap();
    cursor.follow(10);
    assert_eq!(cursor.end(), Some(1_024));
    cursor.follow(-1);
    assert_eq!(cursor.end(), None);
    cursor.follow(20);
    assert_eq!(cursor.end(), None);
}

/// A long clip would otherwise hold the index of its file until it ends.
#[test]
fn a_reader_lets_go_of_the_index_once_it_is_placed() {
    let file = recording("cursor", 6);
    let room = Room::default();
    let source = certify(file.path(), room.reserve());
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    let from = 3 * 48_000 + 1;
    let index = exact(file.path(), &named(file.path(), Some(&source)), &options).unwrap();
    let mut decoder =
        AudioDecoder::open_with(file.path(), 48_000, 1, from..from + 4_800, &options).unwrap();
    let held = room.now.load(Ordering::Acquire);
    decoder.next_chunk().unwrap().unwrap();
    let after = room.now.load(Ordering::Acquire);
    assert_eq!(held - after, index.bytes());
}

#[test]
fn a_live_edit_releases_its_evicted_index_when_the_cursor_retires() {
    use crate::audio::positioned::{Stream, uncertain};

    let file = recording("live-edit-retirement", 6);
    let room = Room::default();
    let source = certify(file.path(), room.reserve());
    let name = named(file.path(), Some(&source)).for_edits();
    let run = LiveRun::default();
    let options = ReadOptions {
        source: Some(&source),
        live: Some(&run),
        ..ReadOptions::default()
    };
    let index = exact(file.path(), &name, &options).unwrap();
    let held = Arc::downgrade(&index);
    let bytes = index.bytes();
    drop(index);
    let at = 3 * 48_000 + 1;
    let end = at + 2048;
    let mut stream = Stream::default();
    let mut pcm = vec![0.; 4096];
    let baseline = room.now.load(Ordering::Acquire);
    stream
        .read(file.path(), &options, at..at + 1024, end, &mut pcm[..2048])
        .unwrap();
    INDEXES
        .state()
        .kept
        .retain(|kept| !kept.recording.is(&name));
    assert!(held.upgrade().is_some());
    assert!(room.now.load(Ordering::Acquire) >= baseline + bytes);
    stream
        .read(file.path(), &options, at + 1024..end, end, &mut pcm[2048..])
        .unwrap();
    assert_eq!(room.now.load(Ordering::Acquire), baseline);
    assert!(
        held.upgrade().is_none(),
        "playback kept the evicted packet array"
    );
    let counting = INDEXES.claim(&name).unwrap();
    assert_eq!(
        stream.read(file.path(), &options, at..end, end, &mut [0.; 4096]),
        Err(uncertain())
    );
    drop(counting);
    let expected = crate::audio::read_positioned_stereo(
        file.path(),
        Some(&source),
        at..end,
        &kinewright_core::ExportCancellation::default(),
    )
    .unwrap()
    .samples;
    assert_eq!(pcm, expected);
    pcm.fill(0.);
    stream
        .read(file.path(), &options, at..end, end, &mut pcm)
        .unwrap();
    assert_eq!(pcm, expected);
}

fn stored(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/seek")
        .join(name)
}

/// A copy of a stored recording whose bytes no other test has.
fn copy_of(name: &str, title: &str) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let (from, title) = (stored(name), format!("title={title}"));
    let arguments = [
        "-i",
        from.to_str().unwrap(),
        "-c",
        "copy",
        "-metadata",
        &title,
    ];
    GeneratedMedia::ffmpeg("packet-index-copy", &arguments, "webm")
}

/// How many counts are on disk.
fn stored_counts(data_dir: &Path) -> usize {
    let root = directory(Some(data_dir)).unwrap();
    std::fs::read_dir(root.path())
        .unwrap()
        .filter(|entry| {
            let path = entry.as_ref().unwrap().path();
            path.extension().is_some_and(|kind| kind == "packets")
        })
        .count()
}

/// The first Vorbis packet has no sound yet, so the read asks for another
/// while the count still waits for its first frame.
#[test]
fn a_count_cancelled_before_the_first_sound_is_not_kept() {
    let file = copy_of("vorbis.webm", "cancelled early");
    let name = named(file.path(), None);
    let data = TempDirectory::new("packet-index-cancel");
    let session = session(Some(data.root()));
    let cancel_at = |cancel: Box<dyn Fn()>| {
        move |point| {
            if point == Point::Packet {
                cancel();
            }
        }
    };
    let export = Arc::new(AtomicBool::new(false));
    let options = ReadOptions {
        cancel: Some(Arc::clone(&export)),
        ..ReadOptions::default()
    };
    let hook = cancel_at(Box::new(move || export.store(true, Ordering::Release)));
    let exported = hooked(hook, || {
        session.exact(file.path(), &name, &options, Found::Missing)
    });
    assert_eq!(exported.err(), Some(MediaError::Cancelled));
    assert!(matches!(session.find(&name), Found::Missing));
    assert_eq!(stored_counts(data.root()), 0);

    let agent = AgentCancel::default();
    let options = ReadOptions::default();
    let hook = cancel_at(Box::new({
        let agent = agent.clone();
        move || agent.cancel()
    }));
    let asked = agent.scope(|| {
        hooked(hook, || {
            session.exact(file.path(), &name, &options, Found::Missing)
        })
    });
    assert_eq!(asked.err(), Some(MediaError::Cancelled));
    assert!(matches!(session.find(&name), Found::Missing));
    assert_eq!(stored_counts(data.root()), 0);

    // The next reader counts the file, in memory and on disk.
    let index = (session.exact(file.path(), &name, &options, Found::Missing)).unwrap();
    assert!(index.ends.len() > 100);
    assert_eq!(stored_counts(data.root()), 1);
    session.state().kept.clear();
    assert!(matches!(session.find(&name), Found::Ready(found) if found.ends == index.ends));
}

#[test]
fn an_analysis_cancelled_before_the_first_sound_keeps_no_count() {
    let file = copy_of("vorbis.webm", "cancelled analysis");
    let content = hashed(file.path());
    let cancellation = kinewright_core::ExportCancellation::default();
    let mut reader =
        AudioDecoder::open_counting(file.path(), &content, 16_000, u64::MAX, Some(&cancellation))
            .unwrap();
    let hook = move |point| {
        if point == Point::Packet {
            cancellation.cancel();
        }
    };
    let ended = hooked(hook, || reader.finish_packets(|| Ok(())));
    assert_eq!(ended, Err(MediaError::Cancelled));
    drop(reader);
    let name = named(file.path(), None);
    assert!(ready(&name).is_none());
    analyse(file.path(), &content);
    assert!(ready(&name).expect("it is counted now").ends.len() > 100);
}

/// Its timestamps are all there is, so nobody has to read it again for more.
#[test]
fn sound_that_does_not_decode_is_known_to_have_no_count() {
    let file = copy_of("vorbis.webm", "undecodable");
    let mut bytes = std::fs::read(file.path()).unwrap();
    let mut input = crate::decode::media_input(file.path()).unwrap();
    for (_, packet) in input.packets() {
        let data = packet.data().unwrap();
        let at = (bytes.windows(data.len()))
            .position(|window| window == data)
            .unwrap();
        bytes[at..at + data.len()].fill(0xff);
    }
    std::fs::write(file.path(), bytes).unwrap();
    let name = named(file.path(), None);
    for _ in 0..2 {
        let index = exact(file.path(), &name, &ReadOptions::default()).unwrap();
        assert!(index.ends.is_empty());
    }
    assert!(ready(&name).is_some());
    assert_eq!(scans(file.path()), 1);
}

/// Put `new` in the place of `old`, as a recorder or a sync tool would.
fn replace(old: &Path, new: &Path) {
    std::fs::rename(new, old).unwrap();
}

/// The two differ in where their sound is, and only a count of its own places
/// the second one.
#[test]
fn a_file_replaced_while_it_is_counted_is_not_read_by_the_old_count() {
    let from = 2 * 48_000 + 1;
    let old = copy_of("vorbis.webm", "replaced while counted");
    let new = copy_of("late-packets-opus-music.webm", "replacement while counted");
    let expected = in_context(new.path(), from);
    let mut paths = Some([old.path().to_path_buf(), new.path().to_path_buf()]);
    let hook = move |point| {
        if point == Point::Packet
            && let Some([old, new]) = paths.take()
        {
            replace(&old, &new);
        }
    };
    let part = hooked(hook, || read(old.path(), from, &ReadOptions::default())).unwrap();
    assert!(part == expected, "the new file is misplaced");
}

#[test]
fn a_file_replaced_once_it_is_open_is_not_read_by_the_new_count() {
    let from = 2 * 48_000 + 1;
    for live in [false, true] {
        let title = |part: &str| format!("{part} {live}");
        let old = copy_of("late-packets-opus-music.webm", &title("replaced open"));
        let new = copy_of("vorbis.webm", &title("replacement open"));
        let expected = in_context(new.path(), from);
        let mut paths = Some([old.path().to_path_buf(), new.path().to_path_buf()]);
        let hook = move |point| {
            if point == Point::Opened
                && let Some([old, new]) = paths.take()
            {
                replace(&old, &new);
                // Someone else counts it at once, so the reader finds that.
                exact(&old, &named(&old, None), &ReadOptions::default()).unwrap();
            }
        };
        let run = LiveRun::default();
        let options = ReadOptions {
            live: live.then_some(&run),
            ..ReadOptions::default()
        };
        let part = hooked(hook, || read(old.path(), from, &options)).unwrap();
        assert!(part == expected, "live {live}: the two files are mixed up");
    }
}

#[test]
fn a_file_that_is_replaced_again_and_again_is_not_read() {
    let file = copy_of("vorbis.webm", "restless");
    let (path, next) = (
        file.path().to_path_buf(),
        file.path().with_extension("next"),
    );
    let hook = move |point| {
        if point == Point::Opened {
            std::fs::copy(&path, &next).unwrap();
            replace(&path, &next);
        }
    };
    let options = ReadOptions::default();
    let ended = hooked(hook, || read(file.path(), 2 * 48_000 + 1, &options));
    assert!(
        matches!(&ended, Err(MediaError::Backend(error)) if error.contains("changed")),
        "{:?}",
        ended.map(|samples| samples.len())
    );
}

/// The stream number is the old file's, so the new one must not get it.
#[test]
fn a_known_file_replaced_once_it_is_open_is_not_counted_under_its_stream() {
    let new = recording("replacement known", 1);
    let picture = ["-f", "lavfi", "-i", "color=c=red:s=64x64:r=10:d=1"];
    let sound = ["-i", new.path().to_str().unwrap(), "-c:a", "copy"];
    let arguments = [&picture[..], &sound[..], &["-c:v", "libx264"]].concat();
    let old = GeneratedMedia::ffmpeg("packet-index-known", &arguments, "mkv");
    assert_eq!(named(old.path(), None).stream, 1);
    let content = hashed(old.path());
    let mut paths = Some([old.path().to_path_buf(), new.path().to_path_buf()]);
    let hook = move |point| {
        if point == Point::Opened
            && let Some([old, new]) = paths.take()
        {
            replace(&old, &new);
        }
    };
    hooked(hook, || {
        crate::audio::count_known_file(old.path(), &content).unwrap();
    });
    let wrong = named(old.path(), None).on_stream(1);
    INDEXES.wait(&wrong, Duration::from_secs(60));
    assert!(ready(&wrong).is_none(), "the new file has no such stream");
}

#[test]
fn a_count_with_absurd_timestamps_is_not_stored() {
    let data = TempDirectory::new("packet-index-absurd");
    for ends in [[i64::MIN, i64::MAX], [i64::MAX, i64::MIN], [1, i64::MIN]] {
        let index = PacketIndex {
            ends: vec![(10, ends[0]), (20, ends[1])],
            ..PacketIndex::default()
        };
        save(Some(data.root()), &["ab50".to_owned()], 0, &index);
        assert_eq!(stored_counts(data.root()), 0);
    }
    let index = PacketIndex {
        ends: vec![(10, 1_024), (20, 2_048)],
        ..PacketIndex::default()
    };
    save(Some(data.root()), &["ab50".to_owned()], 0, &index);
    assert_eq!(stored_counts(data.root()), 1);
}

#[test]
fn a_saved_packet_index_keeps_the_first_disputed_sample() {
    for disputed_from in [None, Some(-12), Some(0), Some(1_675_680)] {
        let index = PacketIndex {
            ends: vec![(77, 1_680_000)],
            disputed_from,
            ..PacketIndex::default()
        };
        let bytes = index.encode().unwrap();
        assert_eq!(bytes.starts_with(MAGIC), disputed_from.is_none());
        let loaded = PacketIndex::decode(&bytes).unwrap();
        assert_eq!(loaded.ends, index.ends);
        assert_eq!(loaded.disputed_from, disputed_from);
        assert!(PacketIndex::decode(&bytes[..bytes.len() - 1]).is_none());
    }
}

/// Lower the table limit for just this count. Other readers use the usual cache.
pub(in crate::audio) fn count_with_limit(path: &Path, limit: usize) -> Arc<PacketIndex> {
    let recording = named(path, None).for_edits();
    let mut reader = AudioDecoder::open(path, 48_000, 1, 0, u64::MAX).unwrap();
    reader
        .count_with(missing(&recording).unwrap(), None)
        .unwrap();
    reader.count.as_mut().unwrap().packet_limit = limit;
    let index = reader.finish_count(|| Ok(())).unwrap().unwrap();
    assert_eq!(index.bytes(), 0);
    index
}

#[test]
fn only_a_complete_stamp_record_allows_seeking_without_a_packet_table() {
    let data = TempDirectory::new("packet-stamps");
    let index = PacketIndex {
        stamped_packets: 4_200_000,
        ..PacketIndex::default()
    };
    let name = "ab50".to_owned();
    save(Some(data.root()), std::slice::from_ref(&name), 0, &index);
    let root = directory(Some(data.root())).unwrap();
    let path = file(&root, &name, 0);
    let loaded = read_index(&path).unwrap();
    assert!(loaded.exact_stamps());
    assert!(loaded.all_packets_read(4_200_000));
    assert!(!loaded.all_packets_read(4_199_999));
    assert_eq!(loaded.bytes(), 0);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 12);

    let mut bytes = std::fs::read(&path).unwrap();
    bytes.pop();
    assert!(PacketIndex::decode(&bytes).is_none());
    assert!(PacketIndex::decode(b"KWPKTS03\0").is_none());
    let old = PacketIndex::decode(b"KWPKTS01\0").unwrap();
    assert!(old.is_empty());
    assert!(!old.exact_stamps());
    assert!(!old.all_packets_read(0));
}

#[test]
fn oversized_nut_releases_the_table_before_cancellation_and_keeps_no_proof() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "nut-cancel",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25:s=48000:n=48:d=1",
            "-c:a",
            "pcm_s16le",
        ],
        "nut",
    );
    let room = Room::default();
    let source = certify(file.path(), room.reserve());
    let name = named(file.path(), Some(&source)).for_edits();
    let mut reader =
        AudioDecoder::open_with_source(file.path(), 48_000, 1, 0, u64::MAX, Some(&source)).unwrap();
    reader
        .count_with(missing(&name).unwrap(), Some(&source))
        .unwrap();
    reader.count.as_mut().unwrap().packet_limit = 8;
    reader.next_chunk().unwrap().unwrap();
    let held = room.now.load(Ordering::Acquire);
    for _ in 0..8 {
        reader.next_chunk().unwrap().unwrap();
    }
    let released = held - room.now.load(Ordering::Acquire);
    assert_eq!(released, (GROWTH * size_of::<(u64, i64)>()) as u64);
    let result = reader.finish_count(|| Err(MediaError::Cancelled));
    assert_eq!(result.err(), Some(MediaError::Cancelled));
    drop(reader);
    assert!(matches!(INDEXES.find(&name), Found::Missing));
}
