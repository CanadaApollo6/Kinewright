use std::{f64::consts::TAU, ops::Range};

use kinewright_media::spectral::{
    BIN_HZ, BINS, HOP, MAX_QUERY_FRAMES, SpectralError, SpectralRepair, StereoExcerpt, spectrogram,
    spectrogram_input,
};

fn excerpt(samples: &[f32]) -> StereoExcerpt<'_> {
    StereoExcerpt {
        source_frames: samples.len() as u64 / 2,
        start: 0,
        samples,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn tone(frame: u32, hz: f64) -> f32 {
    (TAU * hz * f64::from(frame) / 48_000.0).sin() as f32
}

fn stereo(frames: u32, sample: impl Fn(u32) -> [f32; 2]) -> Vec<f32> {
    (0..frames).flat_map(sample).collect()
}

fn slice(samples: &[f32], range: Range<u64>) -> &[f32] {
    &samples[2 * usize::try_from(range.start).unwrap()..2 * usize::try_from(range.end).unwrap()]
}

#[test]
fn opposite_phases_stay_visible_on_the_same_grid_after_a_seek() {
    let samples = stereo(12_345, |frame| {
        let value = 0.5 * tone(frame, if frame < 5_000 { 3_000.0 } else { 6_000.0 });
        [value, -value]
    });
    let source = excerpt(&samples);
    let whole = spectrogram(source, 0..source.source_frames).unwrap();
    let view = 3_031..7_301;
    let read = spectrogram_input(source.source_frames, view.clone()).unwrap();
    assert_eq!(read, 1_792..8_448);
    let part = spectrogram(guarded(&samples, read), view.clone()).unwrap();
    assert_eq!(part.frames, view);
    assert_eq!(part.columns, whole.columns[5..15]);
    assert_eq!(part.column_frames(0), Some(3_031..3_072));
    assert_eq!(part.column_frames(9), Some(7_168..7_301));
    assert_eq!(part.column_frames(10), None);
    assert_eq!(whole.column_frames(24), Some(24 * HOP..12_345));
    let column = &part.columns[0];
    let (peak, db) = column
        .iter()
        .enumerate()
        .max_by_key(|(_, db)| **db)
        .unwrap();
    assert_eq!(peak, 128);
    assert!((128.0 * BIN_HZ - 3_000.0).abs() < f64::EPSILON);
    assert_eq!(*db, -60);
    assert_eq!(part.columns[9][128], -1_200);
    assert_eq!(part.columns[9][256], -60);
    assert!((f64::from(u32::try_from(BINS - 1).unwrap()) * BIN_HZ - 24_000.0).abs() < f64::EPSILON);
}

#[test]
fn analysis_refuses_invalid_or_missing_context_before_allocating() {
    let samples = vec![0.0; 8_192];
    let source = excerpt(&samples);
    assert_eq!(
        spectrogram_input(4_096, 5..5),
        Err(SpectralError::InvalidRange)
    );
    assert_eq!(
        spectrogram_input(4_096, 0..4_097),
        Err(SpectralError::InvalidRange)
    );
    assert_eq!(
        spectrogram_input(u64::MAX, 0..MAX_QUERY_FRAMES + 1),
        Err(SpectralError::OverBudget)
    );
    assert_eq!(
        spectrogram(
            StereoExcerpt {
                start: 1,
                samples: &samples[2..],
                ..source
            },
            0..1
        )
        .unwrap_err(),
        SpectralError::MissingContext
    );
    assert_eq!(
        spectrogram(
            StereoExcerpt {
                samples: &samples[..7],
                ..source
            },
            0..1
        )
        .unwrap_err(),
        SpectralError::InvalidPcm
    );
    let silence = spectrogram(source, 0..1).unwrap();
    assert_eq!(silence.columns, vec![[-1_200; BINS]]);
}

fn whistle() -> SpectralRepair {
    SpectralRepair {
        frames: 12_000..36_000,
        band_hz: 2_930..3_070,
        attenuation_tenth_db: 300,
    }
}

fn guarded(samples: &[f32], read: Range<u64>) -> StereoExcerpt<'_> {
    StereoExcerpt {
        start: read.start,
        samples: slice(samples, read),
        ..excerpt(samples)
    }
}

