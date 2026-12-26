//! When the clocks disagree, only one can emit sound. Its filters need its
//! own continuous input, while gain reduction listens to both clocks before
//! and after the edge. Both paths use the usual seek and lookahead bounds.
use super::{
    AudioEffectRuntime, AudioMixProcessor, AudioMixSource, AudioMixer, ClipId, CompositeId,
    EditClock, HashMap, MIX_CHUNK_SAMPLE_FRAMES, MediaError, Rational, SoundFeed, Timeline,
    TrackId, TrackKind, add_signal,
    edit_clock::{Edge, Tap},
    samples_to_frame,
};

use std::sync::{Arc, OnceLock};

type Tracks = HashMap<TrackId, Vec<f32>>;

pub(super) struct EdgeMix {
    edge: Edge,
    full: Option<Box<FullMix>>,
    pub(super) replay: Option<Replay>,
    pub(super) detector: AudioMixProcessor,
    pub(super) context: Tracks,
    pub(super) program: Tracks,
}

impl EdgeMix {
    pub(super) fn new(edge: Edge, timeline: Timeline<'_>, rate: u32, channels: usize) -> Self {
        Self {
            edge,
            full: None,
            replay: None,
            detector: AudioMixProcessor::new(timeline, rate, channels, None),
            context: Tracks::new(),
            program: Tracks::new(),
        }
    }

    pub(super) fn mix(
        &mut self,
        program: &mut AudioMixProcessor,
        shared: Tracks,
        cursor: u64,
        start: u64,
        frames: usize,
    ) -> Result<Vec<f32>, MediaError> {
        let channels = program.channels;
        let count = frames
            .checked_mul(channels)
            .ok_or_else(|| MediaError::Backend("audio mix chunk is too large".to_owned()))?;
        for (track, samples) in shared {
            self.context
                .entry(track)
                .and_modify(|input| add_signal(input, &samples))
                .or_insert_with(|| samples.clone());
            self.program
                .entry(track)
                .and_modify(|input| add_signal(input, &samples))
                .or_insert(samples);
        }
        self.mix_full(Tap::BeforeCut, start, frames)?;
        let position = |at: u64| {
            usize::try_from(at.saturating_sub(cursor))
                .unwrap_or(usize::MAX)
                .min(frames)
                * channels
        };
        let cut = position(self.edge.start)..position(self.edge.end);
        if !cut.is_empty() {
            for samples in self.context.values_mut() {
                samples[cut.clone()].fill(0.0);
            }
            for (track, samples) in &self.program {
                self.context
                    .entry(*track)
                    .or_insert_with(|| vec![0.0; count])[cut.clone()]
                .copy_from_slice(&samples[cut.clone()]);
            }
        }
        self.mix_full(Tap::AfterCut, start, frames)?;
        let detector = &mut self.detector;
        let mut master = program.stage_tracks(&self.program, start, count, false);
        let mut mix = detector.stage_tracks(&self.context, start, count, false);
        let block = Block {
            start,
            cursor,
            edge: self.edge,
            channels,
            rate: program.sample_rate,
            fps: program.project_fps,
        };
        for index in 0..program.buses.len() {
            let (mut signal, _) = program.bus_input(index, &self.program, count);
            let (mut context, sidechain) = detector.bus_input(index, &self.context, count);
            let bus = &mut program.buses[index];
            let full = &mut detector.buses[index];
            block.process(
                (&mut bus.effects, &mut signal),
                (&mut full.effects, &mut context),
                &sidechain,
                0,
            );
            for (bus, samples, output) in [
                (bus, &mut signal, &mut master),
                (full, &mut context, &mut mix),
            ] {
                bus.gain
                    .apply(samples, channels, program.ramp_frames, start);
                bus.pad.process_buffer(samples, channels);
                add_signal(output, samples);
            }
        }
        self.program.clear();
        self.context.clear();
        program
            .master
            .gain
            .apply(&mut master, channels, program.ramp_frames, start);
        detector
            .master
            .gain
            .apply(&mut mix, channels, program.ramp_frames, start);
        block.process(
            (&mut program.master.effects, &mut master),
            (&mut detector.master.effects, &mut mix),
            &[],
            program.bus_stage_frames,
        );
        program.master.pad.process_buffer(&mut master, channels);
        if let Some(full) = &self.full
            && let Some(at) = full.join_at
        {
            let end = position(at);
            master[..end].copy_from_slice(&full.output[..end]);
        }
        Ok(master)
    }
}

