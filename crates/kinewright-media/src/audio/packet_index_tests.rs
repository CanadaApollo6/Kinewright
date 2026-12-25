//! Who counts a file's packets, how often, and where the count is kept.
use std::sync::{
    Barrier,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use super::*;
use crate::{
    audio::decode_audio_peaks,
    owned_io::CHUNK_BYTES,
    test_support::{GeneratedMedia, TempDirectory},
};

/// Every scan made only to count, by file.
static SCANS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(super) fn note_scan(path: &Path) {
    SCANS.lock().unwrap().push(path.to_path_buf());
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

fn named(path: &Path, source: Option<&CertifiedSource>) -> Recording {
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

fn certify(path: &Path, reserve: Arc<crate::owned_io::CursorReservation>) -> CertifiedSource {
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
    decode_audio_peaks(file.path(), "import-hash", fps, end, 16_000, 64).unwrap();

    let found = ready(&named(file.path(), None)).expect("the import counted the packets");
    assert!(!found.0.is_empty());
    let from = 3 * 48_000 + 1;
    let live = ReadOptions {
        live: true,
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
    let session = || Indexes {
        data_dir: Some(data.root().to_path_buf()),
        kept: Vec::new(),
        counting: Vec::new(),
    };
    name.names.push("5e551045".to_owned());
    save(
        session().directory().as_ref(),
        &name.names,
        name.stream,
        &index,
    );

    for known in 0..2 {
        // A reader knows the file by its stamp, an analysis by its content.
        let name = Recording {
            names: vec![name.names[known].clone()],
            ..name.clone()
        };
        let Found::Ready(found) = session().find(&name) else {
            panic!("the count is on disk");
        };
        assert_eq!(found.0, index.0);
        let other_stream = Recording { stream: 7, ..name };
        assert!(matches!(session().find(&other_stream), Found::Missing(_)));
    }
    let stored = super::file(&session().directory().unwrap(), &name.names[0], name.stream);
    let bytes = std::fs::read(&stored).unwrap();
    for damaged in [&bytes[..bytes.len() - 1], &bytes[1..], &[]] {
        std::fs::write(&stored, damaged).unwrap();
        let name = Recording {
            names: vec![name.names[0].clone()],
            ..name.clone()
        };
        assert!(matches!(session().find(&name), Found::Missing(_)));
    }
    let root = crate::derived::cache_directory(data.root()).unwrap();
    root.clear().unwrap();
    assert!(matches!(session().find(&name), Found::Missing(_)));
}

#[test]
fn a_changed_file_has_another_name() {
    let file = recording("changed", 2);
    let before = named(file.path(), None);
    assert!(before.unchanged());
    let bytes = std::fs::read(file.path()).unwrap();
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
    reader.count_with(missing(&name).unwrap(), None);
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
    let live = ReadOptions {
        live: true,
        ..ReadOptions::default()
    };
    let counting = missing(&name).unwrap();
    // Would never return if it waited, because nobody is counting.
    assert_eq!(read(file.path(), from, &live).unwrap().len(), 4_800);
    drop(counting);

    read(file.path(), from, &live).unwrap();
    wait(&name, Duration::from_secs(60));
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
                kept.0 == right.0,
                "kept a wrong count after check {failing}"
            );
        } else {
            assert!(counted.is_err(), "check {failing}");
            refused += 1;
        }
        indexes().kept.retain(|kept| !kept.recording.is(&name));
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
    struct Held(Arc<AtomicU64>, u64);
    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(self.1, Ordering::AcqRel);
        }
    }
    let file = recording("memory", 6);
    let (now, most) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let reserve = {
        let most = Arc::clone(&most);
        move |bytes| {
            let held = now.fetch_add(bytes, Ordering::AcqRel) + bytes;
            most.fetch_max(held, Ordering::AcqRel);
            Ok(Arc::new(Held(Arc::clone(&now), bytes)) as LifetimeGuard)
        }
    };
    let source = certify(file.path(), Arc::new(reserve));
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    let mut peaks = [0, 0];
    for peak in &mut peaks {
        most.store(0, Ordering::Release);
        read(file.path(), 3 * 48_000 + 1, &options).unwrap();
        *peak = most.load(Ordering::Acquire);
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
    reader.count_with(missing(&named(file.path(), None)).unwrap(), None);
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
        let ends = index.0.iter().map(|(_, end)| *end).collect::<Vec<_>>();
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
