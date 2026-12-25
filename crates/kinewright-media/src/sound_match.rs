//! Finding where recordings of one event line up, from their sound.
//!
//! Two microphones in a room disagree about level, tone and echo, and agree
//! about when things start. So each recording is reduced to how sharply its
//! sound rises, in a few bands, 500 times a second. The whole of one is slid
//! past the whole of the other to find the best place, and then short stretches
//! are matched on their own. Those give the offset to a few milliseconds, and
//! show whether it stays put or creeps because one clock runs faster.
//!
//! The same sound always gives the same answer. A best place that is not well
//! clear of the next best is refused, which is what repeated music and
//! unrelated recordings look like.

use kinewright_core::{
    ExportCancellation, MediaAsset, MediaError, SoundMatch, SoundOffset, TrackKind,
};

use crate::{
    audio::AudioDecoder,
    spectrum::{Complex, forward_fft, inverse_fft},
};

const SAMPLE_RATE: u32 = 8_000;
/// Samples in one fine step, 2 ms.
const STEP_SAMPLES: usize = 16;
const STEP_MICROSECONDS: i64 = 2_000;
/// Fine steps in one coarse step, 10 ms. Also how long a rise is measured over.
const COARSE_STEPS: usize = 5;
const COARSE_PER_SECOND: usize = 100;
/// Centres of the bands that rises are measured in, in hertz.
const BANDS: [f64; 4] = [250.0, 600.0, 1_300.0, 2_700.0];

/// The least sound two recordings must share, in coarse steps.
const LEAST_OVERLAP: usize = 3 * COARSE_PER_SECOND;
/// A match must stand this many times above what chance gives one place.
const LEAST_STRENGTH: f64 = 8.0;
/// The next best place may reach at most this share of the best one.
const RIVAL_SHARE: f64 = 0.75;
/// Places this close to the best are the same match, in coarse steps.
const SAME_PLACE: usize = COARSE_PER_SECOND / 4;

/// Each short stretch is matched this far around the coarse place, in fine
/// steps: 300 ms.
const STRETCH_REACH: i64 = 150;
const STRETCH_SECONDS: usize = 6;
const MOST_STRETCHES: usize = 24;
/// What a stretch needs to count as heard in both recordings.
const LEAST_STRETCH_STRENGTH: f64 = 5.0;
/// Stretches this close to the common line agree with it, in microseconds.
const AGREEMENT: f64 = 20_000.0;
/// The offset may move this much over the shared sound: under one 30 fps frame
/// either side of the middle.
const MOST_DRIFT_MICROSECONDS: i64 = 60_000;

/// Pieces matched one by one when the whole has no clear place, in coarse steps.
const PIECE: usize = 10 * COARSE_PER_SECOND;
const MOST_PIECES: usize = 16;
/// Clocks further apart than 1% are not two clocks at one event.
const MOST_SLOPE: f64 = 0.01;

/// Match every recording against `reference`, in the order given.
pub(crate) fn match_recordings(
    reference: &MediaAsset,
    others: &[MediaAsset],
    cancellation: &ExportCancellation,
) -> Result<Vec<SoundMatch>, MediaError> {
    let against = Rises::decode(reference, cancellation)?;
    others
        .iter()
        .map(|other| {
            let other = Rises::decode(other, cancellation)?;
            Ok(match (&against, &other) {
                (Some(against), Some(other)) => compare(against, other),
                _ => SoundMatch::NoSound,
            })
        })
        .collect()
}

/// How sharply a recording's sound rises, step by step.
struct Rises {
    fine: Vec<f32>,
    coarse: Vec<f64>,
}

impl Rises {
    /// `None` when the recording has no sound.
    fn decode(
        asset: &MediaAsset,
        cancellation: &ExportCancellation,
    ) -> Result<Option<Self>, MediaError> {
        if !asset.kind.supports(TrackKind::Audio) {
            return Ok(None);
        }
        let end = crate::clock::frame_to_samples(asset.duration, SAMPLE_RATE, asset.fps);
        let mut decoder = AudioDecoder::open(&asset.path, SAMPLE_RATE, 1, 0, end)?;
        let mut energy = BandEnergy::new();
        while let Some(chunk) = decoder.next_chunk()? {
            if cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            energy.extend(&chunk);
        }
        Ok(Some(Self::of(&energy.steps)))
    }

