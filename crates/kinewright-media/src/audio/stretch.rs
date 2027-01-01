//! Pitch-preserving sound for retimed media clips.
//!
//! Short grains of the source play at their natural rate, centred on points a
//! fixed number of samples apart from the clip's start. Each block of grains
//! begins and ends exactly on the clip's time map. Between those anchors one
//! shortest path through the possible offsets lines up every overlap, and all
//! channels share it. A sample therefore depends only on its place in the clip,
//! never on the chunk or seek that asked for it.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "media positions stay far below 2^52 samples"
)]

use std::{ops::Range, path::Path};

use kinewright_core::{
    Clip, KeyframeInterpolation, MILLI_FRAMES, MediaError, Rational, TimeCode, TimeRemap, Timeline,
};

use super::{AudioDecoder, ReadOptions, SoundSegment, frame_to_samples, packet_index};
use crate::decode::backend;

/// Silent below this speed, where a grain would repeat as a buzz.
pub(crate) const SLOWEST: f64 = 0.05;
pub(crate) const FASTEST: f64 = 10.0;

const HOPS_PER_SECOND: u32 = 50;
/// One side of the offset search reaches a whole period down to 40 Hz in all.
const SEARCHES_PER_SECOND: u32 = 80;
const COARSE_RATE: u32 = 6_000;
/// Returning to the time map shifts a block by up to half a period. Spread over
/// two seconds that is below 5 cents for a 100 Hz voice.
const BLOCK_HOPS: i64 = 96;
/// Favours the offset nearest the time map among equally smooth ones.
const DRIFT_COST: f64 = 0.001;

/// Whether `clip` is retimed and still plays its own sound.
pub(crate) fn supported(clip: &Clip) -> bool {
    cfg!(feature = "blood-audio") && clip.content.is_media() && !clip.plays_in_real_time()
}

/// The most one cursor holds beside its decoder.
pub(crate) const fn working_bytes(rate: u32, channels: u16) -> u64 {
    let hop = (rate / HOPS_PER_SECOND) as u64;
    let reach = (rate / SEARCHES_PER_SECOND + 2 * (rate / COARSE_RATE) + 2) as u64;
    let grains = (BLOCK_HOPS as u64 * 3).div_ceil(2) + 1;
    (grains + 1) * (3 * hop + 2 * reach) * channels as u64 * size_of::<f32>() as u64
}

#[derive(Debug, Clone, PartialEq)]
enum Speed {
    Constant(f64),
    Curve {
        remap: Box<TimeRemap>,
        project_frame: f64,
        source_frame: f64,
    },
}

/// Where a clip's own samples come from, on the output's sample clock.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TimeMap {
    speed: Speed,
    source: Range<i64>,
    /// The mix sample the clip starts on.
    origin: u64,
    length: i64,
    frame: f64,
    rate: u32,
}

