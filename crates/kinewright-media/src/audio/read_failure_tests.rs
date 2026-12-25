//! What a read does when the file under it is damaged or its drive fails.
use std::io::SeekFrom;

use kinewright_media_input::owned_io::{Avio, Cursor};

use super::{
    packet_index::tests::{Point, hooked},
    *,
};
use crate::{
    owned_io::DecodeInput,
    test_support::{GeneratedMedia, TempDirectory},
};

/// More packets than six seconds have.
const PATIENCE: usize = 1_000;

/// A file on a drive that stops answering from one place on.
struct Drive {
    bytes: Vec<u8>,
    at: u64,
    fails_from: u64,
    failed: Arc<AtomicU64>,
}

impl Cursor for Drive {
    type Error = ();
    fn read(&mut self, output: &mut [u8]) -> Result<usize, ()> {
        if self.at >= self.fails_from {
            self.failed.fetch_add(1, Ordering::AcqRel);
            return Err(());
        }
        let end = usize::try_from(self.fails_from).unwrap();
        let at = usize::try_from(self.at).unwrap().min(end);
        let count = output.len().min(end - at);
        output[..count].copy_from_slice(&self.bytes[at..at + count]);
        self.at += count as u64;
        Ok(count)
    }
    fn seek(&mut self, position: SeekFrom) -> Result<u64, ()> {
        self.at = match position {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => (self.bytes.len() as u64).checked_add_signed(by),
        }
        .ok_or(())?;
        Ok(self.at)
    }
    fn size(&mut self) -> Result<u64, ()> {
        Ok(self.bytes.len() as u64)
    }
    fn check(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn temporarily_unavailable((): &()) -> bool {
        false
    }
    fn capacity(&mut self, _: &str) {}
    fn decoder(&mut self, _: String) {}
    fn unavailable(&mut self, _: &str) {}
}

/// The decoder drops first, and with it the format that reads through `_drive`.
struct Failing {
    decoder: AudioDecoder,
    _drive: Avio<Drive>,
    failed: Arc<AtomicU64>,
}

#[allow(
    unsafe_code,
    reason = "FFmpeg has to read from a drive that a test can fail"
)]
fn on_failing_drive(path: &Path, cancel: Option<Arc<AtomicBool>>) -> Failing {
    let options = ReadOptions {
        cancel,
        ..ReadOptions::default()
    };
    let mut decoder = AudioDecoder::open_with(path, 48_000, 1, 0..u64::MAX, &options).unwrap();
    let bytes = std::fs::read(path).unwrap();
    let failed = Arc::new(AtomicU64::new(0));
    let drive = Drive {
        at: 0,
        fails_from: bytes.len() as u64 / 2,
        bytes,
        failed: Arc::clone(&failed),
    };
    // SAFETY: `Failing` drops the format before the drive, and one thread uses
    // both.
    let (input, drive) = unsafe { Avio::open(drive) }.unwrap();
    decoder.input = DecodeInput::Legacy(input);
    Failing {
        decoder,
        _drive: drive,
        failed,
    }
}

fn sound(arguments: &[&str], extension: &str) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let mut all = vec!["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"];
    all.extend(["-t", "6"]);
    all.extend(arguments);
    GeneratedMedia::ffmpeg("read-failure", &all, extension)
}

/// A read that never gives up fails its test instead of hanging it.
fn patiently<T>(run: impl FnOnce() -> T) -> T {
    let mut packets = 0;
    let count = move |point| {
        packets += usize::from(point == Point::Packet);
        assert!(packets < PATIENCE, "it reads for ever");
    };
    hooked(count, run)
}

fn drain(decoder: &mut AudioDecoder) -> Result<usize, MediaError> {
    let mut samples = 0;
    while let Some(chunk) = decoder.next_chunk()? {
        samples += chunk.len();
    }
    Ok(samples)
}

fn count_in(decoder: &mut AudioDecoder, recording: &Recording) {
    let counting = INDEXES.claim(recording).expect("nobody else counts this");
    decoder.count_with(counting, None).unwrap();
}

