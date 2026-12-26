//! Bounded 48 kHz stereo analysis and repair on the absolute source clock.
//! Run on a worker. Each query allocates its own output and FFT scratch.

use std::ops::Range;

use crate::spectrum::{Complex, forward_fft, hann_window, inverse_fft};

const RATE: u32 = crate::export::AUDIO_RATE;
const WINDOW: usize = 2_048;
const STRIDE: usize = WINDOW / 4;
/// Sample frames per column, aligned to multiples of this hop from source zero.
pub const HOP: u64 = STRIDE as u64;
/// Nonnegative frequencies, including DC and Nyquist.
pub const BINS: usize = WINDOW / 2 + 1;
/// Bin k is centred at k times this frequency in hertz.
#[allow(clippy::cast_precision_loss)]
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
    #[error("expected a nonempty band within 0 to 24000 Hz")]
    InvalidBand,
    #[error("attenuation exceeds 120 dB")]
    InvalidAttenuation,
    #[error("repaired sample exceeds the finite f32 range")]
    SampleOverflow,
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
        let index = |frame| 2 * usize::try_from(frame - self.start).expect("validated excerpt");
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
    const LEAD: i128 = (WINDOW as i128 - HOP as i128) / 2;

    fn analysis(frames: &Range<u64>) -> Self {
        let start = |frame: u64| i128::from(frame / HOP * HOP) - Self::LEAD;
        Self {
            first: start(frames.start),
            last: start(frames.end - 1),
        }
    }

    fn synthesis(frames: &Range<u64>) -> Self {
        let hop = i128::from(HOP);
        let latest = |frame: u64| (i128::from(frame) + Self::LEAD) / hop * hop - Self::LEAD;
        Self {
            first: latest(frames.start) - 3 * hop,
            last: latest(frames.end - 1),
        }
    }

    fn starts(self) -> impl Iterator<Item = i128> {
        (self.first..=self.last).step_by(STRIDE)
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

fn window_offset(start: i128, frame: u64) -> usize {
    usize::try_from(i128::from(frame) - start).expect("frame inside FFT window")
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
        let offset = window_offset(start, frames.start);
        self.bins.fill(Complex::default());
        for (i, pair) in input.slice(frames).as_chunks::<2>().0.iter().enumerate() {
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
        let start = (self.frames.start / HOP + index as u64).checked_mul(HOP)?;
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
    let mut columns = Vec::with_capacity(windows.starts().size_hint().0);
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

/// One edit in absolute source frames. Keep the original rectangle intact
/// across splits and seeks so the time taper stays at the edit boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpectralRepair {
    pub frames: Range<u64>,
    /// Lower and upper edges in Hz, between DC and Nyquist. Reduction
    /// tapers to zero over three bins beyond each edge.
    pub band_hz: Range<u32>,
    /// Reduction per in-band FFT bin, 0 (bypass) through 1200 (120 dB).
    /// Very narrow bands can leave part of a tone in neighbouring bins.
    pub attenuation_tenth_db: u16,
}

impl SpectralRepair {
    fn active(&self, output: &Range<u64>) -> Range<u64> {
        self.frames.start.max(output.start)..self.frames.end.min(output.end)
    }

    /// Contiguous source read for this output, including all overlapping windows.
    /// Only the output is subject to the 30-second query limit.
    ///
    /// # Errors
    /// Rejects invalid rectangles, source ranges and over-budget queries.
    pub fn required_input(
        &self,
        source_frames: u64,
        output: Range<u64>,
    ) -> Result<Range<u64>, SpectralError> {
        check_query(&output, source_frames)?;
        if self.frames.is_empty() || self.frames.end > source_frames {
            return Err(SpectralError::InvalidRange);
        }
        if self.band_hz.is_empty() || self.band_hz.end > RATE / 2 {
            return Err(SpectralError::InvalidBand);
        }
        if self.attenuation_tenth_db > 1_200 {
            return Err(SpectralError::InvalidAttenuation);
        }
        let active = self.active(&output);
        if self.attenuation_tenth_db == 0 || active.is_empty() {
            return Ok(output);
        }
        let guard = Windows::synthesis(&active).input(source_frames);
        Ok(output.start.min(guard.start)..output.end.max(guard.end))
    }

    /// Returns exactly the requested stereo frames without a delay.
    /// The first and last 5 ms inside the edit fade at internal boundaries.
    /// A shorter edit may never reach full reduction.
    ///
    /// # Errors
    /// Rejects invalid requests, missing [`Self::required_input`], malformed
    /// stereo samples or a result outside the finite f32 range.
    #[allow(clippy::cast_possible_truncation)]
    pub fn apply(
        &self,
        input: StereoExcerpt<'_>,
        output: Range<u64>,
    ) -> Result<Vec<f32>, SpectralError> {
        input.validate(self.required_input(input.source_frames, output.clone())?)?;
        let mut result = input.slice(output.clone()).to_vec();
        let active = self.active(&output);
        if self.attenuation_tenth_db == 0 || active.is_empty() {
            return Ok(result);
        }

        let mut transform = Transform::new();
        let gains = self.gains();
        let mut wet = vec![0.0; (active.end - active.start) as usize];
        for channel in 0..2 {
            wet.fill(0.0);
            for start in Windows::synthesis(&active).starts() {
                transform.analyse(input, start, channel);
                for (k, bin) in transform.bins.iter_mut().enumerate() {
                    let gain = gains[k.min(WINDOW - k)];
                    bin.re *= gain;
                    bin.im *= gain;
                }
                inverse_fft(&mut transform.bins);
                for frame in clipped(start..start + WINDOW as i128, active.clone()) {
                    let index = window_offset(start, frame);
                    wet[(frame - active.start) as usize] +=
                        transform.bins[index].re * transform.shape[index];
                }
            }
            for (frame, value) in active.clone().zip(&wet) {
                let sample = &mut result[2 * (frame - output.start) as usize + channel];
                let dry = f64::from(*sample);
                // Four shifts of the periodic Hann squared sum to 1.5 (AU5 §3.2).
                *sample = (dry + self.mix(frame, input.source_frames) * (value / 1.5 - dry)) as f32;
                if !sample.is_finite() {
                    return Err(SpectralError::SampleOverflow);
                }
            }
        }
        Ok(result)
    }

    #[allow(clippy::cast_precision_loss)]
    fn gains(&self) -> [f64; BINS] {
        let low = f64::from(self.band_hz.start);
        let high = f64::from(self.band_hz.end);
        let reduction = 1.0 - 10.0_f64.powf(-f64::from(self.attenuation_tenth_db) / 200.0);
        std::array::from_fn(|k| {
            let hz = k as f64 * BIN_HZ;
            let outside = (hz - hz.clamp(low, high)).abs();
            1.0 - reduction * raised_cosine(1.0 - outside / (3.0 * BIN_HZ))
        })
    }

    // A short edit reaches only part of the taper. Compressing the entire
    // fade into a few samples would turn the edit itself into a click.
    #[allow(clippy::cast_precision_loss)]
    fn mix(&self, frame: u64, source_frames: u64) -> f64 {
        const FADE: u64 = 240;
        let left = if self.frames.start == 0 {
            FADE
        } else {
            frame - self.frames.start
        };
        let right = if self.frames.end == source_frames {
            FADE
        } else {
            self.frames.end - frame - 1
        };
        raised_cosine((left.min(right) as f64 + 0.5) / FADE as f64)
    }
}

fn raised_cosine(t: f64) -> f64 {
    if t >= 1.0 {
        1.0
    } else if t <= 0.0 {
        0.0
    } else {
        0.5 - 0.5 * (std::f64::consts::PI * t).cos()
    }
}