impl TimeMap {
    pub(super) fn new(
        timeline: Timeline<'_>,
        segment: &SoundSegment<'_>,
        offset: u64,
        rate: u32,
    ) -> Result<Option<Self>, MediaError> {
        let clip = segment.clip;
        if !supported(clip) {
            return Ok(None);
        }
        let duration = timeline.clip_duration(clip).map_err(backend)?;
        let end = clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| MediaError::Backend("timeline audio position overflowed".into()))?;
        let at = |frame| frame_to_samples(frame, rate, timeline.fps);
        let origin = at(clip.timeline_start);
        let source = |frame| frame_to_samples(frame, rate, segment.source_fps) as i64;
        let samples_per = |fps: Rational| {
            f64::from(rate) * f64::from(fps.denominator()) / f64::from(fps.numerator())
        };
        Ok(Some(Self {
            speed: match &clip.time_remap {
                Some(remap) => Speed::Curve {
                    remap: remap.clone(),
                    project_frame: samples_per(timeline.fps),
                    source_frame: samples_per(segment.source_fps),
                },
                None => Speed::Constant(f64::from(clip.speed_percent) / 100.0),
            },
            source: source(clip.source_range.start)..source(clip.source_range.end),
            origin: origin.saturating_add(offset),
            length: at(end).saturating_sub(origin) as i64,
            frame: samples_per(timeline.fps),
            rate,
        }))
    }

    /// The source sample reached `at` samples into the clip.
    fn position(&self, at: i64) -> f64 {
        match &self.speed {
            Speed::Constant(speed) => self.source.start as f64 + at as f64 * speed,
            Speed::Curve {
                remap,
                project_frame,
                source_frame,
            } => curve_position(remap, at as f64 / project_frame) * source_frame,
        }
    }

    fn hop(&self) -> i64 {
        i64::from((self.rate / HOPS_PER_SECOND).max(2))
    }

    fn hops(&self) -> i64 {
        ((self.length + self.hop() / 2) / self.hop()).max(1)
    }

    fn blocks(&self) -> i64 {
        ((self.hops() + BLOCK_HOPS / 2) / BLOCK_HOPS).max(1)
    }

    fn centre(&self, grain: i64) -> i64 {
        if grain == self.hops() {
            self.length
        } else {
            grain * self.hop()
        }
    }

    fn block_grains(&self, block: i64) -> Range<i64> {
        let end = if block + 1 == self.blocks() {
            self.hops()
        } else {
            (block + 1) * BLOCK_HOPS
        };
        block * BLOCK_HOPS..end
    }

    fn grain(&self, index: i64) -> Grain {
        let centre = self.centre(index);
        let before = centre - self.centre((index - 1).max(0));
        let after = self.centre((index + 1).min(self.hops())) - centre;
        let [from, to] = [-1, 1].map(|side| (centre + side * self.hop() / 2).clamp(0, self.length));
        let speed = (self.position(to) - self.position(from)) / (to - from).max(1) as f64;
        let reversed = speed < 0.0;
        let mut at = self.position(centre);
        if reversed {
            // A mirrored picture shows frame `n` from its start. The sound of
            // that frame, turned round, starts at its end.
            at -= speed * self.frame;
        }
        // In the direction of play: everything heard without an offset lies
        // inside the clip's own source, if the source is long enough.
        let (first, last) = if reversed {
            (self.source.start + after, self.source.end - before)
        } else {
            (self.source.start + before, self.source.end - after)
        };
        let at = (at.round() as i64).min(last).max(first);
        let (mut back, mut ahead) = (first - at, last - at);
        if reversed {
            (back, ahead) = (-ahead, -back);
        }
        Grain {
            centre,
            before,
            after,
            at,
            reversed,
            audible: (SLOWEST..=FASTEST + 1e-6).contains(&speed.abs()),
            offsets: back.min(0)..ahead.max(0) + 1,
            reach: 0,
            samples: Vec::new(),
        }
    }
}

/// The source frame at `frame`, which may lie between two project frames.
fn curve_position(remap: &TimeRemap, frame: f64) -> f64 {
    let keys = &remap.curve.keyframes;
    let whole = frame.floor() as i64;
    let next = keys.partition_point(|key| key.at.0 <= whole);
    let (left, right, along) = if next > 0
        && let Some(right) = keys.get(next)
        && keys[next - 1].interpolation == KeyframeInterpolation::Linear
    {
        let exact = |index: usize| {
            let part = (remap.fractions.as_ref())
                .map_or(0.0, |f| f.remainders[index] as f64 / f.divisor as f64);
            keys[index].value as f64 + part
        };
        let left = keys[next - 1].at.0;
        let along = (frame - left as f64) / (right.at.0 - left) as f64;
        (exact(next - 1), exact(next), along)
    } else {
        let place = |at| remap.position(TimeCode(at)) as f64;
        (place(whole), place(whole + 1), frame - whole as f64)
    };
    (left + (right - left) * along) / MILLI_FRAMES as f64
}

/// One piece of the source, in the order it plays.
struct Grain {
    centre: i64,
    before: i64,
    after: i64,
    /// The source boundary under `centre` before any offset.
    at: i64,
    reversed: bool,
    audible: bool,
    /// Offsets that stay inside the clip's own source.
    offsets: Range<i64>,
    /// Frames of `samples` before the centre.
    reach: i64,
    samples: Vec<f32>,
}

