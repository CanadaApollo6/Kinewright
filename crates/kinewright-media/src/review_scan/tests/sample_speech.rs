use super::*;
use crate::audio::{AudioMixer, count_audio_frames};
use crate::owned_io::{ManifestFonts, PlaybackInputs};
use kinewright_core::{AudioEdit, Operation, SampleGain};

fn recording(delay: &str) -> Sources {
    crate::initialize_ffmpeg().unwrap();
    let directory = TempDirectory::new("sample-speech");
    let wave = directory.path("speech.wav");
    let movie = directory.path("source.mkv");
    let look = Look::default();
    let pcm: Vec<_> = (0..sample_of_frame(SOURCE_FRAMES))
        .flat_map(|n| voice(n, look))
        .collect();
    std::fs::write(&wave, wav_f32(&pcm, RATE, 2)).unwrap();
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=128x72:r=30:d=6",
            "-itsoffset",
            delay,
            "-i",
            wave.to_str().unwrap(),
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        &movie,
    );
    let pinned = certify(&movie)
        .with_selected_streams(Some(0), Some(1))
        .unwrap();
    Sources {
        directory,
        look,
        heads: Vec::new(),
        speech: asset(&movie, SPEECH, &pinned),
        music: asset(&movie, MUSIC, &pinned),
        pinned: Pinned(BTreeMap::from([(SPEECH, pinned)])),
    }
}

fn sample_cut(sources: &Sources, cut: &Cut, clips: &[ClipId]) -> (Document, ReviewExpectations) {
    let (mut doc, mut expected) = frozen(sources, cut);
    doc.media_pool.retain(|asset| asset.id == SPEECH);
    doc.tracks[0].kind = TrackKind::Audio;
    expected.segments.retain(|s| s.id.lane == ReviewLane::Audio);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let decoded_frames = count_audio_frames(
        &sources.speech.path,
        Some(&sources.pinned.source(SPEECH).unwrap()),
        &ExportCancellation::default(),
    )
    .unwrap();
    for &clip in clips {
        Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::Convert { decoded_frames },
        }
        .apply(&mut doc)
        .unwrap();
    }
    (doc, expected)
}

fn mix_cut(sources: &Sources, doc: &Document) -> Vec<f32> {
    doc.validate().unwrap();
    let playback = PlaybackInputs::admit(
        Arc::new(doc.clone()),
        sources.pinned.0.clone(),
        Arc::new(crate::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    AudioMixer::for_range(doc, TimeCode::ZERO..doc.duration, RATE, 2, Some(&playback))
        .unwrap()
        .render_remaining()
        .unwrap()
}

fn encode_mix(sources: &Sources, doc: &Document, pcm: &[f32]) -> Encoded {
    let picture = raw_frames((0..doc.duration.0).map(|_| vec![16; WIDTH * HEIGHT]), false);
    encode_raw(sources, "mix", &picture, pcm, PLAIN)
}

fn review(
    sources: &Sources,
    doc: &Document,
    expected: &ReviewExpectations,
    encoded: &Encoded,
) -> ReviewCheckReport {
    let _deny = crate::locator::DenyLocatorOpens::enter();
    check_review_artifact(
        &File::open(&encoded.path).unwrap(),
        &ReviewScanInputs {
            timing: &encoded.timing,
            expectations: expected,
            document: doc,
            settings: &settings(doc, false),
            sources: &sources.pinned,
        },
        &TechnicalScanConfig::default(),
        &RetainedSpeechConfig::default(),
        &ExportCancellation::default(),
    )
    .unwrap()
}

#[test]
fn untranscribed_sample_cuts_keep_both_edges_without_borrowing_stream_words() {
    let sources = recording("0.2");
    let cut = Cut {
        parts: vec![
            Part {
                source: 0..60,
                at: 0,
            },
            Part {
                source: 18..21,
                at: 60,
            },
        ],
        frames: 63,
        ..standard_cut()
    };
    let (doc, mut expected) = sample_cut(&sources, &cut, &[ClipId(2)]);
    // Only "today" is transcribed. The delayed first burst now spans
    // 500..800 ms, so both sample cuts at 600 and 700 ms land in sound.
    let word = expected.kept_words.known().nth(1).unwrap().clone();
    let absent = AbsenceProof::NoRecognizedSpeechInKeptRanges;
    expected.speech_windows = inventory(vec![word.output.clone()], absent);
    expected.kept_words = inventory(vec![word], absent);
    let pcm = mix_cut(&sources, &doc);
    let burst = &pcm[2 * sample_of_frame(60)..2 * sample_of_frame(63)];
    assert!(burst.iter().any(|v| v.abs() > 0.05));
    let encoded = encode_mix(&sources, &doc, &pcm);
    let row = review(&sources, &doc, &expected, &encoded).speech;
    let joins = |row: &ReviewRowReport| {
        let coverage = row
            .coverage
            .iter()
            .find(|c| c.unit == CoverageUnit::Joins)
            .unwrap();
        (coverage.checked, coverage.expected)
    };
    assert_eq!(joins(&row), (1, 3), "{row:?}");
    assert_eq!(row.result, ReviewRowResult::Unknown);
    let unmeasured: Vec<_> = row
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::JoinUnmeasured)
        .map(|f| f.output_us)
        .collect();
    assert_eq!(unmeasured, [[2_000_000; 2], [2_100_000; 2]]);

    expected.speech_windows = inventory(Vec::new(), absent);
    expected.kept_words = inventory(Vec::new(), absent);
    let row = review(&sources, &doc, &expected, &encoded).speech;
    assert_eq!(joins(&row), (0, 0));
    assert_pass("no retained words", &row);
}

#[test]
fn sample_gain_keys_over_one_word_are_heard_on_main_and_inside_a_shot() {
    let sources = recording("0");
    let (mut doc, mut expected) = sample_cut(&sources, &standard_cut(), &[ClipId(1), ClipId(2)]);
    for clip in [ClipId(1), ClipId(2)] {
        // The middle word of each two-second clip plays 30 dB down.
        let gain = [(38_400, 0), (40_800, -300), (64_800, -300), (67_200, 0)]
            .map(|(at, tenth_db)| SampleGain { at, tenth_db });
        Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::Shape {
                fade_in: 0,
                fade_out: 0,
                gain: gain.to_vec(),
            },
        }
        .apply(&mut doc)
        .unwrap();
    }
    into_shot(&mut doc, &mut expected, |_| {});
    let mut pcm = mix_cut(&sources, &doc);
    let encoded = encode_mix(&sources, &doc, &pcm);
    let report = review(&sources, &doc, &expected, &encoded);
    assert_pass("sample gain", &report.speech);
    assert!(!report.defects.has(gain_changed), "{:?}", report.defects);

    pcm[2 * sample_of_us(2_900_000)..2 * sample_of_us(3_300_000)].fill(0.0);
    let encoded = encode_mix(&sources, &doc, &pcm);
    let missing = review(&sources, &doc, &expected, &encoded).speech;
    assert!(
        missing.has(|k| matches!(k, FindingKind::WordMissing { word_index: 5, .. })),
        "{missing:?}"
    );
}

