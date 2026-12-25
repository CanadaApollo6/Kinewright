//! What becomes of the sound when a source cannot be read for a moment, as
//! while its project is being moved. `FFmpeg` hears "try again", and some of
//! its demuxers take that for the end of the file.
use std::{collections::BTreeMap, sync::Mutex};

use kinewright_core::{
    AssetId, Clip, ClipId, CompositeId, MediaSourceOrigin, Operation, Track, TrackId,
};

use super::{
    packet_index::tests::{certify, exact, named},
    *,
};
use crate::{
    owned_io::{CertifiedSource, ManifestFonts, PlaybackInputs, ReadAuthority},
    test_support::{GeneratedMedia, single_clip_document},
};

/// The right to read a source, which a test can take away for a moment.
#[derive(Clone, Default)]
pub(crate) struct Lease(Arc<Mutex<Checks>>);

#[derive(Default)]
struct Checks {
    /// How many pass before it is away.
    before: u64,
    /// How many find it away.
    away: u64,
    found_away: bool,
}

impl Lease {
    pub(crate) fn go_away(&self, before: u64, away: u64) {
        *self.0.lock().unwrap() = Checks {
            before,
            away,
            found_away: false,
        };
    }

    /// Whether anyone found it away. It is back now.
    pub(crate) fn was_missed(&self) -> bool {
        std::mem::take(&mut *self.0.lock().unwrap()).found_away
    }

    pub(crate) fn source(&self, path: &Path) -> CertifiedSource {
        let checks = Arc::clone(&self.0);
        let authority = ReadAuthority::new(
            MediaSourceOrigin::new_project().legacy_media().unwrap(),
            "interruption".into(),
            Arc::new(move || {
                let mut checks = checks.lock().unwrap();
                if checks.before > 0 {
                    checks.before -= 1;
                } else if checks.away > 0 {
                    checks.away -= 1;
                    checks.found_away = true;
                    return Err(ReadAuthority::temporarily_unavailable());
                }
                Ok(())
            }),
        );
        certify(path, Arc::new(|_| Ok(Arc::new(()))))
            .with_read_authority(authority)
            .unwrap()
    }
}

/// Six seconds of a rising tone.
pub(crate) fn tone(extension: &str) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let sound = "aevalsrc=exprs=0.3*sin(2*PI*(150*t+220*t*t)):s=48000:d=6";
    let arguments = ["-f", "lavfi", "-i", sound, "-c:a", "pcm_s16le"];
    GeneratedMedia::ffmpeg("interruption", &arguments, extension)
}

/// Five seconds of Opus.
pub(crate) fn webm() -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let stored = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/seek/late-packets-opus-music.webm");
    let arguments = ["-i", stored.to_str().unwrap(), "-c", "copy"];
    GeneratedMedia::ffmpeg("interruption", &arguments, "webm")
}

/// Count the packets first, so that no other thread uses up the checks.
pub(crate) fn counted(path: &Path, source: &CertifiedSource) {
    let options = ReadOptions {
        source: Some(source),
        ..ReadOptions::default()
    };
    exact(path, &named(path, Some(source)), &options).unwrap();
}

/// Interrupt `run` everywhere it can be. It has to fail for that reason or
/// return what it returns without. `step` checks lie between two tries. This
/// returns what went wrong.
pub(crate) fn interrupt_everywhere(
    lease: &Lease,
    step: usize,
    run: impl Fn() -> Result<Vec<f32>, MediaError>,
) -> Vec<String> {
    let whole = run().unwrap();
    assert!(whole.iter().any(|sample| sample.abs() > 0.01));
    let mut interrupted = 0;
    let mut wrong = Vec::new();
    for before in (0..).step_by(step) {
        lease.go_away(before, 1);
        let read = run();
        if !lease.was_missed() {
            break;
        }
        match read {
            Ok(read) if read == whole => {}
            Ok(read) => wrong.push(format!("{before}: {}", first_difference(&read, &whole))),
            Err(MediaError::MediaReadTemporarilyUnavailable) => interrupted += 1,
            Err(error) => wrong.push(format!("{before}: {error}")),
        }
    }
    assert!(interrupted > 5, "it was interrupted {interrupted} times");
    wrong
}

fn first_difference(read: &[f32], whole: &[f32]) -> String {
    let same = (read.iter().zip(whole))
        .take_while(|(read, whole)| read.to_bits() == whole.to_bits())
        .count();
    let silent = read[same.min(read.len())..]
        .iter()
        .all(|sample| *sample == 0.0);
    let how = if silent { "silent" } else { "wrong" };
    format!("{how} from {same} of {}", whole.len())
}