impl Grain {
    fn source(&self, margin: i64) -> Range<i64> {
        let (back, ahead) = (self.before + margin, self.after + margin);
        if self.reversed {
            self.at - ahead..self.at + back
        } else {
            self.at - back..self.at + ahead
        }
    }

    fn fill(&mut self, margin: i64, mut samples: Vec<f32>, channels: usize) {
        if self.reversed {
            samples.reverse();
            for frame in samples.chunks_exact_mut(channels) {
                frame.reverse();
            }
        }
        self.reach = self.before + margin;
        self.samples = samples;
    }

    /// Keep only what plays at `offset`.
    fn settle(&mut self, offset: i64, channels: usize) {
        if self.samples.is_empty() {
            return;
        }
        let first = (self.reach + offset - self.before) as usize * channels;
        let count = (self.before + self.after) as usize * channels;
        self.samples = self.samples[first..first + count].to_vec();
        self.reach = self.before;
    }

    /// Averages of `step` frames from `from` frames after the centre.
    fn averages(&self, from: i64, step: i64, count: usize, channels: usize) -> Vec<[f32; 2]> {
        let first = (self.reach + from) as usize * channels;
        let scale = 1.0 / step as f32;
        self.samples[first..]
            .chunks_exact(channels * step as usize)
            .take(count)
            .map(|part| {
                let mut sum = [0.0; 2];
                for frame in part.chunks_exact(channels) {
                    for (sum, sample) in sum.iter_mut().zip(frame) {
                        *sum += sample * scale;
                    }
                }
                sum
            })
            .collect()
    }
}

struct Block {
    index: i64,
    first: i64,
    grains: Vec<Grain>,
}

impl Block {
    fn plan(
        map: &TimeMap,
        index: i64,
        channels: usize,
        mut fetch: impl FnMut(Range<i64>) -> Result<Vec<f32>, MediaError>,
    ) -> Result<Self, MediaError> {
        let coarse = i64::from(map.rate / COARSE_RATE).max(1);
        let radius = i64::from((map.rate / SEARCHES_PER_SECOND).div_ceil(coarse as u32));
        let margin = radius * coarse + 2 * coarse;
        let range = map.block_grains(index);
        let mut grains: Vec<_> = (range.start..=range.end).map(|g| map.grain(g)).collect();
        // One pass through the file, whichever way the clip plays it.
        let mut order: Vec<_> = (0..grains.len()).filter(|&g| grains[g].audible).collect();
        order.sort_by_key(|&g| grains[g].source(margin).start);
        for g in order {
            let samples = fetch(grains[g].source(margin))?;
            grains[g].fill(margin, samples, channels);
        }
        let level = vec![0; grains.len()];
        let mut offsets = align(&grains, &level, coarse, radius, channels, margin);
        if coarse > 1 {
            offsets = align(&grains, &offsets, 1, coarse, channels, margin);
        }
        for (grain, offset) in grains.iter_mut().zip(offsets) {
            grain.settle(offset, channels);
        }
        Ok(Self {
            index,
            first: range.start,
            grains,
        })
    }

    /// What plays from `at` up to the next grain's centre.
    fn render(&self, overlap: usize, at: i64, channels: usize) -> Vec<f32> {
        let (left, right) = (&self.grains[overlap], &self.grains[overlap + 1]);
        let hop = right.centre - left.centre;
        let skip = at - left.centre;
        let mut output = vec![0.0; (hop - skip) as usize * channels];
        let fade = |frame: usize| {
            let turn = ((skip + frame as i64) as f64 + 0.5) / hop as f64;
            (0.5 - 0.5 * (std::f64::consts::PI * turn).cos()) as f32
        };
        for (grain, from, rising) in [
            (left, left.reach + skip, false),
            (right, right.reach - hop + skip, true),
        ] {
            if grain.samples.is_empty() {
                continue;
            }
            let samples = &grain.samples[from as usize * channels..];
            for (frame, (output, samples)) in output
                .chunks_exact_mut(channels)
                .zip(samples.chunks_exact(channels))
                .enumerate()
            {
                let gain = fade(frame);
                let gain = if rising { gain } else { 1.0 - gain };
                for (output, sample) in output.iter_mut().zip(samples) {
                    *output += sample * gain;
                }
            }
        }
        output
    }
}