struct FullMix {
    tap: Tap,
    join_at: Option<u64>,
    processor: AudioMixProcessor,
    output: Vec<f32>,
}

impl EdgeMix {
    pub(super) fn share_inputs(
        &mut self,
        tap: Tap,
        timeline: Timeline<'_>,
        join_delay: Option<u64>,
    ) {
        let mut processor = AudioMixProcessor::new(
            timeline,
            self.detector.sample_rate,
            self.detector.channels,
            None,
        );
        processor.key_tracks.clone_from(&self.detector.key_tracks);
        self.full = Some(Box::new(FullMix {
            tap,
            join_at: join_delay.map(|delay| self.edge.start.saturating_add(delay)),
            processor,
            output: Vec::new(),
        }));
    }

    pub(super) fn discard_output(&mut self) {
        if self
            .replay
            .as_ref()
            .is_some_and(|slot| slot.get().is_some())
        {
            self.replay = None;
        }
    }

    pub(super) fn update_audio_mix(&mut self, timeline: Timeline<'_>) {
        self.discard_output();
        self.detector.update_audio_mix(timeline);
        if let Some(full) = &mut self.full {
            full.processor.update_audio_mix(timeline);
        }
    }

    fn mix_full(&mut self, tap: Tap, start: u64, frames: usize) -> Result<(), MediaError> {
        if let Some(full) = &mut self.full
            && full.tap == tap
        {
            full.output = full.processor.mix_chunk(&self.context, start, frames)?;
        }
        Ok(())
    }

    pub(super) fn add_pair(
        &mut self,
        source: &mut AudioMixSource,
        count: usize,
        range: std::ops::Range<usize>,
    ) -> Result<(), MediaError> {
        let missing = || MediaError::Backend("missing shot mix at an audio cut".to_owned());
        let SoundFeed::Shot { mixer, .. } = &mut source.feed else {
            return Err(missing());
        };
        let channels = mixer.output_channels.max(1);
        let program = self
            .program
            .entry(source.track)
            .or_insert_with(|| vec![0.0; count]);
        let context = self
            .context
            .entry(source.track)
            .or_insert_with(|| vec![0.0; count]);
        mixer.preroll()?;
        source.opened = true;
        let mut index = range.start;
        while index < range.end {
            let Some(samples) = mixer.mix_next((range.end - index) / channels)? else {
                source.finished = true;
                break;
            };
            let full = &mixer
                .edge
                .as_ref()
                .and_then(|edge| edge.full.as_ref())
                .ok_or_else(missing)?
                .output;
            debug_assert_eq!(samples.len(), full.len());
            for (frame, mixed) in samples
                .chunks_exact(channels)
                .zip(full.chunks_exact(channels))
            {
                let gain = source.shaping.gain_at(source.next_project_sample);
                for channel in 0..channels {
                    program[index] += frame[channel] * gain;
                    if source.next_project_sample < self.edge.start {
                        context[index] += mixed[channel] * gain;
                    }
                    index += 1;
                }
                source.next_project_sample += 1;
            }
        }
        Ok(())
    }
}

type Replay = Arc<OnceLock<Vec<f32>>>;

#[derive(PartialEq, Eq, Hash)]
struct Request {
    shot: CompositeId,
    clip: ClipId,
    track: TrackId,
    audio: bool,
    clock: EditClock,
    origin: i128,
    anchor: u64,
}

struct Cuts {
    remaining: u64,
    requests: HashMap<Request, Replay>,
}

