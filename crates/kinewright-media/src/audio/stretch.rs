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

pub(crate) const SLOWEST: f64 = 0.05;
pub(crate) const FASTEST: f64 = 10.0;

const HOPS_PER_SECOND: u32 = 50;
const SEARCHES_PER_SECOND: u32 = 80;
const COARSE_RATE: u32 = 6_000;
const BLOCK_HOPS: i64 = 96;
const DRIFT_COST: f64 = 0.001;

pub(crate) fn supported(clip: &Clip) -> bool {
    cfg!(feature = "blood-audio") && clip.content.is_media() && !clip.plays_in_real_time()
}

struct Search {
    coarse: i64,
    radius: i64,
    margin: i64,
}

impl Search {
    const fn for_rate(rate: u32) -> Self {
        let coarse = if rate < COARSE_RATE {
            1
        } else {
            rate / COARSE_RATE
        };
        let radius = (rate / SEARCHES_PER_SECOND).div_ceil(coarse);
        Self {
            coarse: coarse as i64,
            radius: radius as i64,
            margin: ((radius + 2) * coarse) as i64,
        }
    }
}

const fn hop_samples(rate: u32) -> u32 {
    let samples = rate / HOPS_PER_SECOND;
    if samples < 2 { 2 } else { samples }
}

pub(crate) const fn working_bytes(rate: u32, channels: u16) -> u64 {
    let hop = hop_samples(rate) as u64;
    let search = Search::for_rate(rate);
    let grains = (BLOCK_HOPS as u64 * 3).div_ceil(2) + 1;
    let samples = (grains + 1) * (3 * hop + 2 * search.margin as u64) * channels as u64;
    let width = 2 * (search.radius + search.coarse) as u64 + 1;
    samples * size_of::<f32>() as u64 + grains * width * size_of::<u16>() as u64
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

#[derive(Debug, Clone, PartialEq)]
pub(super) struct TimeMap {
    speed: Speed,
    source: Range<i64>,
    origin: u64,
    length: i64,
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
            rate,
        }))
    }

    fn position(&self, at: i64) -> f64 {
        match &self.speed {
            Speed::Constant(speed) => self.source.start as f64 + at as f64 * speed,
            Speed::Curve {
                remap,
                project_frame,
                source_frame,
            } => {
                let frame = at as f64 / project_frame;
                let previous = if remap.holds_at(TimeCode(frame.floor() as i64 - 1)) {
                    frame.floor()
                } else {
                    frame - 1.0
                };
                let edge = curve_position(remap, frame).max(curve_position(remap, previous));
                edge * source_frame
            }
        }
    }

    fn hop(&self) -> i64 {
        i64::from(hop_samples(self.rate))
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

    fn grains(&self, block: i64) -> Vec<Grain> {
        let range = self.block_grains(block);
        let indices = range.start..=range.end;
        let unbroken = || {
            indices
                .clone()
                .map(|g| self.grain(g, self.source.clone()))
                .collect()
        };
        let Speed::Curve {
            remap,
            project_frame,
            source_frame,
        } = &self.speed
        else {
            return unbroken();
        };
        let end = remap.duration;
        let mut holds = remap.held_intervals(TimeCode::ZERO..end).peekable();
        if holds.peek().is_none() {
            return unbroken();
        }
        let mut start = TimeCode::ZERO;
        let mut bounds = None;
        let sample = |frame: TimeCode| (frame.0 as f64 * project_frame).round() as i64;
        indices
            .map(|g| {
                let left = self.centre((g - 1).max(0));
                let right = self.centre((g + 1).min(self.hops()));
                while let Some(hold) = holds.next_if(|hold| sample(hold.end) <= left) {
                    start = hold.end;
                    bounds = None;
                }
                let stop = holds.peek().map_or(end, |hold| hold.start);
                if stop < end && right > sample(stop) {
                    return self.grain(g, 0..0);
                }
                let source = bounds.get_or_insert_with(|| {
                    let (low, high) = remap.audio_bounds(start, stop);
                    let at = |place: i64| {
                        (place as f64 * source_frame / MILLI_FRAMES as f64).round() as i64
                    };
                    at(low).max(self.source.start)..at(high).min(self.source.end)
                });
                self.grain(g, source.clone())
            })
            .collect()
    }

    fn grain(&self, index: i64, source: Range<i64>) -> Grain {
        let centre = self.centre(index);
        let before = centre - self.centre((index - 1).max(0));
        let after = self.centre((index + 1).min(self.hops())) - centre;
        let [from, to] = [-1, 1].map(|side| (centre + side * self.hop() / 2).clamp(0, self.length));
        let speed = (self.position(to) - self.position(from)) / (to - from).max(1) as f64;
        let reversed = speed < 0.0;
        let at = self.position(centre).round() as i64;
        let (first, last) = if reversed {
            (source.start + after, source.end - before)
        } else {
            (source.start + before, source.end - after)
        };
        let at = if first <= last {
            at.clamp(first, last)
        } else {
            at.max(source.start).min(source.end)
        };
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
            audible: !source.is_empty() && (SLOWEST..=FASTEST + 1e-6).contains(&speed.abs()),
            bounds: source,
            offsets: back.min(0)..ahead.max(0) + 1,
            reach: 0,
            samples: Vec::new(),
        }
    }
}