/// The offsets that make the block's overlaps differ least in all, with both
/// ends on the time map. Spreading a leftover phase costs less than one jump.
fn align(
    grains: &[Grain],
    centres: &[i64],
    step: i64,
    radius: i64,
    channels: usize,
    margin: i64,
) -> Vec<i64> {
    let width = 2 * radius as usize + 1;
    let last = grains.len() - 1;
    let offset = |grain: usize, place: usize| centres[grain] + (place as i64 - radius) * step;
    let allowed = |grain: usize, place: usize| {
        let offset = offset(grain, place);
        if grain == 0 || grain == last {
            offset == 0
        } else {
            grains[grain].offsets.contains(&offset)
        }
    };
    let mut costs: Vec<f64> = (0..width)
        .map(|place| {
            if allowed(0, place) {
                0.0
            } else {
                f64::INFINITY
            }
        })
        .collect();
    let mut steps = Vec::with_capacity(last);
    let mut terms = Vec::new();
    for next in 1..=last {
        let (left, right) = (&grains[next - 1], &grains[next]);
        let hop = right.centre - left.centre;
        let count = (hop / step).max(1) as usize;
        let [tail, head] =
            [(left, offset(next - 1, 0)), (right, offset(next, 0) - hop)].map(|(grain, from)| {
                if left.audible && right.audible {
                    grain.averages(from, step, width + count - 1, channels)
                } else {
                    vec![[0.0; 2]; width + count - 1]
                }
            });
        let energy: f64 = head[radius as usize..][..count]
            .iter()
            .map(|[a, b]| f64::from(a * a + b * b))
            .sum();
        let drift = |place: usize| {
            let part = offset(next, place) as f64 / margin as f64;
            (DRIFT_COST * energy + 1e-9) * part * part
        };
        let mut best = vec![(f64::INFINITY, 0_u16); width];
        // `tail[a + i]` against `head[b + i]` for a fixed `b - a` is one run
        // of differences under a sliding window.
        for shift in 1 - width as i64..width as i64 {
            let from = (-shift).max(0) as usize;
            let to = (width as i64 - shift.max(0)) as usize;
            let other = (from as i64 + shift) as usize;
            terms.clear();
            terms.extend(
                (tail[from..to + count - 1].iter())
                    .zip(&head[other..])
                    .map(|(a, b)| {
                        let (x, y) = (a[0] - b[0], a[1] - b[1]);
                        f64::from(x * x + y * y)
                    }),
            );
            let mut sum: f64 = terms[..count].iter().sum();
            for place in 0..to - from {
                let (a, b) = (from + place, other + place);
                let cost = costs[a] + sum.max(0.0);
                if cost < best[b].0 {
                    best[b] = (cost, a as u16);
                }
                sum -= terms[place];
                sum += terms.get(place + count).copied().unwrap_or(0.0);
            }
        }
        for (place, (cost, _)) in best.iter_mut().enumerate() {
            *cost = if allowed(next, place) {
                *cost + drift(place)
            } else {
                f64::INFINITY
            };
        }
        costs = best.iter().map(|(cost, _)| *cost).collect();
        steps.push(best);
    }
    let mut place = (0..width)
        .min_by(|&a, &b| costs[a].total_cmp(&costs[b]))
        .unwrap_or(0);
    let mut offsets = vec![0; grains.len()];
    for grain in (1..=last).rev() {
        offsets[grain] = offset(grain, place);
        place = usize::from(steps[grain - 1][place].1);
    }
    offsets
}

/// Reads forward and keeps only what the next grain can still use.
#[derive(Default)]
struct Reader {
    decoder: Option<Box<AudioDecoder>>,
    start: i64,
    samples: Vec<f32>,
    ended: bool,
}