// Synchronous detection over a whole number of periods, independent of the STFT.
#[allow(clippy::cast_precision_loss)]
fn level(samples: &[f32], hz: f64) -> f64 {
    let mut real = 0.0;
    let mut imag = 0.0;
    for (frame, &value) in samples.iter().step_by(2).enumerate() {
        let (s, c) = (TAU * hz * frame as f64 / 48_000.0).sin_cos();
        real += c * f64::from(value);
        imag += s * f64::from(value);
    }
    20.0 * (real.hypot(imag) * 4.0 / samples.len() as f64).log10()
}

#[test]
fn short_whistle_drops_while_voice_and_neighbour_stay() {
    let edit = whistle();
    let samples = stereo(48_000, |frame| {
        let voice = 0.3 * tone(frame, 440.0) + 0.2 * tone(frame, 3_156.0);
        let noise = if (12_000..36_000).contains(&frame) {
            0.4 * tone(frame, 3_004.0)
        } else {
            0.0
        };
        [voice + noise, -noise]
    });
    let output = edit.apply(excerpt(&samples), 0..48_000).unwrap();
    assert_eq!(output.len(), samples.len());
    assert_eq!(&output[..24_000], &samples[..24_000]);
    assert_eq!(&output[72_000..], &samples[72_000..]);
    let delta =
        |hz| level(slice(&output, 18_000..30_000), hz) - level(slice(&samples, 18_000..30_000), hz);
    eprintln!(
        "synthetic dB change: whistle {:.5}, neighbour {:.5}, voice {:.5}",
        delta(3_004.0),
        delta(3_156.0),
        delta(440.0)
    );
    assert!((delta(3_004.0) + 30.0).abs() < 0.1);
    assert!(delta(3_156.0).abs() < 0.05);
    assert!(delta(440.0).abs() < 0.001);
    let peak_error = (18_000..30_000)
        .map(|frame| {
            let expected = -0.4 * 10.0_f32.powf(-1.5) * tone(frame, 3_004.0);
            (output[frame as usize * 2 + 1] - expected).abs()
        })
        .fold(0.0_f32, f32::max);
    eprintln!("right whistle peak error {peak_error:.7}");
    assert!(peak_error < 0.0002);
}