#[test]
fn static_sample_clip_gains_remain_comparable_on_main_and_inside_a_shot() {
    let sources = recording("0");
    let (mut doc, mut expected) = sample_cut(&sources, &standard_cut(), &[ClipId(1), ClipId(2)]);
    doc.tracks[0].clips[0].audio_gain_tenth_db = -90;
    into_shot(&mut doc, &mut expected, |_| {});
    let encoded = encode_mix(&sources, &doc, &mix_cut(&sources, &doc));
    let report = review(&sources, &doc, &expected, &encoded);
    assert_pass("static gain", &report.speech);
    assert!(!report.defects.has(gain_changed), "{:?}", report.defects);
}

#[test]
fn a_shot_starts_one_second_into_the_recordings_fade() {
    let sources = recording("0");
    let mut longer = standard_cut();
    longer.parts[1].source.start = 60;
    longer.frames = 150;
    let (mut doc, _) = sample_cut(&sources, &longer, &[ClipId(2)]);
    Operation::EditSampleAudio {
        clip: ClipId(2),
        edit: AudioEdit::Shape {
            fade_in: 0,
            fade_out: 144_000,
            gain: Vec::new(),
        },
    }
    .apply(&mut doc)
    .unwrap();
    // Showing the last two seconds of the shot restores the standard cut.
    let (_, mut expected) = frozen(&sources, &standard_cut());
    expected.segments.retain(|s| s.id.lane == ReviewLane::Audio);
    into_shot(&mut doc, &mut expected, |_| {});
    doc.tracks[0].clips[1].source_range.start = TimeCode(30);
    doc.duration = expected.output_frames;
    let encoded = encode_mix(&sources, &doc, &mix_cut(&sources, &doc));
    let report = review(&sources, &doc, &expected, &encoded);
    assert_pass("cropped fade", &report.speech);
    assert!(!report.defects.has(gain_changed), "{:?}", report.defects);

    let report = review(&sources, &doc, &expected, &resample(&sources, &encoded));
    assert_eq!(report.speech.result, ReviewRowResult::Unknown);
    assert!(
        report.defects.findings.iter().any(|finding| {
            matches!(finding.kind, FindingKind::SoundNotCompared { .. })
                && finding.output_us == [2_000_000, 4_000_000]
        }),
        "{:?}",
        report.defects
    );
    assert!(
        report
            .speech
            .coverage
            .iter()
            .any(|c| c.unit == CoverageUnit::Words && (c.checked, c.expected) == (3, 6)),
        "{:?}",
        report.speech
    );
}

