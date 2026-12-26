//! A sample edit has a fixed 48 kHz stereo source clock. Convert to the device
//! clock only after decoding the requested source frames.

use super::{
    EditClock, ReadOptions, greatest_common_divisor, packet_index, positioned, short_recording,
};
use crate::decode::backend;
use ffmpeg_next as ffmpeg;
use kinewright_core::{AUDIO_EDIT_RATE, MediaError};
use std::{ops::Range, path::Path};

const CHUNK: u64 = 2048;
pub(super) const DIRECT_CHUNK: u64 = 8192;
const MAX_OUTPUT_SAMPLES: u64 = 16_384;
const MAX_PROJECT_INPUT: usize = 4096;
const MAX_PROJECT_OUTPUT: usize = 4096;

fn chunk(rate: u32, channels: u16) -> Result<(u64, u64), MediaError> {
    if rate == AUDIO_EDIT_RATE && channels == 2 {
        return Ok((DIRECT_CHUNK, 0));
    }
    if !(8000..=384_000).contains(&rate) || !(1..=MAX_OUTPUT_SAMPLES).contains(&u64::from(channels))
    {
        return Err(MediaError::Backend(
            "Unsupported recording output rate or channel count".into(),
        ));
    }
    let frames = (CHUNK * u64::from(rate) / u64::from(AUDIO_EDIT_RATE))
        .min(CHUNK)
        .min(MAX_OUTPUT_SAMPLES / u64::from(channels));
    let guard = 64 * u64::from(AUDIO_EDIT_RATE.div_ceil(rate));
    Ok((frames, guard))
}

#[derive(Default)]
pub(super) struct Recording {
    input: Input,
    native: Option<bool>,
    #[cfg(test)]
    pub(super) read_positioned: bool,
}

impl Recording {
    pub(super) fn reset(&mut self) {
        self.input = Input::default();
    }

    // A PCM WAV at the device rate has a contiguous sample clock. Keep
    // those dry samples verbatim instead of round-tripping through 48 kHz.
    pub(super) fn positioned(
        &mut self,
        path: &Path,
        options: &ReadOptions<'_>,
        rate: u32,
    ) -> Result<bool, MediaError> {
        if rate == AUDIO_EDIT_RATE {
            return Ok(true);
        }
        if self.native.is_none() {
            let stream = super::OpenedStream::open(path, rate, 0, options)?;
            self.native = Some(
                stream.input.format().name() == "wav"
                    && stream.stream.rate == rate
                    && stream.stream.start == 0
                    && stream.decoder.id().name().starts_with("pcm_"),
            );
        }
        Ok(self.native != Some(true))
    }

    pub(super) fn render(
        &mut self,
        path: &Path,
        options: &ReadOptions<'_>,
        source: Range<u64>,
        rate: u32,
        channels: u16,
    ) -> Result<Vec<f32>, MediaError> {
        packet_index::check_wanted(options.cancel.as_ref())?;
        let (frames, guard) = chunk(rate, channels)?;
        let direct = guard == 0;
        let end = source.end.min(source.start.saturating_add(frames));
        let at = |frame: u64| {
            u64::try_from(u128::from(frame) * u128::from(AUDIO_EDIT_RATE) / u128::from(rate.max(1)))
                .unwrap_or(u64::MAX)
        };
        let output = at(source.start).saturating_sub(guard)..at(end - 1).saturating_add(guard + 1);
        let until = at(source.end - 1).saturating_add(guard + 1);
        let stereo = self.input.read(
            path,
            options,
            output.clone(),
            until,
            super::recording_bytes(direct),
        )?;
        #[cfg(test)]
        {
            self.read_positioned = true;
        }
        if at(end - 1) - output.start >= stereo.len() as u64 / 2 {
            return Err(short_recording());
        }
        packet_index::check_wanted(options.cancel.as_ref())?;
        if direct {
            Ok(stereo.to_vec())
        } else {
            project(
                stereo,
                output.start,
                source.start..end,
                rate,
                channels,
                guard,
            )
        }
    }
}

