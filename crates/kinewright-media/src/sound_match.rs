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
//! unrelated recordings look like. So is one that rests on a single event.
//!
//! Time and memory are bounded by the length limit in the core. The largest
//! transform holds two whole recordings, a hundred steps a second.

use std::ops::Range;

use kinewright_core::{
    ExportCancellation, MediaAsset, MediaError, SoundMatch, SoundOffset, TrackKind,
    sound_match_too_long,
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
/// The start of every recording is an event of its own, as the sound cuts in and
/// the filters settle. This many fine steps are left out: a quarter second.
const SETTLING: usize = 125;
/// Rises that vary less than this are the ripple of a steady tone.
const LEAST_SPREAD: f64 = 0.05;
/// Centres of the bands that rises are measured in, in hertz.
const BANDS: [f64; 4] = [250.0, 600.0, 1_300.0, 2_700.0];

/// The least sound two recordings must share, in coarse steps.
const LEAST_OVERLAP: usize = 3 * COARSE_PER_SECOND;
/// A match must stand this many times above what chance gives one place.
const LEAST_STRENGTH: f64 = 8.0;
/// The next best place may reach at most this share of the best one.
const RIVAL_SHARE: f64 = 0.75;
/// A place that shares less than this much of what the best one does is only
/// where the ends of the recordings meet. A loop that either recording holds
/// twice always has another place at or above it.
const EDGE_SHARE: f64 = 0.5;
/// The ends may fit this many times as well as the best place. When they fit
/// better still, the best place is a repeated passage with other sound around it.
const EDGE_FIT: f64 = 1.1;
/// The share of a match that must lie away from its strongest moment.
const LEAST_REST: f64 = 0.25;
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
/// The reference is transformed in blocks of this many coarse steps for them.
const BLOCK: usize = 8_192;
/// Clocks further apart than 1% are not two clocks at one event.
const MOST_SLOPE: f64 = 0.01;

/// Match every recording against `reference`, in the order given.
pub(crate) fn match_recordings(
    reference: &MediaAsset,
    others: &[MediaAsset],
    cancellation: &ExportCancellation,
) -> Result<Vec<SoundMatch>, MediaError> {
    let against = match Rises::decode(reference, cancellation)? {
        Ok(against) => against,
        Err(refusal) => return Ok(vec![refusal; others.len()]),
    };
    others
        .iter()
        .map(|other| match Rises::decode(other, cancellation)? {
            Ok(other) => compare(&against, &other, cancellation),
            Err(refusal) => Ok(refusal),
        })
        .collect()
}

fn go_on(cancellation: &ExportCancellation) -> Result<(), MediaError> {
    if cancellation.is_cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

/// How sharply a recording's sound rises, step by step.
struct Rises {
    fine: Vec<f32>,
    coarse: Vec<f64>,
}

impl Rises {
    /// The inner error says why the recording cannot be matched.
    fn decode(
        asset: &MediaAsset,
        cancellation: &ExportCancellation,
    ) -> Result<Result<Self, SoundMatch>, MediaError> {
        if !asset.kind.supports(TrackKind::Audio) {
            return Ok(Err(SoundMatch::NoSound));
        }
        if sound_match_too_long(asset) {
            return Ok(Err(SoundMatch::TooLong));
        }
        let end = crate::clock::frame_to_samples(asset.duration, SAMPLE_RATE, asset.fps);
        go_on(cancellation)?;
        let mut decoder = AudioDecoder::open_cancellable(
            &asset.path,
            SAMPLE_RATE,
            1,
            0..end,
            None,
            cancellation,
        )?;
        let mut energy = BandEnergy::new(usize::try_from(end).unwrap_or(0) / STEP_SAMPLES + 1);
        // Missing or repeated timestamps can hide the end from the decoder. The
        // end is within the length limit, so stopping there holds to both.
        let mut left = usize::try_from(end).unwrap_or(usize::MAX);
        while left > 0
            && let Some(chunk) = decoder.next_chunk()?
        {
            go_on(cancellation)?;
            let heard = chunk.len().min(left);
            energy.extend(&chunk[..heard]);
            left -= heard;
        }
        go_on(cancellation)?;
        Ok(Ok(Self::of(energy.steps)))
    }

    #[cfg(test)]
    fn of_samples(samples: &[f32]) -> Self {
        let mut energy = BandEnergy::new(samples.len() / STEP_SAMPLES);
        energy.extend(samples);
        Self::of(energy.steps)
    }

    fn of(bands: [Vec<f32>; BANDS.len()]) -> Self {
        let mut fine = vec![0.0_f32; bands[0].len()];
        for band in bands {
            // The middle level is roughly the room's own noise. Rises that
            // stay under it are noise and count for little.
            let mut sorted = band.clone();
            let half = sorted.len() / 2;
            let middle = if sorted.is_empty() {
                0.0
            } else {
                *sorted.select_nth_unstable_by(half, f32::total_cmp).1
            };
            drop(sorted);
            let floor = middle * steps_f32(COARSE_STEPS) + 1.0e-9;
            let window = |end: usize| band[end - COARSE_STEPS..end].iter().sum::<f32>() + floor;
            for end in SETTLING + 1..=band.len() {
                let rise = (window(end) / window(end - COARSE_STEPS)).ln();
                fine[end - 1] += rise.max(0.0);
            }
        }
        let mut coarse = fine
            .as_chunks::<COARSE_STEPS>()
            .0
            .iter()
            .map(|steps| f64::from(steps.iter().sum::<f32>()))
            .collect::<Vec<_>>();
        // The silence written over the settling is no level to compare with, or
        // the first ripple of a steady tone would stand out against it.
        if let Some(settled) = coarse.get_mut(SETTLING / COARSE_STEPS..) {
            let level = evened(settled);
            settled.copy_from_slice(&level);
        }
        Self { fine, coarse }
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
    /// Room for this many fine steps, so that a long recording is not copied
    /// over and over as it grows.
    fn new(steps: usize) -> Self {
        Self {
            filters: BANDS.map(Bandpass::new),
            sums: [0.0; BANDS.len()],
            count: 0,
            steps: std::array::from_fn(|_| Vec::with_capacity(steps)),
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
    if spread < LEAST_SPREAD {
        return vec![0.0; values.len()];
    }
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
    /// The strength at each place, in steps of the reference.
    strengths: Vec<f64>,
    /// The index that starts both recordings together.
    together: usize,
    /// The lengths of the reference and the other.
    lengths: (usize, usize),
}

/// Running sums of the squares, to tell how much sound any stretch has.
fn power(values: &[f64]) -> Vec<f64> {
    running_sum(values.iter().map(|value| value * value))
}

/// Chance gives a correlation of about one over the square root of the length,
/// so this counts in multiples of chance.
fn strength(product: f64, ours: f64, theirs: f64, shared: usize) -> f64 {
    let scale = (ours * theirs).sqrt();
    if scale <= f64::EPSILON {
        return 0.0;
    }
    product / scale * count_f64(shared).sqrt()
}

impl Places {
    /// Every place where the two share enough sound. Index 0 puts the end of
    /// `other` at the start of `reference`.
    fn whole(
        reference: &[f64],
        other: &[f64],
        cancellation: &ExportCancellation,
    ) -> Result<Self, MediaError> {
        let size = (reference.len() + other.len() - 1).next_power_of_two();
        // Two real signals fit in one complex transform. Reversing one of them
        // turns the convolution into a correlation.
        let mut both = vec![Complex::default(); size];
        for (slot, value) in both.iter_mut().zip(reference) {
            slot.re = *value;
        }
        for (slot, value) in both.iter_mut().zip(other.iter().rev()) {
            slot.im = *value;
        }
        go_on(cancellation)?;
        forward_fft(&mut both);
        go_on(cancellation)?;
        for low in 0..=size / 2 {
            let high = (size - low) % size;
            let (a, b) = (both[low], both[high]);
            // The product of the two transforms is (a² − conj(b)²) / 4i.
            let re = a.re * a.re - a.im * a.im - b.re * b.re + b.im * b.im;
            let im = 2.0 * (a.re * a.im + b.re * b.im);
            both[low] = Complex::new(im / 4.0, -re / 4.0);
            both[high] = Complex::new(im / 4.0, re / 4.0);
        }
        inverse_fft(&mut both);
        go_on(cancellation)?;
        let (reference_power, other_power) = (power(reference), power(other));
        let mut places = Self {
            strengths: Vec::new(),
            together: other.len() - 1,
            lengths: (reference.len(), other.len()),
        };
        places.strengths = (0..reference.len() + other.len() - 1)
            .map(|index| {
                let (ours, theirs) = places.shared(index);
                if ours.len() < LEAST_OVERLAP {
                    return 0.0;
                }
                strength(
                    both[index].re,
                    reference_power[ours.end] - reference_power[ours.start],
                    other_power[theirs.end] - other_power[theirs.start],
                    ours.len(),
                )
            })
            .collect();
        Ok(places)
    }

    /// What the two share at a place, in steps of each.
    fn shared(&self, index: usize) -> (Range<usize>, Range<usize>) {
        let from = index.saturating_sub(self.together);
        let to = (index + self.lengths.1 - self.together).min(self.lengths.0);
        let skipped = self.together.saturating_sub(index);
        (from..to, skipped..skipped + to - from)
    }

    /// The best place when it is clear, and how far it stands above the next.
    fn clear(&self, reference: &[f64], other: &[f64]) -> Option<(usize, u16)> {
        let best = (0..self.strengths.len())
            .max_by(|a, b| self.strengths[*a].total_cmp(&self.strengths[*b]))?;
        let strength = self.strengths[best];
        if strength < LEAST_STRENGTH {
            return None;
        }
        // A longer overlap makes a place stronger, not a better fit. So a place
        // strong enough to count is also compared by how well it fits, or one
        // round of a loop would lose to two. A passage that comes back also fits
        // where only the ends overlap, and that is no rival to a match that fits
        // as well over much more sound.
        let length = |index: usize| count_f64(self.shared(index).0.len());
        let fit = |index: usize| self.strengths[index] / length(index).max(1.0).sqrt();
        let (best_length, best_fit) = (length(best), fit(best));
        let others = || (0..self.strengths.len()).filter(|index| index.abs_diff(best) > SAME_PLACE);
        // With no other place to compare, nothing says that this one is clear.
        if !others().any(|index| self.shared(index).0.len() >= LEAST_OVERLAP) {
            return None;
        }
        let rival = others()
            .map(|index| {
                let share = self.strengths[index] / strength;
                let fits = fit(index) / best_fit;
                let edge = length(index) < EDGE_SHARE * best_length;
                if self.strengths[index] < LEAST_STRENGTH || (edge && fits <= EDGE_FIT) {
                    share
                } else {
                    share.max(fits)
                }
            })
            .fold(0.0, f64::max);
        if rival > RIVAL_SHARE || !self.has_two_events(best, reference, other) {
            return None;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a share of 0 to 1 in basis points"
        )]
        let confidence_basis_points = ((1.0 - rival) * 10_000.0).round() as u16;
        Some((best, confidence_basis_points))
    }

    /// Whether the match holds without its strongest moment. One bang fits any
    /// other bang.
    fn has_two_events(&self, index: usize, reference: &[f64], other: &[f64]) -> bool {
        let (ours, theirs) = self.shared(index);
        let shared = || {
            let pairs = reference[ours.clone()].iter().zip(&other[theirs.clone()]);
            pairs.map(|(a, b)| a * b).enumerate()
        };
        let Some((strongest, _)) = shared().max_by(|a, b| a.1.total_cmp(&b.1)) else {
            return false;
        };
        let (mut all, mut rest) = (0.0, 0.0);
        for (step, product) in shared() {
            all += product;
            if step.abs_diff(strongest) > SAME_PLACE {
                rest += product;
            }
        }
        rest >= LEAST_REST * all
    }
}

/// The reference, transformed once in overlapping blocks, to try many short
/// pieces against.
struct Blocks<'a> {
    reference: &'a [f64],
    power: Vec<f64>,
    spectra: Vec<Vec<Complex>>,
}

impl<'a> Blocks<'a> {
    /// `None` when the reference is shorter than a piece.
    fn of(reference: &'a [f64]) -> Option<Self> {
        let last = reference.len().checked_sub(PIECE)?;
        let spectra = (0..=last)
            .step_by(BLOCK - PIECE + 1)
            .map(|from| {
                let mut block = vec![Complex::default(); BLOCK];
                for (slot, value) in block.iter_mut().zip(&reference[from..]) {
                    slot.re = *value;
                }
                forward_fft(&mut block);
                block
            })
            .collect();
        Some(Self {
            reference,
            power: power(reference),
            spectra,
        })
    }

    /// Every place where the whole piece lies inside the reference.
    fn places(&self, piece: &[f64]) -> Places {
        let count = self.reference.len() - PIECE + 1;
        let theirs = piece.iter().map(|value| value * value).sum();
        let mut turned = vec![Complex::default(); BLOCK];
        for (slot, value) in turned.iter_mut().zip(piece.iter().rev()) {
            slot.re = *value;
        }
        forward_fft(&mut turned);
        let mut strengths = Vec::with_capacity(count);
        for spectrum in &self.spectra {
            let mut block: Vec<_> = spectrum
                .iter()
                .zip(&turned)
                .map(|(a, b)| Complex::new(a.re * b.re - a.im * b.im, a.re * b.im + a.im * b.re))
                .collect();
            inverse_fft(&mut block);
            for product in &block[PIECE - 1..] {
                let at = strengths.len();
                if at == count {
                    break;
                }
                let ours = self.power[at + PIECE] - self.power[at];
                strengths.push(strength(product.re, ours, theirs, PIECE));
            }
        }
        Places {
            strengths,
            together: 0,
            lengths: (self.reference.len(), PIECE),
        }
    }
}

fn compare(
    reference: &Rises,
    other: &Rises,
    cancellation: &ExportCancellation,
) -> Result<SoundMatch, MediaError> {
    if reference.coarse.len() < LEAST_OVERLAP || other.coarse.len() < LEAST_OVERLAP {
        return Ok(SoundMatch::TooShort);
    }
    if let Some(found) = steady(reference, other, cancellation)? {
        return Ok(found);
    }
    let found = creeping(&reference.coarse, &other.coarse, cancellation)?;
    Ok(found.unwrap_or(SoundMatch::Unclear))
}

/// Match the two as wholes. `None` when no single place is clear.
fn steady(
    reference: &Rises,
    other: &Rises,
    cancellation: &ExportCancellation,
) -> Result<Option<SoundMatch>, MediaError> {
    let places = Places::whole(&reference.coarse, &other.coarse, cancellation)?;
    let Some((place, confidence_basis_points)) = places.clear(&reference.coarse, &other.coarse)
    else {
        return Ok(None);
    };
    let steps = |coarse: usize| i64::try_from(coarse * COARSE_STEPS).unwrap_or(i64::MAX);
    let offset = steps(place) - steps(places.together);
    let shared =
        offset.max(0)..steps(reference.coarse.len()).min(offset + steps(other.coarse.len()));
    drop(places);
    go_on(cancellation)?;
    let Some((offset_microseconds, drift_microseconds)) =
        follow(&reference.fine, &other.fine, offset, &shared)
    else {
        return Ok(None);
    };
    let found = SoundOffset {
        offset_microseconds,
        confidence_basis_points,
        overlap_milliseconds: (shared.end - shared.start) * STEP_MICROSECONDS / 1_000,
        drift_microseconds,
    };
    Ok(Some(
        if drift_microseconds.abs() > MOST_DRIFT_MICROSECONDS {
            SoundMatch::Drifts(found)
        } else {
            SoundMatch::Matched(found)
        },
    ))
}

/// Tell recordings whose clocks run apart from unrelated ones. The drift smears
/// a whole recording over many places, while a short piece still has one, and
/// the pieces of a drifting recording lie on a line. This only ever refuses, so
/// the coarse steps are fine enough.
fn creeping(
    reference: &[f64],
    other: &[f64],
    cancellation: &ExportCancellation,
) -> Result<Option<SoundMatch>, MediaError> {
    let count = (other.len() / PIECE).min(MOST_PIECES);
    if count < 3 {
        return Ok(None);
    }
    let Some(blocks) = Blocks::of(reference) else {
        return Ok(None);
    };
    let mut sure = Vec::new();
    let mut points = Vec::new();
    for index in 0..count {
        go_on(cancellation)?;
        let start = (other.len() - PIECE) * index / (count - 1);
        let piece = &other[start..start + PIECE];
        let Some((place, confidence)) = blocks.places(piece).clear(reference, piece) else {
            continue;
        };
        sure.push(confidence);
        points.push((
            coarse_microseconds(place + PIECE / 2),
            coarse_microseconds(place) - coarse_microseconds(start),
        ));
    }
    sure.sort_unstable();
    let Some(confidence) = sure.get(sure.len() / 2).filter(|_| sure.len() >= 3) else {
        return Ok(None);
    };
    let ends = (reference.len(), other.len());
    Ok(drifting(&points, ends, *confidence).map(SoundMatch::Drifts))
}

/// The drift that pieces on one line show, when it is more than one offset can
/// cover.
fn drifting(points: &[(f64, f64)], ends: (usize, usize), confidence: u16) -> Option<SoundOffset> {
    let slope = slope(points)?;
    let start = level(points, slope, 0.0)?;
    let shared =
        start.max(0.0)..coarse_microseconds(ends.0).min(start + coarse_microseconds(ends.1));
    let drift = slope * (shared.end - shared.start);
    let at_middle = level(points, slope, f64::midpoint(shared.start, shared.end))?;
    if slope.abs() > MOST_SLOPE
        || drift.abs() <= microseconds(MOST_DRIFT_MICROSECONDS / STEP_MICROSECONDS)
    {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "microseconds within a recording"
    )]
    Some(SoundOffset {
        offset_microseconds: at_middle.round() as i64,
        confidence_basis_points: confidence,
        overlap_milliseconds: ((shared.end - shared.start) / 1_000.0).round() as i64,
        drift_microseconds: drift.round() as i64,
    })
}

fn coarse_microseconds(coarse: usize) -> f64 {
    count_f64(coarse * COARSE_STEPS) * microseconds(1)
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
    shared: &Range<i64>,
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
    stretch: Range<i64>,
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
