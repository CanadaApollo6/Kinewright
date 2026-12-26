use std::{f64::consts::TAU, ops::Range};

use kinewright_media::spectral::{
    BIN_HZ, BINS, HOP, MAX_QUERY_FRAMES, SpectralError, StereoExcerpt, spectrogram,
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
    &samples[2 * range.start as usize..2 * range.end as usize]
}

#[test]
fn opposite_phases_stay_visible_on_the_same_grid_after_a_seek() {
    let samples = stereo(12_345, |frame| {
        let value = 0.5 * tone(frame, 3_000.0);
        [value, -value]
    });
    let source = excerpt(&samples);
    let whole = spectrogram(source, 0..source.source_frames).unwrap();
    let view = 3_031..7_301;
    let read = spectrogram_input(source.source_frames, view.clone()).unwrap();
    assert_eq!(read, 1_792..8_448);
    let part = spectrogram(
        StereoExcerpt {
            start: read.start,
            samples: slice(&samples, read),
            ..source
        },
        view.clone(),
    )
    .unwrap();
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
    assert_eq!(peak as f64 * BIN_HZ, 3_000.0);
    assert_eq!(*db, -60);
    assert_eq!((BINS - 1) as f64 * BIN_HZ, 24_000.0);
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