#[test]
fn exact_chunks_and_overlapping_seeks_with_only_the_declared_guard() {
    let edit = SpectralRepair {
        frames: 37..11_111,
        ..whistle()
    };
    let samples = stereo(11_111, |frame| {
        [tone(frame, 3_000.0), tone(frame + 2, 3_019.0)]
    });
    let whole = edit.apply(excerpt(&samples), 0..11_111).unwrap();
    assert_eq!(whole.len(), samples.len());
    assert_eq!(
        edit.required_input(11_111, 3_000..4_000).unwrap(),
        1_280..5_888
    );
    for range in [
        0..37,
        37..255,
        255..256,
        256..2_097,
        2_097..8_541,
        8_541..11_111,
        3_000..4_000,
        10_099..10_100,
    ] {
        let read = edit.required_input(11_111, range.clone()).unwrap();
        let part = edit.apply(guarded(&samples, read), range.clone()).unwrap();
        assert_eq!(part.len(), slice(&whole, range.clone()).len());
        assert!(part.iter().all(|s| s.is_finite()));
        assert!(
            part.iter()
                .zip(slice(&whole, range))
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}

#[test]
fn full_band_impulses_keep_their_time_and_channel_at_both_source_ends() {
    let samples = stereo(4_717, |frame| match frame {
        0 | 257 | 4_716 => [1.0, 0.0],
        2_048 => [0.0, -0.5],
        _ => [0.0; 2],
    });
    let edit = SpectralRepair {
        frames: 0..4_717,
        band_hz: 0..24_000,
        attenuation_tenth_db: 200,
    };
    let result = edit.apply(excerpt(&samples), edit.frames.clone()).unwrap();
    assert_eq!(result.len(), samples.len());
    for (before, after) in samples.iter().zip(&result) {
        assert!((after - 0.1 * before).abs() < 1e-7);
    }
    let tiny = SpectralRepair {
        frames: 0..1,
        ..edit
    };
    let pair = tiny.apply(excerpt(&[1.0, -1.0]), 0..1).unwrap();
    assert_eq!(pair, [0.1, -0.1]);
}

#[test]
fn no_step_in_constant_audio_and_no_click_for_a_one_frame_edit() {
    let samples = vec![1.0; 96_000];
    let mut edit = SpectralRepair {
        band_hz: 0..24_000,
        attenuation_tenth_db: 1_200,
        ..whistle()
    };
    let output = edit.apply(excerpt(&samples), 0..48_000).unwrap();
    let peak_step = output
        .windows(3)
        .map(|w| (w[2] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    eprintln!("maximum unit DC step {peak_step:.7}");
    assert!(peak_step < 0.0066);
    // A 5 ms fade covers 240 stereo frames, sampled at their centres.
    for step in [0_u32, 119, 120, 239, 240] {
        let phase = ((f64::from(step) + 0.5) / 240.0).min(1.0);
        let expected = 1.0 - (1.0 - 1e-6) * (phase * TAU / 4.0).sin().powi(2);
        for frame in [
            edit.frames.start + u64::from(step),
            edit.frames.end - 1 - u64::from(step),
        ] {
            let pair = slice(&output, frame..frame + 1);
            assert!(
                (f64::from(pair[0]) - expected).abs() < 1e-7,
                "frame {frame}"
            );
        }
    }
    assert!(output[48_000].abs() < 0.000_002);
    assert!(
        output
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| pair[0].to_bits() == pair[1].to_bits())
    );
    edit.frames = 15_001..15_002;
    let tiny = edit.apply(excerpt(&samples), 15_000..15_003).unwrap();
    assert_eq!(tiny[0].to_bits(), 1.0_f32.to_bits());
    assert!(tiny[2] > 0.99998 && tiny[2] < 1.0);
    assert_eq!(tiny[4].to_bits(), 1.0_f32.to_bits());
}

#[test]
fn bypass_and_disjoint_queries_need_no_guard_and_copy_signed_zero() {
    let samples = [-0.0, 0.0, 0.7, -0.9];
    for (edit, start) in [
        (whistle(), 10),
        (
            SpectralRepair {
                attenuation_tenth_db: 0,
                ..whistle()
            },
            20_100,
        ),
    ] {
        let input = StereoExcerpt {
            start,
            samples: &samples,
            source_frames: 48_000,
        };
        let frames = start..start + 2;
        assert_eq!(edit.required_input(48_000, frames.clone()).unwrap(), frames);
        let output = edit.apply(input, frames).unwrap();
        assert!(
            samples
                .iter()
                .zip(output)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}

#[test]
fn rejects_invalid_repairs_truncated_guards_and_nonfinite_audio() {
    let query = |edit: SpectralRepair| edit.required_input(48_000, 15_000..15_300);
    for band_hz in [50..50, 23_999..24_001] {
        assert_eq!(
            query(SpectralRepair {
                band_hz,
                ..whistle()
            }),
            Err(SpectralError::InvalidBand)
        );
    }
    assert_eq!(
        query(SpectralRepair {
            attenuation_tenth_db: 1_201,
            ..whistle()
        }),
        Err(SpectralError::InvalidAttenuation)
    );
    assert_eq!(
        query(SpectralRepair {
            frames: 1..48_001,
            ..whistle()
        }),
        Err(SpectralError::InvalidRange)
    );
    assert_eq!(
        whistle().required_input(u64::MAX, 1..u64::MAX),
        Err(SpectralError::OverBudget)
    );
    let read = query(whistle()).unwrap();
    let mut samples = vec![0.0; 96_000];
    for short in [read.start + 1..read.end, read.start..read.end - 1] {
        assert_eq!(
            whistle().apply(guarded(&samples, short), 15_000..15_300),
            Err(SpectralError::MissingContext)
        );
    }
    samples[30_001] = f32::NAN;
    assert_eq!(
        whistle().apply(excerpt(&samples), 15_000..15_300),
        Err(SpectralError::InvalidPcm)
    );
    assert_eq!(
        spectrogram(excerpt(&samples), 15_000..15_300),
        Err(SpectralError::InvalidPcm)
    );
}

#[test]
fn last_partial_column_and_repair_work_near_the_source_clock_limit() {
    let end = u64::MAX;
    let view = end - 2..end;
    let edit = SpectralRepair {
        frames: 0..end,
        ..whistle()
    };
    let read = edit.required_input(end, view.clone()).unwrap();
    assert!(end - read.start <= 2_049);
    let pcm = stereo(7_167, |frame| [tone(frame, 3_017.0), tone(frame, 7_030.0)]);
    let origin = end - 7_167;
    assert_eq!(origin % HOP, 0);
    let input = StereoExcerpt {
        start: read.start,
        source_frames: end,
        samples: slice(&pcm, read.start - origin..7_167),
    };
    let graph = spectrogram(input, view.clone()).unwrap();
    assert_eq!(graph.column_frames(0), Some(view.clone()));
    let repaired = edit.apply(input, view).unwrap();
    assert_eq!(repaired.len(), 4);
    assert!(repaired.iter().all(|x| x.is_finite()));
    let local = 7_165..7_167;
    let near_zero = spectrogram(excerpt(&pcm), local.clone()).unwrap();
    assert_eq!(graph.columns, near_zero.columns);
    let short = SpectralRepair {
        frames: 0..7_167,
        ..edit
    };
    assert_eq!(repaired, short.apply(excerpt(&pcm), local).unwrap());
}

#[test]
fn ami_speech_with_a_short_whistle_moves_closer_to_the_clean_recording() {
    use kinewright_core::{ExportCancellation, Rational, TimeCode};
    use kinewright_media::{decode_audio_range, initialize_ffmpeg};

    initialize_ffmpeg().unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ami-es2002a-90-102.wav");
    let clean = decode_audio_range(
        &source,
        Rational::new(1, 1).unwrap(),
        TimeCode(0),
        TimeCode(12),
        48_000,
        2,
        &ExportCancellation::default(),
    )
    .unwrap();
    let energy = |pcm: &[f32]| pcm.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
    assert_eq!(clean.len(), 12 * 96_000);
    let (second, speech) = clean
        .chunks(96_000)
        .enumerate()
        .max_by(|(_, a), (_, b)| energy(a).total_cmp(&energy(b)))
        .unwrap();
    assert!(energy(speech) > 0.1);
    let mut dirty = speech.to_vec();
    for frame in 12_000..36_000 {
        let noise = 0.1 * tone(frame, 3_004.0);
        for channel in 0..2 {
            dirty[frame as usize * 2 + channel] += noise;
        }
    }
    let output = whistle().apply(excerpt(&dirty), 0..48_000).unwrap();
    let error = |pcm: &[f32]| {
        pcm.iter()
            .zip(speech)
            .map(|(a, b)| f64::from(a - b).powi(2))
            .sum::<f64>()
    };
    let improvement = 10.0 * (error(&dirty) / error(&output)).log10();
    let centre = |pcm: &[f32]| level(slice(pcm, 18_000..30_000), 3_004.0);
    let drop = centre(&dirty) - centre(&output);
    eprintln!(
        "AMI second {second}: whistle drop {drop:.3} dB, error energy improvement {improvement:.3} dB"
    );
    assert!(improvement > 18.0);
    assert!(drop > 28.0);
    assert_eq!(&output[..24_000], &speech[..24_000]);
    assert_eq!(&output[72_000..], &speech[72_000..]);
}

#[test]
fn dc_and_nyquist_have_single_sided_levels_and_independent_channels() {
    let samples = stereo(4_096, |frame| {
        [0.5, if frame % 2 == 0 { 1.0 } else { -1.0 }]
    });
    let graph = spectrogram(excerpt(&samples), 2_000..2_001).unwrap();
    assert_eq!(graph.columns[0][0], -60);
    assert_eq!(graph.columns[0][BINS - 1], 0);
    let edit = SpectralRepair {
        frames: 0..4_096,
        band_hz: 23_900..24_000,
        attenuation_tenth_db: 200,
    };
    let pair = edit.apply(excerpt(&samples), 2_000..2_001).unwrap();
    assert_eq!(pair, [0.5, 0.1]);
}

#[test]
fn rejects_overflow_in_the_decode_extent_or_the_repaired_pcm() {
    let malformed = StereoExcerpt {
        start: u64::MAX,
        source_frames: u64::MAX,
        samples: &[0.0, 0.0],
    };
    assert_eq!(spectrogram(malformed, 0..1), Err(SpectralError::InvalidPcm));
    let samples = stereo(4_096, |frame| {
        [if frame == 2_000 { f32::MAX } else { f32::MIN }; 2]
    });
    let edit = SpectralRepair {
        frames: 0..4_096,
        band_hz: 0..200,
        ..whistle()
    };
    assert_eq!(
        edit.apply(excerpt(&samples), 2_000..2_001),
        Err(SpectralError::SampleOverflow)
    );
}