#[test]
fn spectral_attenuation_is_part_of_the_expected_sound_on_main_and_in_a_shot() {
    let sources = recording("0");
    let (mut doc, mut expected) = sample_cut(&sources, &standard_cut(), &[ClipId(1), ClipId(2)]);
    let dry = mix_cut(&sources, &doc);
    for (clip, start) in [(ClipId(1), 0), (ClipId(2), 144_000)] {
        Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::SpectralRepair {
                repair: Some(kinewright_core::SpectralCorrection {
                    frames: start + 38_400..start + 67_200,
                    band_hz: 0..24_000,
                    attenuation_tenth_db: 300,
                    enabled: true,
                }),
            },
        }
        .apply(&mut doc)
        .unwrap();
    }
    into_shot(&mut doc, &mut expected, |_| {});
    let mut pcm = mix_cut(&sources, &doc);
    for start in [0, 96_000] {
        let middle = 2 * (start + 43_200)..2 * (start + 62_400);
        let peak = |samples: &[f32]| samples.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
        assert!(peak(&pcm[middle.clone()]) < 0.05 * peak(&dry[middle]));
    }
    let encoded = encode_mix(&sources, &doc, &pcm);
    let report = review(&sources, &doc, &expected, &encoded);
    assert_pass("spectral repair", &report.speech);
    assert!(!report.defects.has(gain_changed), "{:?}", report.defects);

    pcm[2 * sample_of_us(2_900_000)..2 * sample_of_us(3_300_000)].fill(0.0);
    let encoded = encode_mix(&sources, &doc, &pcm);
    let missing = review(&sources, &doc, &expected, &encoded).speech;
    assert!(
        missing.has(|k| matches!(k, FindingKind::WordMissing { word_index: 5, .. })),
        "{missing:?}"
    );
}

fn resample(sources: &Sources, encoded: &Encoded) -> Encoded {
    let path = sources.directory.path("resampled.mp4");
    run_ffmpeg(
        &[
            "-i",
            encoded.path.to_str().unwrap(),
            "-c:v",
            "copy",
            "-ar",
            "44100",
            "-c:a",
            "aac",
        ],
        &path,
    );
    let timing =
        crate::inspect_review_output(File::open(&path).unwrap(), &ExportCancellation::default())
            .unwrap();
    Encoded { path, timing }
}

#[test]
fn resampled_review_uses_the_exact_trim_to_decide_if_a_repair_is_audible() {
    let sources = recording("0");
    let (base, expected) = sample_cut(&sources, &standard_cut(), &[ClipId(1), ClipId(2)]);
    let instant = |frame: u64| {
        kinewright_core::ExactMicros::new(u128::from(frame) * 1_000_000, 48_000).unwrap()
    };
    // At 44.1 kHz, the start and end each share a rounded position
    // with a distinct 48 kHz sample. Only the overlapping part needs DSP.
    for (stop, start, overlapping) in [(48_001, 192_012, 1), (48_002, 192_013, 0)] {
        let mut doc = base.clone();
        let mut expected = expected.clone();
        let first = &mut expected.segments[0];
        first.source.start = instant(48_001);
        first.output.start = instant(48_001);
        first.project.start = TimeCode(30);
        let second = &mut expected.segments[1];
        second.source.end = instant(192_013);
        second.output.end = instant(144_013);
        second.project.end = TimeCode(91);
        for (clip, frames, source) in [
            (ClipId(1), 0..stop, 48_001..96_000),
            (ClipId(2), start..240_000, 144_000..192_013),
        ] {
            let repair = kinewright_core::SpectralCorrection {
                frames,
                band_hz: 0..24_000,
                attenuation_tenth_db: 300,
                enabled: true,
            };
            for edit in [
                AudioEdit::SpectralRepair {
                    repair: Some(repair),
                },
                AudioEdit::Trim { source },
            ] {
                Operation::EditSampleAudio { clip, edit }
                    .apply(&mut doc)
                    .unwrap();
            }
        }
        into_shot(&mut doc, &mut expected, |_| {});
        expected.output_frames = doc.duration;
        let encoded = encode_mix(&sources, &doc, &mix_cut(&sources, &doc));
        let file = resample(&sources, &encoded);
        let inputs = ReviewScanInputs {
            timing: &file.timing,
            expectations: &expected,
            document: &doc,
            settings: &settings(&doc, false),
            sources: &sources.pinned,
        };
        let plan = crate::review_scan::plan::Plan::new(&inputs);
        let scan = crate::review_scan::sound::scan(
            &File::open(&file.path).unwrap(),
            &inputs,
            &plan,
            &TechnicalScanConfig::default(),
            &ExportCancellation::default(),
        )
        .unwrap();
        assert_eq!(scan.output.unwrap().rate, 44_100);
        let measured = &scan.sources;
        assert_eq!(measured.failed.len(), 1, "{:?}", measured.failed);
        let (part, reason) = &measured.failed[0];
        assert_eq!(*part, overlapping, "{:?}", measured.failed);
        assert!(reason.contains("spectral comparison"), "{reason}");
        let overlapping = u32::try_from(overlapping).unwrap();
        assert!(measured.hops.iter().any(|hop| hop.part == 1 - overlapping));
        assert!(!measured.hops.iter().any(|hop| hop.part == overlapping));
    }
}