    #[cfg(test)]
    fn of_samples(samples: &[f32]) -> Self {
        let mut energy = BandEnergy::new();
        energy.extend(samples);
        Self::of(&energy.steps)
    }

    fn of(bands: &[Vec<f32>; BANDS.len()]) -> Self {
        let mut fine = vec![0.0_f32; bands[0].len()];
        for band in bands {
            // The middle level is roughly the room's own noise. Rises that
            // stay under it are noise and count for little.
            let mut sorted = band.clone();
            sorted.sort_unstable_by(f32::total_cmp);
            let middle = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let floor = middle * steps_f32(COARSE_STEPS) + 1.0e-9;
            let window = |end: usize| band[end - COARSE_STEPS..end].iter().sum::<f32>() + floor;
            for end in 2 * COARSE_STEPS..=band.len() {
                let rise = (window(end) / window(end - COARSE_STEPS)).ln();
                fine[end - 1] += rise.max(0.0);
            }
        }
        let coarse = fine
            .as_chunks::<COARSE_STEPS>()
            .0
            .iter()
            .map(|steps| f64::from(steps.iter().sum::<f32>()))
            .collect::<Vec<_>>();
        Self {
            fine,
            coarse: evened(&coarse),
        }
    }
}

/// Energy in each band for every fine step.
struct BandEnergy {
    filters: [Bandpass; BANDS.len()],
    sums: [f64; BANDS.len()],
    count: usize,
    steps: [Vec<f32>; BANDS.len()],
}

impl BandEnergy {
    fn new() -> Self {
        Self {
            filters: BANDS.map(Bandpass::new),
            sums: [0.0; BANDS.len()],
            count: 0,
            steps: std::array::from_fn(|_| Vec::new()),
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "an energy is a feature, not a sample"
    )]
    fn extend(&mut self, samples: &[f32]) {
        for sample in samples {
            for (filter, sum) in self.filters.iter_mut().zip(&mut self.sums) {
                *sum += filter.run(f64::from(*sample)).powi(2);
            }
            self.count += 1;
            if self.count == STEP_SAMPLES {
                self.count = 0;
                for (sum, steps) in self.sums.iter_mut().zip(&mut self.steps) {
                    steps.push(std::mem::take(sum) as f32);
                }
            }
        }
    }
}

/// A second-order bandpass with unity gain at its centre.
struct Bandpass {
    gain: f64,
    back: [f64; 2],
    input: [f64; 2],
    output: [f64; 2],
}

impl Bandpass {
    fn new(centre: f64) -> Self {
        let angle = std::f64::consts::TAU * centre / f64::from(SAMPLE_RATE);
        // One octave wide.
        let alpha = angle.sin() * std::f64::consts::FRAC_1_SQRT_2 / 2.0;
        let scale = 1.0 + alpha;
        Self {
            gain: alpha / scale,
            back: [-2.0 * angle.cos() / scale, (1.0 - alpha) / scale],
            input: [0.0; 2],
            output: [0.0; 2],
        }
    }

    fn run(&mut self, sample: f64) -> f64 {
        let output = self.gain * (sample - self.input[1])
            - self.back[0] * self.output[0]
            - self.back[1] * self.output[1];
        self.input = [sample, self.input[0]];
        self.output = [output, self.output[0]];
        output
    }
}

/// `values` less their local mean over two seconds, with single loud rises held
/// to a few times the usual size so that one bang cannot decide a match alone.
fn evened(values: &[f64]) -> Vec<f64> {
    let sums = running_sum(values.iter().copied());
    let level = |index: usize| {
        let from = index.saturating_sub(COARSE_PER_SECOND);
        let to = (index + COARSE_PER_SECOND).min(values.len());
        (sums[to] - sums[from]) / count_f64(to - from)
    };
    let centred = values
        .iter()
        .enumerate()
        .map(|(index, value)| value - level(index))
        .collect::<Vec<_>>();
    let spread = (centred.iter().map(|value| value * value).sum::<f64>()
        / count_f64(centred.len().max(1)))
    .sqrt();
    centred
        .into_iter()
        .map(|value| value.clamp(-6.0 * spread, 6.0 * spread))
        .collect()
}

