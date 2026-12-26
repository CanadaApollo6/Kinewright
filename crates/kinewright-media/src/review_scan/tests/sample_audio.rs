use super::*;
use crate::review_scan::plan::Plan;
use crate::review_scan::speech::JoinVerdict;
use kinewright_core::{AudioEdit, Operation};

/// The same 200..1200 ms selection on a frame clip, in a shot edited in
/// samples, then on a main timeline sample clip. The stream sounds at
/// 0..160 and 600..900 ms. The movie has two seconds of picture.
fn review(offset_ms: i32, gap: bool) -> (sound::SourceSound, speech::JoinScan) {
    crate::initialize_ffmpeg().unwrap();
    let directory = TempDirectory::new("review-recording");
    let mut path = directory.path("movie.mkv");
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
    if gap {
        let gapped = directory.path("gap.mkv");
        run_ffmpeg(
            &[
                "-i",
                path.to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:a",
                r"setts=ts=TS+gte(TS\,700)*30",
            ],
            &gapped,
        );
        path = gapped;
    }
    let pinned = certify(&path)
        .with_selected_streams(Some(0), Some(1))
        .unwrap();
    let sources = Sources {
        directory,
        look: Look::default(),
        heads: Vec::new(),
        speech: asset(&path, SPEECH, &pinned),
        music: asset(&path, MUSIC, &pinned),
        pinned: Pinned(BTreeMap::from([(SPEECH, pinned)])),
    };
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
    let (mut doc, mut expected) = frozen(&sources, &cut);
    doc.tracks[0].kind = TrackKind::Audio;
    expected.segments.retain(|s| s.id.lane == ReviewLane::Audio);
    let decoded_frames = u64::try_from(1600 + offset_ms + if gap { 30 } else { 0 }).unwrap() * 48;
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
            let shift = if i == 0 { 0 } else { offset_ms };
            // A known word within the second burst supplies the voice level.
            let at = segment.output.start.floor() + u64::try_from(550 + shift).unwrap() * 1000;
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
    let settings = settings(&doc, false);
    let pcm = crate::export::mix_audio(&doc, &settings).unwrap();
    let frames = raw_frames((0..cut.frames).map(|_| vec![16; WIDTH * HEIGHT]), false);
    let encoded = encode_raw(&sources, "cut", &frames, &pcm, PLAIN);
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
    let (sources, _) = review(200, false);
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
    let (_, joins) = review(200, false);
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
    let (sources, _) = review(-200, false);
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    for part in [1, 2] {
        assert_eq!(sounding_hops(&sources, part), (20..50).collect::<Vec<_>>());
    }
}

#[test]
fn a_real_packet_gap_is_silent_only_on_the_recording_clock() {
    let (sources, _) = review(0, true);
    assert_eq!(sounding_hops(&sources, 0), (40..70).collect::<Vec<_>>());
    for part in [1, 2] {
        assert_eq!(
            sounding_hops(&sources, part),
            (40..50).chain(53..73).collect::<Vec<_>>()
        );
    }
}