impl Cuts {
    fn link(&mut self, mixer: &mut AudioMixer, origin: i128) {
        for source in &mut mixer.sources {
            let SoundFeed::Shot { composite, mixer } = &mut source.feed else {
                continue;
            };
            let origin = origin + i128::from(source.project_sample_start)
                - i128::from(source.source_sample_start);
            if let Some(edge) = &mut mixer.edge
                && edge.full.is_none()
                && source.source_sample_start == edge.edge.start
                && source.source_sample_end == edge.edge.end
                && source.project_sample_end - source.project_sample_start
                    == edge.edge.end - edge.edge.start
            {
                let key = Request {
                    shot: *composite,
                    clip: source.clip,
                    track: source.track,
                    audio: mixer.shot == Some(TrackKind::Audio),
                    clock: mixer.clock,
                    origin,
                    anchor: mixer.decode_from,
                };
                let length = edge.edge.end - edge.edge.start;
                if let Some(output) = self.requests.get(&key) {
                    edge.replay = Some(Arc::clone(output));
                } else if length <= self.remaining {
                    self.remaining -= length;
                    let output = Replay::default();
                    self.requests.insert(key, Arc::clone(&output));
                    edge.replay = Some(output);
                }
            }
            self.link(mixer, origin);
        }
    }
}

impl AudioMixer {
    // Only complete cut outputs can wait for another parent. Limit all such
    // samples together to one mixer block, regardless of the preroll length.
    pub(super) fn link_cuts(&mut self) {
        if self.output_rate != kinewright_core::AUDIO_EDIT_RATE {
            Cuts {
                remaining: MIX_CHUNK_SAMPLE_FRAMES as u64,
                requests: HashMap::new(),
            }
            .link(self, 0);
        }
    }

    pub(super) fn start_shot(&mut self, wanted: usize) -> Result<Vec<f32>, MediaError> {
        let replay = self.edge.as_mut().and_then(|edge| edge.replay.take());
        let frames = self.end_sample.saturating_sub(self.preroll_end);
        if let Some(replay) = replay
            && frames.saturating_mul(self.output_channels as u64) == wanted as u64
        {
            if let Some(output) = replay.get() {
                return Ok(output.clone());
            }
            if Arc::strong_count(&replay) > 1 {
                self.preroll()?;
                let output = self.mix_next(MIX_CHUNK_SAMPLE_FRAMES)?.unwrap_or_default();
                if output.len() == wanted {
                    let _ = replay.set(output.clone());
                }
                return Ok(output);
            }
        }
        self.preroll()?;
        Ok(Vec::new())
    }
}

struct Block {
    start: u64,
    cursor: u64,
    edge: Edge,
    channels: usize,
    rate: u32,
    fps: Rational,
}

impl Block {
    fn process(
        &self,
        (effects, signal): (&mut [AudioEffectRuntime], &mut [f32]),
        (detectors, context): (&mut [AudioEffectRuntime], &mut [f32]),
        sidechain: &[f32],
        delay: usize,
    ) {
        if effects.is_empty() {
            return;
        }
        let edge = self.edge.start..self.edge.end;
        for (i, (samples, full)) in signal
            .chunks_exact_mut(self.channels)
            .zip(context.chunks_exact_mut(self.channels))
            .enumerate()
        {
            let at = samples_to_frame(self.start.saturating_add(i as u64), self.rate, self.fps);
            let key = sidechain
                .get(i * self.channels..(i + 1) * self.channels)
                .unwrap_or_default();
            let cursor = self.cursor.saturating_add(i as u64);
            let mut delay = delay;
            for (effect, detector) in effects.iter_mut().zip(&mut *detectors) {
                // A preceding filter can ring on a silent input. Align the
                // detector tap with the signal at this node's own input.
                if cursor
                    .checked_sub(delay as u64)
                    .is_some_and(|t| edge.contains(&t))
                {
                    full.copy_from_slice(samples);
                }
                detector.process_linked(full, key, at, self.rate, Some((effect, samples)));
                delay += effect.latency_frames;
            }
        }
    }
}