fn running_sum(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut total = 0.0;
    std::iter::once(0.0)
        .chain(values.map(|value| {
            total += value;
            total
        }))
        .collect()
}

#[allow(
    clippy::cast_precision_loss,
    reason = "counts of hundredths of a second"
)]
fn count_f64(count: usize) -> f64 {
    count as f64
}

#[allow(clippy::cast_precision_loss, reason = "a small constant")]
const fn steps_f32(count: usize) -> f32 {
    count as f32
}

/// How well one recording matches the other at every place it could go.
struct Places {
    /// The strength at each place. Index 0 puts the end of `other` at the
    /// start of `reference`.
    strengths: Vec<f64>,
    /// The index that starts both recordings together.
    together: usize,
}

impl Places {
    fn measure(reference: &[f64], other: &[f64]) -> Self {
        let places = reference.len() + other.len() - 1;
        let size = places.next_power_of_two();
        // Reversing one recording turns a convolution into a correlation.
        let mut left = vec![Complex::default(); size];
        let mut right = vec![Complex::default(); size];
        for (slot, value) in left.iter_mut().zip(reference) {
            slot.re = *value;
        }
        for (slot, value) in right.iter_mut().zip(other.iter().rev()) {
            slot.re = *value;
        }
        forward_fft(&mut left);
        forward_fft(&mut right);
        for (left, right) in left.iter_mut().zip(&right) {
            *left = Complex::new(
                left.re * right.re - left.im * right.im,
                left.re * right.im + left.im * right.re,
            );
        }
        inverse_fft(&mut left);
        let power = |values: &[f64]| running_sum(values.iter().map(|value| value * value));
        let (reference_power, other_power) = (power(reference), power(other));
        let together = other.len() - 1;
        let strengths = (0..places)
            .map(|index| {
                let from = index.saturating_sub(together);
                let to = (index + 1).min(reference.len());
                if to - from < LEAST_OVERLAP {
                    return 0.0;
                }
                let skipped = together - index.min(together);
                let theirs = other_power[skipped + to - from] - other_power[skipped];
                let ours = reference_power[to] - reference_power[from];
                let scale = (ours * theirs).sqrt();
                if scale <= f64::EPSILON {
                    return 0.0;
                }
                // Chance gives a correlation of about one over the square root
                // of the length, so this counts in multiples of chance.
                left[index].re / scale * count_f64(to - from).sqrt()
            })
            .collect();
        Self {
            strengths,
            together,
        }
    }

    /// The best place, and how good the next best one is beside it.
    fn best(&self) -> Option<(usize, f64, f64)> {
        let best = (0..self.strengths.len())
            .max_by(|a, b| self.strengths[*a].total_cmp(&self.strengths[*b]))?;
        let rival = self
            .strengths
            .iter()
            .enumerate()
            .filter(|(index, _)| index.abs_diff(best) > SAME_PLACE)
            .map(|(_, strength)| *strength)
            .fold(0.0, f64::max);
        Some((best, self.strengths[best], rival))
    }

    /// The best place when it is clear, and how far it stands above the next.
    fn clear(&self) -> Option<(usize, u16)> {
        let (place, strength, rival) = self.best()?;
        if strength < LEAST_STRENGTH || rival > RIVAL_SHARE * strength {
            return None;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a share of 0 to 1 in basis points"
        )]
        let confidence_basis_points =
            ((1.0 - rival / strength).clamp(0.0, 1.0) * 10_000.0).round() as u16;
        Some((place, confidence_basis_points))
    }
}

fn compare(reference: &Rises, other: &Rises) -> SoundMatch {
    if reference.coarse.len() < LEAST_OVERLAP || other.coarse.len() < LEAST_OVERLAP {
        return SoundMatch::TooShort;
    }
    steady(reference, other)
        .or_else(|| creeping(&reference.coarse, &other.coarse))
        .unwrap_or(SoundMatch::Unclear)
}