#[test]
fn an_interrupted_read_never_passes_for_the_end_of_the_file() {
    let mut wrong = Vec::new();
    // Only a few of the reads in a Matroska file start where its demuxer looks
    // for the next cluster, and it is there that it ends the file.
    for (file, step) in [(tone("mkv"), 3), (tone("wav"), 11), (webm(), 11)] {
        let lease = Lease::default();
        let source = lease.source(file.path());
        counted(file.path(), &source);
        let fps = Rational::new(10, 1).unwrap();
        for seconds in [0..2, 2..4] {
            let found = interrupt_everywhere(&lease, step, || {
                decode_audio_range_with_source(
                    file.path(),
                    fps,
                    TimeCode(seconds.start * 10)..TimeCode(seconds.end * 10),
                    48_000,
                    1,
                    &ExportCancellation::default(),
                    Some(&source),
                )
            });
            let kind = file.path().extension().unwrap().to_owned();
            wrong.push((kind, seconds, found));
        }
    }
    let right = wrong.iter().all(|(.., found)| found.is_empty());
    assert!(right, "interrupted after {wrong:#?}");
}

/// Two files that sound together, from the second second of each.
fn duet(files: [&Path; 2]) -> Document {
    let assets = [1, 2].map(|id| {
        let path = files[usize::try_from(id - 1).unwrap()];
        crate::decode::probe_path(path, AssetId(id)).unwrap()
    });
    let mut document = single_clip_document(assets[0].clone());
    document.tracks[0].kind = TrackKind::Audio;
    let clip = document.tracks[0].clips[0].clone();
    let second = |fps: Rational| i64::from(fps.numerator() / fps.denominator());
    let length = 3 * second(document.fps);
    document.tracks = (assets.iter().zip(1..))
        .map(|(asset, id)| {
            let from = second(asset.fps);
            Track {
                id: TrackId(id),
                clips: vec![Clip {
                    id: ClipId(id),
                    asset: asset.id,
                    source_range: TimeCode(from)..TimeCode(4 * from),
                    ..clip.clone()
                }],
                ..document.tracks[0].clone()
            }
        })
        .collect();
    document.duration = TimeCode(length);
    document.media_pool = assets.into();
    document.validate().unwrap();
    document
}

/// Playback asks again on its next turn. It has to go on where it was, with
/// all of its sounds still together, however long the source was away.
#[test]
fn playback_goes_on_where_it_was_interrupted() {
    let files = [tone("wav"), webm()];
    let paths = [files[0].path(), files[1].path()];
    let lease = Lease::default();
    let sources = [1, 2].map(|id| {
        let source = lease.source(paths[usize::try_from(id - 1).unwrap()]);
        (AssetId(id), source)
    });
    counted(paths[1], &sources[1].1);
    let flat = duet(paths);
    let mut shot = flat.clone();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut shot)
    .unwrap();
    for document in [flat, shot] {
        let inputs = PlaybackInputs::admit(
            Arc::new(document.clone()),
            BTreeMap::from(sources.clone()),
            Arc::new(crate::LutLibrary::default()),
            Arc::new(()),
            ManifestFonts::bind([]),
        )
        .unwrap();
        let play = |checks| {
            let mut mixer = AudioMixer::open_with_inputs(
                &document,
                TimeCode::ZERO,
                48_000,
                2,
                None,
                Some(&inputs),
            )?;
            let mut heard = Vec::new();
            let mut refused = 0;
            loop {
                match mixer.next_chunk() {
                    Ok(Some(chunk)) => heard.extend(chunk),
                    Ok(None) => return Ok(heard),
                    Err(MediaError::MediaReadTemporarilyUnavailable) => {
                        refused += 1;
                        assert!(refused <= checks, "it does not come back");
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let whole = play(0).unwrap();
        let mut wrong = Vec::new();
        for (before, checks) in (0..).step_by(61).zip([1, 4].into_iter().cycle()) {
            lease.go_away(before, checks);
            let heard = play(checks);
            if !lease.was_missed() {
                assert!(before > 1_000, "only {before} checks");
                break;
            }
            match heard {
                Ok(heard) if heard == whole => {}
                Ok(heard) => wrong.push(format!(
                    "{before} for {checks}: {}",
                    first_difference(&heard, &whole)
                )),
                Err(error) => wrong.push(format!("{before} for {checks}: {error}")),
            }
        }
        assert!(wrong.is_empty(), "interrupted after {wrong:#?}");
    }
}