fn curve_position(remap: &TimeRemap, frame: f64) -> f64 {
    let keys = &remap.curve.keyframes;
    let whole = frame.floor() as i64;
    let next = keys.partition_point(|key| key.at.0 <= whole);
    if next > 0 && keys[next - 1].interpolation == KeyframeInterpolation::Hold {
        return remap.position(TimeCode(whole)) as f64 / MILLI_FRAMES as f64;
    }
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

struct Grain {
    centre: i64,
    before: i64,
    after: i64,
    at: i64,
    reversed: bool,
    audible: bool,
    bounds: Range<i64>,
    offsets: Range<i64>,
    reach: i64,
    samples: Vec<f32>,
}

impl Grain {
    fn window(&self, margin: i64) -> Range<i64> {
        let (back, ahead) = (self.before + margin, self.after + margin);
        if self.reversed {
            self.at - ahead..self.at + back
        } else {
            self.at - back..self.at + ahead
        }
    }

    fn source(&self, margin: i64) -> Range<i64> {
        let window = self.window(margin);
        window.start.max(self.bounds.start)..window.end.min(self.bounds.end)
    }

    fn fill(&mut self, margin: i64, mut samples: Vec<f32>, channels: usize) {
        let window = self.window(margin);
        let width = (window.end - window.start) as usize * channels;
        if samples.len() < width {
            let start = (self.source(margin).start - window.start) as usize * channels;
            let mut padded = vec![0.0; width];
            padded[start..start + samples.len()].copy_from_slice(&samples);
            samples = padded;
        }
        if self.reversed {
            samples.reverse();
            for frame in samples.chunks_exact_mut(channels) {
                frame.reverse();
            }
        }
        self.reach = self.before + margin;
        self.samples = samples;
    }

    fn settle(&mut self, offset: i64, channels: usize) {
        if self.samples.is_empty() {
            return;
        }
        let first = (self.reach + offset - self.before) as usize * channels;
        let count = (self.before + self.after) as usize * channels;
        self.samples = self.samples[first..first + count].to_vec();
        self.reach = self.before;
    }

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
        let Search {
            coarse,
            radius,
            margin,
        } = Search::for_rate(map.rate);
        let range = map.block_grains(index);
        let mut grains = map.grains(index);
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
    let mut best = vec![f64::INFINITY; width];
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
        best.fill(f64::INFINITY);
        let mut previous = vec![0_u16; width];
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
                if cost < best[b] {
                    best[b] = cost;
                    previous[b] = a as u16;
                }
                sum -= terms[place];
                sum += terms.get(place + count).copied().unwrap_or(0.0);
            }
        }
        for (place, cost) in costs.iter_mut().enumerate() {
            *cost = if allowed(next, place) {
                best[place] + drift(place)
            } else {
                f64::INFINITY
            };
        }
        steps.push(previous);
    }
    let mut place = (0..width)
        .min_by(|&a, &b| costs[a].total_cmp(&costs[b]))
        .unwrap_or(0);
    let mut offsets = vec![0; grains.len()];
    for grain in (1..=last).rev() {
        offsets[grain] = offset(grain, place);
        place = usize::from(steps[grain - 1][place]);
    }
    offsets
}

#[derive(Default)]
struct Reader {
    decoder: Option<Box<AudioDecoder>>,
    start: i64,
    samples: Vec<f32>,
    ended: bool,
}

impl Reader {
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
        let near = self.ended || from <= held(self) + super::preroll_samples(rate) as i64;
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

    pub(super) fn reset(&mut self) {
        self.reader = Reader::default();
    }

    pub(super) fn retire(&mut self) {
        self.reset();
        self.block = None;
        self.reservation = None;
    }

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
        options.reserve_processing(&mut self.reservation, working_bytes(map.rate, channels))?;
        let grain = (at / map.hop()).min(map.hops() - 1);
        let index = (grain / BLOCK_HOPS).min(map.blocks() - 1);
        let width = usize::from(channels.max(1));
        let block = match self.block.take().filter(|block| block.index == index) {
            Some(block) => block,
            None => Block::plan(map, index, width, |wanted| {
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
