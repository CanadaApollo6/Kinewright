use super::*;
use crate::audio::{AudioDecoder, AudioMixer};
use crate::owned_io::{ManifestFonts, PlaybackInputs};
use crate::review_scan::plan::Plan;
use crate::review_scan::speech::JoinVerdict;
use kinewright_core::{AudioEdit, Operation};

fn movie(name: &str, offset_ms: i32, stamps: Option<&str>) -> Sources {
    crate::initialize_ffmpeg().unwrap();
    let directory = TempDirectory::new("review-recording");
    let mut path = directory.path(name);
    run_ffmpeg(
        &[
            "-itsoffset",
            if offset_ms < 0 { "0.2" } else { "0" },
            "-f",
            "lavfi",
            "-i",
            "color=black:s=128x72:r=30:d=2",
            "-itsoffset",
            if offset_ms > 0 { "0.2" } else { "0" },
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=0.25*(lt(n\,7680)+between(n\,28800\,43199))|0.125*(lt(n\,7680)+between(n\,28800\,43199)):s=48000:n=960:d=1.6",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        &path,
    );
    if let Some(stamps) = stamps {
        let gapped = directory.path("gap.mkv");
        run_ffmpeg(
            &["-i", path.to_str().unwrap(), "-c", "copy", "-bsf:a", stamps],
            &gapped,
        );
        path = gapped;
    }
    let pinned = certify(&path)
        .with_selected_streams(Some(0), Some(1))
        .unwrap();
    Sources {
        directory,
        look: Look::default(),
        heads: Vec::new(),
        speech: asset(&path, SPEECH, &pinned),
        music: asset(&path, MUSIC, &pinned),
        pinned: Pinned(BTreeMap::from([(SPEECH, pinned)])),
    }
}

/// The same 200..1200 ms selection on a frame clip, in a shot edited in
/// samples, then on a main timeline sample clip. The stream sounds at
/// 0..160 and 600..900 ms. The movie has two seconds of picture.
fn review(sources: &Sources) -> (sound::SourceSound, speech::JoinScan) {
    let cut = Cut {
        parts: vec![
            Part {
                source: 6..36,
                at: 0,
            },
            Part {
                source: 6..36,
                at: 30,
            },
            Part {
                source: 6..36,
                at: 60,
            },
            // The two clocks meet at the same numeric position, 1.2 s.
            Part {
                source: 36..45,
                at: 90,
            },
        ],
        frames: 99,
        ..standard_cut()
    };
    let (mut doc, mut expected) = frozen(sources, &cut);
    doc.media_pool.retain(|asset| asset.id == SPEECH);
    doc.tracks[0].kind = TrackKind::Audio;
    expected.segments.retain(|s| s.id.lane == ReviewLane::Audio);
    let pinned = sources.pinned.source(SPEECH).unwrap();
    let decoded_frames = crate::audio::count_audio_frames(
        &sources.speech.path,
        Some(&pinned),
        &ExportCancellation::default(),
    )
    .unwrap();
    for clip in [ClipId(2), ClipId(3)] {
        Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::Convert { decoded_frames },
        }
        .apply(&mut doc)
        .unwrap();
    }
    into_shot(&mut doc, &mut expected, |_| {});
    doc.validate().unwrap();
    let words = expected
        .segments
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, segment)| {
            // The second burst has 700 ms of silence after it. Anchor a word
            // inside it on each clock for the guard's voice measurement.
            let length_ms = if i == 0 { 1600 } else { decoded_frames / 48 };
            let at = segment.output.start.floor() + (length_ms - 1050) * 1000;
            KeptWord {
                transcript: transcript(),
                word_index: 1,
                segment: segment.id,
                text: "here".into(),
                output: span(at, at + 100_000),
                clipped: false,
            }
        })
        .collect();
    expected.kept_words = inventory(words, AbsenceProof::NoRecognizedSpeechInKeptRanges);
    expected.speech_windows = inventory(
        expected
            .kept_words
            .known()
            .map(|word| word.output.clone())
            .collect(),
        AbsenceProof::NoRecognizedSpeechInKeptRanges,
    );
    let settings = settings(&doc, false);
    let playback = PlaybackInputs::admit(
        Arc::new(doc.clone()),
        sources.pinned.0.clone(),
        Arc::new(crate::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let pcm = {
        let _deny = crate::locator::DenyLocatorOpens::enter();
        AudioMixer::for_range(&doc, TimeCode::ZERO..doc.duration, RATE, 2, Some(&playback))
            .unwrap()
            .render_remaining()
            .unwrap()
    };
    let frames = raw_frames((0..cut.frames).map(|_| vec![16; WIDTH * HEIGHT]), false);
    let encoded = encode_raw(sources, "cut", &frames, &pcm, PLAIN);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let inputs = ReviewScanInputs {
        timing: &encoded.timing,
        expectations: &expected,
        document: &doc,
        settings: &settings,
        sources: &sources.pinned,
    };
    let plan = Plan::new(&inputs);
    let cancel = ExportCancellation::default();
    let sound = sound::scan(
        &File::open(&encoded.path).unwrap(),
        &inputs,
        &plan,
        &TechnicalScanConfig::default(),
        &cancel,
    )
    .unwrap();
    let joins =
        speech::guard_joins(&inputs, &plan, &RetainedSpeechConfig::default(), &cancel).unwrap();
    for part in 0..3 {
        let heard: Vec<_> = pcm
            .as_chunks::<960>()
            .0
            .iter()
            .skip(part * 100)
            .take(100)
            .enumerate()
            .filter(|(_, hop)| hop.iter().any(|&v| v != 0.0))
            .map(|(hop, _)| u32::try_from(hop).unwrap())
            .collect();
        assert_eq!(
            sounding_hops(&sound.sources, u32::try_from(part).unwrap()),
            heard
        );
    }
    (sound.sources, joins)
}

fn sounding_hops(sources: &sound::SourceSound, part: u32) -> Vec<u32> {
    assert!(sources.failed.is_empty(), "{:?}", sources.failed);
    let levels: Vec<_> = sources.hops.iter().filter(|hop| hop.part == part).collect();
    assert_eq!(levels.len(), 100);
    levels
        .into_iter()
        .filter(|hop| hop.level.rms[0] != sound::ZERO_CDB)
        .map(|hop| hop.hop - 100 * part)
        .collect()
}

#[test]
fn delayed_sound_survives_the_trim_at_sample_9600() {
    let (sources, _) = review(&movie("movie.mkv", 200, None));
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    for part in [2, 1] {
        assert_eq!(
            sounding_hops(&sources, part),
            (0..16).chain(60..90).collect::<Vec<_>>()
        );
    }
}

#[test]
fn joins_at_the_same_source_time_guard_each_clock_separately() {
    let (_, joins) = review(&movie("movie.mkv", 200, None));
    assert!(joins.failed.is_empty(), "{:?}", joins.failed);
    let count = joins.joins.len();
    let mut in_sound = Vec::new();
    for join in joins.joins {
        match join.verdict {
            JoinVerdict::Clean => {}
            JoinVerdict::InSound(_) => in_sound.push(join.output_us),
            JoinVerdict::Unmeasured => panic!("unmeasured edge at {}", join.output_us),
        }
    }
    in_sound.sort_unstable();
    assert_eq!(
        (in_sound, count, joins.expected),
        (vec![1_000_000, 2_000_000], 8, 8)
    );
}

#[test]
fn sound_before_picture_does_not_shift_the_trim() {
    let (sources, _) = review(&movie("movie.mov", -200, None));
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    for part in [1, 2] {
        assert_eq!(sounding_hops(&sources, part), (20..50).collect::<Vec<_>>());
    }
}

#[test]
fn early_matroska_audio_matches_the_admitted_mix() {
    let (sources, _) = review(&movie("movie.mkv", -200, None));
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    let nested = sounding_hops(&sources, 1);
    assert_eq!(nested, (20..50).collect::<Vec<_>>());
    assert_eq!(sounding_hops(&sources, 2), nested);
}

#[test]
fn a_real_packet_gap_is_silent_only_on_the_recording_clock() {
    let (sources, _) = review(&movie("movie.mkv", 0, Some(r"setts=ts=TS+gte(TS\,700)*30")));
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    for part in [1, 2] {
        assert_eq!(
            sounding_hops(&sources, part),
            (40..50).chain(53..73).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_long_review_read_stops_at_cancellation_between_blocks() {
    let sources = movie("movie.mkv", 200, None);
    let held = Arc::new(());
    let pinned = crate::audio::packet_index::tests::certify(
        &sources.speech.path,
        Arc::new({
            let held = Arc::clone(&held);
            move |bytes| {
                if bytes != crate::audio::recording_bytes(true, false) {
                    return Ok(Arc::new(()));
                }
                if Arc::strong_count(&held) > 2 {
                    return Err("Only one review cursor is available".to_owned());
                }
                Ok(held.clone())
            }
        }),
    )
    .with_selected_streams(Some(0), Some(1))
    .unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let cancel = ExportCancellation::default();
    let mut blocks = 0;
    let result = AudioDecoder::review_recording(
        &sources.speech.path,
        &pinned,
        9_600..1 << 32,
        (RATE, 2),
        None,
        &cancel,
        |chunk| {
            blocks += 1;
            assert_eq!(Arc::strong_count(&held), 3);
            assert_eq!(&chunk[..2], &[0.25, 0.125]);
            cancel.cancel();
            Ok(true)
        },
    );
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert_eq!(blocks, 1);
    assert_eq!(Arc::strong_count(&held), 2);
}

#[test]
fn a_review_read_refuses_unselected_short_or_overlapping_sound() {
    let sources = movie("movie.mkv", 200, None);
    let overlap = movie(
        "movie.mkv",
        0,
        Some(r"setts=ts=TS-max(0\,min(50\,(TS-700)/2))"),
    );
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let pinned = sources.pinned.source(SPEECH).unwrap();
    let video = pinned.clone().with_selected_streams(Some(0), None).unwrap();
    let disputed = overlap.pinned.source(SPEECH).unwrap();
    for (rate, channels) in [(RATE, 2), (16_000, 1)] {
        let read = |source: &CertifiedSource, start_ms: u64| {
            let start = start_ms * u64::from(rate) / 1000;
            AudioDecoder::review_recording(
                &sources.speech.path,
                source,
                start..start + u64::from(rate) / 10,
                (rate, channels),
                None,
                &ExportCancellation::default(),
                |_| Ok(true),
            )
        };
        read(&pinned, 200).unwrap();
        assert!(read(&video, 200).is_err());
        assert!(read(&pinned, 1750).is_err());
        assert!(read(&disputed, 650).is_err());
    }
}

#[test]
fn certified_matroska_has_a_picture_at_frame_zero() {
    use crate::{cache::FrameCache, decode::VideoDecoder, frame::WorkingFrame};

    for offset in [-200, 0, 200] {
        let sources = movie("movie.mkv", offset, None);
        let pinned = sources.pinned.source(SPEECH).unwrap();
        let _deny = crate::locator::DenyLocatorOpens::enter();
        let asset = &sources.speech;
        let Operation::SetAssetColorDescription {
            color_description, ..
        } = kinewright_core::assume_rec709_operation(SPEECH, &asset.color_description)
        else {
            unreachable!()
        };
        let mut video = VideoDecoder::open_certified(
            &asset.path,
            asset.fps,
            None,
            &color_description,
            None,
            &pinned,
            None,
        )
        .unwrap();
        let mut frames = FrameCache::<WorkingFrame>::new(2);
        video
            .decode_window(TimeCode::ZERO, TimeCode::ZERO, &mut frames)
            .unwrap();
        assert!(frames.contains(TimeCode::ZERO), "offset {offset}");
        video
            .decode_window_sequential(TimeCode(1), TimeCode(1), &mut frames)
            .unwrap();
        assert!(frames.contains(TimeCode(1)), "offset {offset}");
    }
}

#[test]
fn certified_matroska_counts_sound_from_the_first_picture() {
    for (offset, expected) in [(0, 76_800), (200, 86_400), (-200, 67_200)] {
        let sources = movie("movie.mkv", offset, None);
        let path = &sources.speech.path;
        let cancel = ExportCancellation::default();
        assert_eq!(
            crate::audio::decoded_audio_frames(path, &cancel).unwrap(),
            expected
        );
        let pinned = sources.pinned.source(SPEECH).unwrap();
        let _deny = crate::locator::DenyLocatorOpens::enter();
        assert_eq!(
            crate::audio::count_audio_frames(path, Some(&pinned), &cancel).unwrap(),
            expected,
            "offset {offset}"
        );
    }
}