/// Match the two as wholes. `None` when no single place is clear.
fn steady(reference: &Rises, other: &Rises) -> Option<SoundMatch> {
    let places = Places::measure(&reference.coarse, &other.coarse);
    let (place, confidence_basis_points) = places.clear()?;
    let steps = |coarse: usize| i64::try_from(coarse * COARSE_STEPS).unwrap_or(i64::MAX);
    let offset = steps(place) - steps(places.together);
    let shared =
        offset.max(0)..steps(reference.coarse.len()).min(offset + steps(other.coarse.len()));
    let (offset_microseconds, drift_microseconds) =
        follow(&reference.fine, &other.fine, offset, &shared)?;
    let found = SoundOffset {
        offset_microseconds,
        confidence_basis_points,
        overlap_milliseconds: (shared.end - shared.start) * STEP_MICROSECONDS / 1_000,
        drift_microseconds,
    };
    Some(if drift_microseconds.abs() > MOST_DRIFT_MICROSECONDS {
        SoundMatch::Drifts(found)
    } else {
        SoundMatch::Matched(found)
    })
}

/// Tell recordings whose clocks run apart from unrelated ones. The drift smears
/// a whole recording over many places, while a short piece still has one, and
/// the pieces of a drifting recording lie on a line. This only ever refuses, so
/// the coarse steps are fine enough.
fn creeping(reference: &[f64], other: &[f64]) -> Option<SoundMatch> {
    let count = (other.len() / PIECE).min(MOST_PIECES);
    let mut sure = Vec::new();
    let points = (0..count)
        .filter_map(|index| {
            let start = (other.len() - PIECE) * index / (count - 1).max(1);
            let places = Places::measure(reference, &other[start..start + PIECE]);
            let (place, confidence) = places.clear()?;
            sure.push(confidence);
            let steps = |coarse: usize| i64::try_from(coarse * COARSE_STEPS).ok();
            let at = steps(place)? - steps(places.together)?;
            let offset = at - steps(start)?;
            Some((microseconds(at + steps(PIECE / 2)?), microseconds(offset)))
        })
        .collect::<Vec<_>>();
    if points.len() < 3 {
        return None;
    }
    let slope = slope(&points)?;
    let end = microseconds(i64::try_from(reference.len() * COARSE_STEPS).ok()?);
    let length = microseconds(i64::try_from(other.len() * COARSE_STEPS).ok()?);
    let start = level(&points, slope, 0.0)?;
    let shared = start.max(0.0)..end.min(start + length);
    let middle = f64::midpoint(shared.start, shared.end);
    let drift = slope * (shared.end - shared.start);
    let at_middle = level(&points, slope, middle)?;
    if slope.abs() > MOST_SLOPE
        || drift.abs() <= microseconds(MOST_DRIFT_MICROSECONDS / STEP_MICROSECONDS)
    {
        return None;
    }
    sure.sort_unstable();
    #[allow(
        clippy::cast_possible_truncation,
        reason = "microseconds within a recording"
    )]
    Some(SoundMatch::Drifts(SoundOffset {
        offset_microseconds: at_middle.round() as i64,
        confidence_basis_points: sure[sure.len() / 2],
        overlap_milliseconds: ((shared.end - shared.start) / 1_000.0).round() as i64,
        drift_microseconds: drift.round() as i64,
    }))
}

/// The usual change in offset from one point to a later one.
fn slope(points: &[(f64, f64)]) -> Option<f64> {
    median(
        points
            .iter()
            .enumerate()
            .flat_map(|(index, a)| points[index + 1..].iter().map(move |b| (a, b)))
            .filter(|(a, b)| b.0 > a.0)
            .map(|(a, b)| (b.1 - a.1) / (b.0 - a.0))
            .collect(),
    )
}

