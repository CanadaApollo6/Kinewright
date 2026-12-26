//! Bounded 48 kHz stereo analysis and repair on the absolute source clock.
//! Run on a worker. Each query allocates its own output and FFT scratch.

use std::ops::Range;

use crate::spectrum::{Complex, forward_fft, hann_window};

const RATE: u32 = crate::export::AUDIO_RATE;
const WINDOW: usize = 2_048;
/// Sample frames per column, aligned to multiples of this hop from source zero.
pub const HOP: u64 = (WINDOW / 4) as u64;
/// Nonnegative frequencies, including DC and Nyquist.
pub const BINS: usize = WINDOW / 2 + 1;
/// Bin k is centred at k times this frequency in hertz.
pub const BIN_HZ: f64 = RATE as f64 / WINDOW as f64;
pub const MAX_QUERY_FRAMES: u64 = 30 * RATE as u64;

/// A borrowed decode. Only the physical source edges allow zero padding.
#[derive(Clone, Copy, Debug)]
pub struct StereoExcerpt<'a> {
    /// Total source length, including frames outside this decode.
    pub source_frames: u64,
    /// Absolute source frame of the first interleaved L, R pair.
    pub start: u64,
    pub samples: &'a [f32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SpectralError {
    #[error("expected a nonempty range inside the source")]
    InvalidRange,
    #[error("spectral query exceeds 30 seconds")]
    OverBudget,
    #[error("expected complete stereo pairs inside the source and finite samples")]
    InvalidPcm,
    #[error("missing source frames required by this query")]
    MissingContext,
}

impl StereoExcerpt<'_> {
    fn validate(self, needed: Range<u64>) -> Result<(), SpectralError> {
        let len = (self.samples.len() / 2) as u64;
        if !self.samples.len().is_multiple_of(2)
            || self
                .start
                .checked_add(len)
                .is_none_or(|end| end > self.source_frames)
        {
            return Err(SpectralError::InvalidPcm);
        }
        if self.start > needed.start || self.start + len < needed.end {
            return Err(SpectralError::MissingContext);
        }
        if self.slice(needed).iter().any(|s| !s.is_finite()) {
            return Err(SpectralError::InvalidPcm);
        }
        Ok(())
    }

    fn slice(&self, frames: Range<u64>) -> &[f32] {
        let index = |frame| 2 * (frame - self.start) as usize;
        &self.samples[index(frames.start)..index(frames.end)]
    }
}

fn check_query(frames: &Range<u64>, source_frames: u64) -> Result<(), SpectralError> {
    if frames.is_empty() || frames.end > source_frames {
        return Err(SpectralError::InvalidRange);
    }
    if frames.end - frames.start > MAX_QUERY_FRAMES {
        return Err(SpectralError::OverBudget);
    }
    Ok(())
}

// Signed coordinates keep padded windows on the same grid before zero and past u64::MAX.
#[derive(Clone, Copy)]
struct Windows {
    first: i128,
    last: i128,
}

impl Windows {
    fn analysis(frames: &Range<u64>) -> Self {
        let start =
            |frame: u64| i128::from(frame / HOP * HOP) - (WINDOW as i128 - i128::from(HOP)) / 2;
        Self {
            first: start(frames.start),
            last: start(frames.end - 1),
        }
    }

    fn starts(self) -> impl Iterator<Item = i128> {
        (self.first..=self.last).step_by(HOP as usize)
    }

    fn input(self, source_frames: u64) -> Range<u64> {
        clipped(self.first..self.last + WINDOW as i128, 0..source_frames)
    }
}

#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
fn clipped(window: Range<i128>, bounds: Range<u64>) -> Range<u64> {
    let limit = |x: i128| x.clamp(i128::from(bounds.start), i128::from(bounds.end)) as u64;
    limit(window.start)..limit(window.end)
}

struct Transform {
    shape: Vec<f64>,
    bins: Vec<Complex>,
}

impl Transform {
    fn new() -> Self {
        Self {
            shape: hann_window(WINDOW),
            bins: vec![Complex::default(); WINDOW],
        }
    }

    fn analyse(&mut self, input: StereoExcerpt<'_>, start: i128, channel: usize) {
        let frames = clipped(start..start + WINDOW as i128, 0..input.source_frames);
        let offset = (i128::from(frames.start) - start) as usize;
        self.bins.fill(Complex::default());
        for (i, pair) in input.slice(frames).chunks_exact(2).enumerate() {
            self.bins[offset + i].re = f64::from(pair[channel]) * self.shape[offset + i];
        }
        forward_fft(&mut self.bins);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Spectrogram {
    pub frames: Range<u64>,
    /// Time-major, low to high frequency. Peak tenth-dBFS of the louder
    /// channel per bin, floored at -1200. A bin-centred unit sine reads 0.
    pub columns: Vec<[i16; BINS]>,
}

impl Spectrogram {
    /// Absolute half-open drag interval, clipped to the requested view.
    #[must_use]
    pub fn column_frames(&self, index: usize) -> Option<Range<u64>> {
        self.columns.get(index)?;
        let start = (self.frames.start / HOP + index as u64) * HOP;
        Some(start.max(self.frames.start)..start.saturating_add(HOP).min(self.frames.end))
    }
}

/// Exact source frames needed for the requested spectrogram.
///
/// # Errors
/// Rejects empty, out-of-source or over-budget queries.
pub fn spectrogram_input(
    source_frames: u64,
    frames: Range<u64>,
) -> Result<Range<u64>, SpectralError> {
    check_query(&frames, source_frames)?;
    Ok(Windows::analysis(&frames).input(source_frames))
}

/// Analyse all columns touching the view, including partial columns.
///
/// # Errors
/// Rejects invalid queries, malformed PCM and missing [`spectrogram_input`].
#[allow(clippy::cast_possible_truncation)]
pub fn spectrogram(
    input: StereoExcerpt<'_>,
    frames: Range<u64>,
) -> Result<Spectrogram, SpectralError> {
    input.validate(spectrogram_input(input.source_frames, frames.clone())?)?;
    let windows = Windows::analysis(&frames);
    let mut transform = Transform::new();
    let mut columns =
        Vec::with_capacity(((windows.last - windows.first) as usize / HOP as usize) + 1);
    let scale = 1.0 / transform.shape.iter().sum::<f64>();
    for start in windows.starts() {
        let mut levels = [-1_200; BINS];
        for channel in 0..2 {
            transform.analyse(input, start, channel);
            for (k, level) in levels.iter_mut().enumerate() {
                let bin = transform.bins[k];
                let factor = if k == 0 || k == WINDOW / 2 {
                    scale
                } else {
                    2.0 * scale
                };
                let amplitude = bin.re.hypot(bin.im) * factor;
                *level = (*level).max((200.0 * amplitude.max(1e-6).log10()).round() as i16);
            }
        }
        columns.push(levels);
    }
    Ok(Spectrogram { frames, columns })
}