#[test]
fn a_drive_that_fails_ends_the_read_with_an_error() {
    let file = sound(&["-c:a", "pcm_s16le"], "wav");
    let mut reader = on_failing_drive(file.path(), None);
    for _ in 0..2 {
        // The second time is a reader that tries again.
        let ended = patiently(|| drain(&mut reader.decoder));
        assert!(
            matches!(&ended, Err(MediaError::Backend(error)) if error.contains("read failed")),
            "{ended:?}"
        );
    }

    let recording = Recording::new(file.path(), None, None, 0).unwrap();
    let mut counter = on_failing_drive(file.path(), None);
    count_in(&mut counter.decoder, &recording);
    let index = patiently(|| counter.decoder.finish_count(|| Ok(())));
    assert!(!matches!(index, Ok(Some(_))));
    assert!(matches!(INDEXES.find(&recording), Found::Missing));
}

#[test]
fn a_cancelled_read_does_not_wait_for_a_failing_drive() {
    let file = sound(&["-c:a", "pcm_s16le"], "wav");
    let cancel = Arc::new(AtomicBool::new(false));
    let mut reader = on_failing_drive(file.path(), Some(Arc::clone(&cancel)));
    assert!(reader.decoder.next_chunk().unwrap().is_some());
    cancel.store(true, Ordering::Release);
    let ended = patiently(|| drain(&mut reader.decoder));
    assert_eq!(ended, Err(MediaError::Cancelled));
    assert_eq!(reader.failed.load(Ordering::Acquire), 0);
}

/// `FFmpeg` reports the packet and goes on behind it, without a failed read.
#[test]
fn a_damaged_packet_is_stepped_over_and_not_counted() {
    let file = sound(&["-c:a", "aac"], "aac");
    let whole = drain(&mut AudioDecoder::open(file.path(), 48_000, 1, 0, u64::MAX).unwrap());
    let mut bytes = std::fs::read(file.path()).unwrap();
    let mut at = 0;
    while at < bytes.len() / 2 {
        at += usize::from(bytes[at + 3] & 3) << 11
            | usize::from(bytes[at + 4]) << 3
            | usize::from(bytes[at + 5]) >> 5;
    }
    // This packet now says that it is shorter than its own header.
    bytes[at + 3] &= !3;
    bytes[at + 4] = 0;
    bytes[at + 5] &= 0x1f;
    let directory = TempDirectory::new("read-failure");
    let damaged = directory.path("damaged.aac");
    std::fs::write(&damaged, bytes).unwrap();

    let mut reader = AudioDecoder::open(&damaged, 48_000, 1, 0, u64::MAX).unwrap();
    let recording = Recording::new(&damaged, None, None, 0).unwrap();
    count_in(&mut reader, &recording);
    let played = drain(&mut reader).unwrap();
    let whole = whole.unwrap();
    assert!(
        (whole - 4 * 1_024..whole).contains(&played),
        "{played} of {whole}"
    );
    reader.input.check_reads(&damaged).unwrap();
    reader.finish_packets(|| Ok(())).unwrap();
    assert!(matches!(INDEXES.find(&recording), Found::Missing));
}

/// Demuxers pass a failed read on as the end of the file, as damage, or as a
/// packet that is cut short.
#[test]
fn nothing_read_on_a_failed_drive_passes_for_sound_or_for_the_end() {
    let stored = |name: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/seek")
            .join(name)
    };
    let made = [
        sound(&["-c:a", "pcm_s16le"], "wav"),
        sound(&["-c:a", "pcm_s16le"], "mkv"),
        sound(&["-c:a", "pcm_s16le"], "avi"),
        sound(&["-c:a", "aac"], "aac"),
        sound(&["-c:a", "aac", "-movflags", "+faststart"], "mp4"),
    ];
    let files = (made.iter().map(|file| file.path().to_path_buf()))
        .chain(["vorbis.webm", "flac.flac", "late-packets-opus-music.webm"].map(stored));
    let mut wrong = Vec::new();
    for path in files {
        let mut reader = on_failing_drive(&path, None);
        let mut cut_short = 0;
        let ended = patiently(|| {
            loop {
                match reader.decoder.next_chunk() {
                    Ok(Some(_)) => {
                        let whole = reader.decoder.input.check_reads(&path).is_ok();
                        cut_short += usize::from(!whole);
                    }
                    Ok(None) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        });
        assert!(reader.failed.load(Ordering::Acquire) > 0);
        let said =
            matches!(&ended, Err(MediaError::Backend(error)) if error.contains("read failed"));
        if cut_short > 0 || !said {
            let name = path.extension().unwrap().to_owned();
            wrong.push((name, cut_short, ended));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