/// The offset at `middle` on the line through the points, or `None` when a
/// third of them lie off it.
fn level(points: &[(f64, f64)], slope: f64, middle: f64) -> Option<f64> {
    let level = median(
        points
            .iter()
            .map(|(at, lag)| lag - slope * (at - middle))
            .collect(),
    )?;
    let agree = points
        .iter()
        .filter(|(at, lag)| (lag - slope * (at - middle) - level).abs() <= AGREEMENT)
        .count();
    (agree * 3 >= points.len() * 2).then_some(level)
}

/// The offset at the middle of the shared sound and how far it moves from one
/// end to the other, in microseconds, from stretches matched one by one.
/// `None` when too few of them can be heard in both, or they disagree.
fn follow(
    reference: &[f32],
    other: &[f32],
    offset: i64,
    shared: &std::ops::Range<i64>,
) -> Option<(i64, i64)> {
    let second = i64::try_from(COARSE_PER_SECOND * COARSE_STEPS).ok()?;
    let length = shared.end - shared.start;
    let stretch = length.min(i64::try_from(STRETCH_SECONDS).ok()? * second);
    let count = (length / stretch).clamp(1, i64::try_from(MOST_STRETCHES).ok()?);
    let points = (0..count)
        .filter_map(|index| {
            let start = shared.start + (length - stretch) * index / (count - 1).max(1);
            let lag = match_stretch(reference, other, offset, start..start + stretch)?;
            Some((microseconds(start + stretch / 2), microseconds(lag)))
        })
        .collect::<Vec<_>>();
    // Quiet stretches match nothing, which is fine while enough of them do.
    let needed = usize::try_from(count.min(3)).ok()?;
    if points.len() < needed {
        return None;
    }
    let slope = if points.len() < 3 {
        0.0
    } else {
        slope(&points)?
    };
    let at_middle = level(&points, slope, microseconds(shared.start + length / 2))?;
    #[allow(
        clippy::cast_possible_truncation,
        reason = "microseconds within a recording"
    )]
    Some((
        at_middle.round() as i64,
        (slope * microseconds(length)).round() as i64,
    ))
}

#[allow(
    clippy::cast_precision_loss,
    reason = "microseconds within a recording"
)]
fn microseconds(steps: i64) -> f64 {
    (steps * STEP_MICROSECONDS) as f64
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// The offset that best fits one stretch of the reference, in fine steps.
fn match_stretch(
    reference: &[f32],
    other: &[f32],
    offset: i64,
    stretch: std::ops::Range<i64>,
) -> Option<i64> {
    let ours =
        &reference[usize::try_from(stretch.start).ok()?..usize::try_from(stretch.end).ok()?];
    let correlation = |offset: i64| -> Option<f64> {
        let skipped = usize::try_from((offset - stretch.start).max(0)).ok()?;
        let from = usize::try_from(stretch.start - offset + i64::try_from(skipped).ok()?).ok()?;
        let count = ours
            .len()
            .checked_sub(skipped)?
            .min(other.len().checked_sub(from)?);
        if count < ours.len() / 2 {
            return None;
        }
        let ours = &ours[skipped..skipped + count];
        let theirs = &other[from..from + count];
        let mean =
            |values: &[f32]| values.iter().copied().map(f64::from).sum::<f64>() / count_f64(count);
        let (our_mean, their_mean) = (mean(ours), mean(theirs));
        let (mut both, mut our_power, mut their_power) = (0.0, 0.0, 0.0);
        for (a, b) in ours.iter().zip(theirs) {
            let (a, b) = (f64::from(*a) - our_mean, f64::from(*b) - their_mean);
            both += a * b;
            our_power += a * a;
            their_power += b * b;
        }
        let scale = (our_power * their_power).sqrt();
        (scale > f64::EPSILON).then(|| both / scale)
    };
    let (best, peak) = (-STRETCH_REACH..=STRETCH_REACH)
        .filter_map(|step| Some((offset + step, correlation(offset + step)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    // Neighbouring fine steps share most of their sound, so chance is counted
    // in coarse steps here as well.
    let strength = peak * count_f64(ours.len() / COARSE_STEPS).sqrt();
    (strength >= LEAST_STRETCH_STRENGTH).then_some(best)
}

#[cfg(test)]
#[path = "sound_match_tests.rs"]
mod tests;
