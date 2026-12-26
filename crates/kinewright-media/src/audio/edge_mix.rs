//! When the clocks disagree, only one can emit sound. Its filters need its
//! own continuous input, while gain reduction listens to both clocks before
//! and after the edge. Both paths use the usual seek and lookahead bounds.
use super::{
    AudioEffectRuntime, AudioEffectState, AudioMixProcessor, HashMap, MediaError, Rational,
    Timeline, TrackId, add_signal, edit_clock::Edge, samples_to_frame,
};

type Tracks = HashMap<TrackId, Vec<f32>>;

pub(super) struct EdgeMix {
    edge: Edge,
    pub(super) detector: AudioMixProcessor,
    pub(super) context: Tracks,
    pub(super) program: Tracks,
}

impl EdgeMix {
    pub(super) fn new(edge: Edge, timeline: Timeline<'_>, rate: u32, channels: usize) -> Self {
        Self {
            edge,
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
            for tracks in [&mut self.context, &mut self.program] {
                add_signal(
                    tracks.entry(track).or_insert_with(|| vec![0.0; count]),
                    &samples,
                );
            }
        }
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
        Ok(master)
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
                if let Some(gain) = detector.process_frame(full, key, at, self.rate) {
                    match &mut effect.state {
                        AudioEffectState::Compressor(state) => state.delay.process(samples),
                        AudioEffectState::TruePeakLimiter(state) => state.delay.process(samples),
                        _ => {}
                    }
                    for sample in &mut *samples {
                        *sample *= gain;
                    }
                } else {
                    effect.process_frame(samples, key, at, self.rate);
                }
                delay += effect.latency_frames;
            }
        }
    }
}