#[derive(Default)]
struct Input {
    start: u64,
    samples: Vec<f32>,
    eof: Option<u64>,
    stream: positioned::Stream,
    reservation: Option<crate::owned_io::LifetimeGuard>,
}

impl Input {
    fn read(
        &mut self,
        path: &Path,
        options: &ReadOptions<'_>,
        frames: Range<u64>,
        until: u64,
        working_bytes: u64,
    ) -> Result<&[f32], MediaError> {
        // Delivery carries its cancellation signal into every nested shot
        // and reserves all runs up front. Playback and review pay as they go.
        if options.cancel.is_none()
            && self.reservation.is_none()
            && let Some(source) = options.source
        {
            self.reservation = Some(source.charge(working_bytes)?);
        }
        let drop = usize::try_from(frames.start.saturating_sub(self.start)).unwrap_or(usize::MAX);
        let skip = self.samples.len().min(drop.saturating_mul(2));
        self.samples.drain(..skip);
        self.start = frames.start;
        let old = self.samples.len();
        let from = self.start + old as u64 / 2;
        if self.eof.is_none() && from < frames.end {
            let len = usize::try_from(2 * (frames.end - self.start)).map_err(backend)?;
            self.samples.try_reserve_exact(len - old).map_err(backend)?;
            self.samples.resize(len, 0.);
            self.eof = self.stream.read(
                path,
                options,
                from..frames.end,
                until,
                &mut self.samples[old..],
            )?;
            if let Some(eof) = self.eof {
                self.samples
                    .truncate(usize::try_from(2 * (eof - self.start)).map_err(backend)?);
            }
        }
        let length = usize::try_from(2 * (frames.end - self.start)).map_err(backend)?;
        Ok(&self.samples[..self.samples.len().min(length)])
    }
}

// Start the resampler on a whole filter cycle and discard its lead-in.
// Every device sample then has the same phase across seeks, chunks and cuts.
fn project(
    samples: &[f32],
    start: u64,
    device: Range<u64>,
    rate: u32,
    channels: u16,
    guard: u64,
) -> Result<Vec<f32>, MediaError> {
    let divisor = greatest_common_divisor(AUDIO_EDIT_RATE, rate);
    let cycle = u64::from(AUDIO_EDIT_RATE / divisor);
    let lead = start % cycle;
    let origin = u128::from((start - lead) / cycle) * u128::from(rate / divisor);
    let mut skip = usize::try_from(u128::from(device.start) - origin).map_err(backend)?;
    let count = usize::try_from(device.end - device.start).map_err(backend)?;
    let format = ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar);
    let stereo = ffmpeg::ChannelLayout::STEREO;
    // Stereo occupies front left and right. Expand only the returned slice,
    // so a wide device never needs a second wide buffer for the lead-in.
    let layout = if channels == 1 {
        ffmpeg::ChannelLayout::MONO
    } else {
        stereo
    };
    let mut settings = ffmpeg::Dictionary::new();
    // Downsampling needs a longer filter for each phase.
    settings.set("phase_shift", if rate < 24_000 { "7" } else { "8" });
    let mut resampler = ffmpeg::software::resampling::Context::get_with(
        format,
        stereo,
        AUDIO_EDIT_RATE,
        format,
        layout,
        rate,
        settings,
    )
    .map_err(backend)?;
    let mut lead = usize::try_from(lead).map_err(backend)?;
    // Relatively prime rates can require almost one second of phase
    // alignment. Feed the silent prefix in small, disposable pieces.
    if lead > 128 {
        let mut silence = ffmpeg::frame::Audio::new(format, 256, stereo);
        silence.set_rate(AUDIO_EDIT_RATE);
        silence.plane_mut::<f32>(0).fill(0.);
        silence.plane_mut::<f32>(1).fill(0.);
        let mut discarded = ffmpeg::frame::Audio::new(format, MAX_PROJECT_OUTPUT, layout);
        discarded.set_rate(rate);
        while lead > 128 {
            let n = lead.min(256);
            silence.set_samples(n);
            discarded.set_samples(MAX_PROJECT_OUTPUT);
            resampler.run(&silence, &mut discarded).map_err(backend)?;
            skip = skip
                .checked_sub(discarded.samples())
                .ok_or_else(positioned::uncertain)?;
            lead -= n;
        }
    }
    let len = lead + samples.len() / 2 + usize::try_from(guard).map_err(backend)?;
    if len > MAX_PROJECT_INPUT || skip + count > MAX_PROJECT_OUTPUT {
        return Err(positioned::uncertain());
    }
    let mut input = ffmpeg::frame::Audio::new(format, len, stereo);
    input.set_rate(AUDIO_EDIT_RATE);
    for channel in 0..2 {
        let plane = input.plane_mut::<f32>(channel);
        plane.fill(0.);
        for (pair, slot) in samples.as_chunks::<2>().0.iter().zip(&mut plane[lead..]) {
            *slot = pair[channel];
        }
    }
    let mut output = ffmpeg::frame::Audio::new(format, skip + count, layout);
    output.set_rate(rate);
    resampler.run(&input, &mut output).map_err(backend)?;
    if output.samples() < skip + count {
        return Err(positioned::uncertain());
    }
    let mut pcm = vec![0.; count * usize::from(channels)];
    for channel in 0..usize::from(channels.min(2)) {
        let plane = output.plane::<f32>(channel);
        for (frame, &sample) in pcm
            .chunks_exact_mut(usize::from(channels))
            .zip(&plane[skip..skip + count])
        {
            frame[channel] = sample;
        }
    }
    Ok(pcm)
}