impl Reader {
    /// Source frames `wanted`, silent outside `bounds` and past the recording.
    fn read(
        &mut self,
        path: &Path,
        options: &ReadOptions<'_>,
        wanted: Range<i64>,
        bounds: &Range<i64>,
        rate: u32,
        channels: u16,
    ) -> Result<Vec<f32>, MediaError> {
        let width = usize::from(channels);
        let mut output = vec![0.0; (wanted.end - wanted.start) as usize * width];
        let (from, to) = (wanted.start.max(bounds.start), wanted.end.min(bounds.end));
        if from >= to {
            return Ok(output);
        }
        let held = |reader: &Self| reader.start + (reader.samples.len() / width) as i64;
        // Reading on is cheaper than a seek, which decodes a second of lead-in.
        let near = self.ended || from <= held(self) + i64::from(rate);
        if self.decoder.is_none() || from < self.start || !near {
            *self = Self::default();
            self.decoder = Some(Box::new(AudioDecoder::open_with(
                path,
                rate,
                channels,
                from as u64..bounds.end as u64,
                options,
            )?));
            self.start = from;
        }
        loop {
            let old = (from - self.start) as usize * width;
            let old = old.min(self.samples.len());
            self.samples.drain(..old);
            self.start += (old / width) as i64;
            if self.ended || held(self) >= to {
                break;
            }
            packet_index::check_wanted(options.cancel.as_ref())?;
            let chunk = match &mut self.decoder {
                Some(decoder) => decoder.next_chunk()?,
                None => None,
            };
            match chunk {
                Some(chunk) => self.samples.extend(chunk),
                None => self.ended = true,
            }
        }
        let first = (from - wanted.start) as usize * width;
        if self.start == from {
            let count = self.samples.len().min((to - from) as usize * width);
            output[first..first + count].copy_from_slice(&self.samples[..count]);
        }
        Ok(output)
    }
}

/// One retimed clip's sound, a bounded block at a time.
pub(super) struct Stretch {
    map: TimeMap,
    reader: Reader,
    block: Option<Block>,
    reservation: Option<crate::owned_io::LifetimeGuard>,
}

impl Stretch {
    pub(super) fn new(map: TimeMap) -> Box<Self> {
        Box::new(Self {
            map,
            reader: Reader::default(),
            block: None,
            reservation: None,
        })
    }

    pub(super) fn plays(&self, map: &TimeMap) -> bool {
        self.map == *map
    }

    /// Drop the decoder after an interrupted read. A finished block stays.
    pub(super) fn reset(&mut self) {
        self.reader = Reader::default();
    }

    pub(super) fn retire(&mut self) {
        self.reset();
        self.block = None;
        self.reservation = None;
    }

    /// Interleaved samples from mix sample `at`, up to the next grain. Empty
    /// outside the clip.
    pub(super) fn render(
        &mut self,
        path: &Path,
        options: &ReadOptions<'_>,
        at: u64,
        channels: u16,
    ) -> Result<Vec<f32>, MediaError> {
        let map = &self.map;
        let Some(at) = at.checked_sub(map.origin).map(|at| at as i64) else {
            return Ok(Vec::new());
        };
        if at >= map.length {
            return Ok(Vec::new());
        }
        // Delivery reserves this before it starts.
        if options.cancel.is_none()
            && self.reservation.is_none()
            && let Some(source) = options.source
        {
            self.reservation = Some(source.charge(working_bytes(map.rate, channels))?);
        }
        let grain = (at / map.hop()).min(map.hops() - 1);
        let index = (grain / BLOCK_HOPS).min(map.blocks() - 1);
        let width = usize::from(channels.max(1));
        let block = match self.block.take() {
            Some(block) if block.index == index => block,
            _ => Block::plan(map, index, width, |wanted| {
                self.reader
                    .read(path, options, wanted, &map.source, map.rate, channels)
            })?,
        };
        let output = block.render((grain - block.first) as usize, at, width);
        self.block = Some(block);
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