impl super::AudioMixSource {
    pub(crate) fn recording_export(
        timeline: kinewright_core::Timeline<'_>,
        segment: &super::SoundSegment<'_>,
        inputs: Option<&crate::owned_io::PlaybackInputs>,
        cancel: &kinewright_core::ExportCancellation,
    ) -> Result<Option<Box<Self>>, MediaError> {
        let span = segment.samples(timeline.fps, AUDIO_EDIT_RATE);
        let clock = EditClock::default();
        if segment.clip.sample_audio().is_none() {
            return Ok(None);
        }
        let run = clock
            .resolve(timeline, vec![segment.clone()], AUDIO_EDIT_RATE)
            .pop()
            .ok_or_else(short_recording)?;
        let setup = super::MixerSetup {
            output_rate: AUDIO_EDIT_RATE,
            output_channels: 2,
            inputs,
            cancel: Some(&cancel.shared_signal()),
            has_effects: false,
            live: None,
            depth: 0,
        };
        Ok(Some(Box::new(
            run.mix_source(timeline, span, setup, clock)?,
        )))
    }
}

#[test]
fn projected_recordings_fit_their_cursor_reservation() {
    for rate in [
        8000, 8001, 11025, 23_999, 24_000, 44_100, 47_999, 48_000, 96_000, 192_000, 383_999,
        384_000,
    ] {
        for channels in [1, 2, 6, 8, 16, 32, 64, 16_384] {
            let (count, guard) = chunk(rate, channels).unwrap();
            let frames =
                (count * u64::from(AUDIO_EDIT_RATE)).div_ceil(u64::from(rate)) + 1 + 2 * guard;
            let retained = positioned::MAX_TAIL_BYTES;
            let stereo = frames * 8;
            let device = if guard == 0 {
                0
            } else {
                let planes = (MAX_PROJECT_INPUT + MAX_PROJECT_OUTPUT) as u64 * 8;
                let resampler = 512 * 1024;
                planes + count * u64::from(channels) * 4 + resampler
            };
            let dry_input = if guard == 0 { count * 8 } else { stereo };
            let dry = retained + 2 * dry_input + device;
            assert!(
                dry <= super::recording_bytes(guard == 0),
                "dry {rate} Hz, {channels} channels, {dry} bytes"
            );
        }
    }
}
