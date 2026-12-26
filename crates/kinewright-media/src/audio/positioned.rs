//! Absolute source frames for edits. A later frame proves a gap. Only a
//! drained decoder proves the end of the source.

use std::{ops::Range, path::Path};

use ffmpeg_next as ffmpeg;
use kinewright_core::{ExportCancellation, MediaError};

use super::{
    AudioDecoder, Begun, ReadOptions, SampleClock, nearest_sample, normalized_start, packet_index,
};
use crate::{decode::backend, export::AUDIO_RATE, owned_io::CertifiedSource};

const RATE: u64 = AUDIO_RATE as u64;
// FFmpeg seeks in signed microseconds.
pub(crate) const MAX_SEEK_FRAME: u64 = i64::MAX as u64 / 1_000_000 * RATE;

// Give history-dependent codecs (notably AAC noise synthesis) the same
// preroll for a frame regardless of the requested rectangle.
const BLOCK: u64 = 30 * RATE;

pub(crate) struct PositionedStereo {
    pub samples: Vec<f32>,
    pub source_frames: Option<u64>,
}

fn uncertain() -> MediaError {
    MediaError::Backend("Cannot determine audio sample position".into())
}

pub(super) fn picture_offset(
    input: &ffmpeg::format::context::Input,
    source: Option<&CertifiedSource>,
    audio: &ffmpeg::Stream<'_>,
) -> Result<i64, MediaError> {
    let video = match source.and_then(CertifiedSource::selected_streams) {
        Some((Some(index), _)) => Some(input.stream(index).ok_or_else(uncertain)?),
        Some((None, _)) => None,
        None => crate::codec_policy::best_stream(input, ffmpeg::media::Type::Video),
    };
    let Some(video) = video else {
        return Ok(0);
    };
    let start = |stream: &ffmpeg::Stream<'_>| {
        nearest_sample(
            normalized_start(stream.start_time()),
            stream.time_base(),
            AUDIO_RATE,
        )
    };
    start(audio)
        .checked_sub(start(&video))
        .ok_or_else(uncertain)
}

/// Read interleaved 48 kHz frames from a pinned source. Allows a 30 second
/// edit plus up to a second of context. The caller verifies source identity.
pub(crate) fn read_positioned_stereo(
    path: &Path,
    source: Option<&CertifiedSource>,
    frames: Range<u64>,
    cancellation: &ExportCancellation,
) -> Result<PositionedStereo, MediaError> {
    let signal = cancellation.shared_signal();
    packet_index::check_wanted(Some(&signal))?;
    if frames.is_empty() || frames.end - frames.start > BLOCK + RATE || frames.end > MAX_SEEK_FRAME
    {
        return Err(MediaError::Backend("Invalid audio sample range".into()));
    }
    let len = usize::try_from(2 * (frames.end - frames.start)).map_err(backend)?;
    let mut samples = Vec::new();
    samples.try_reserve_exact(len).map_err(backend)?;
    samples.resize(len, 0.0);
    let mut start = frames.start;
    let mut source_frames = None;
    while start < frames.end {
        let origin = start / BLOCK * BLOCK;
        let end = frames.end.min(origin + BLOCK);
        let options = ReadOptions {
            source,
            cancel: Some(signal.clone()),
            run_origin: Some(origin),
            positioned: true,
            ..ReadOptions::default()
        };
        let mut decoder = AudioDecoder::open_with(path, AUDIO_RATE, 2, start..end, &options)?;
        kinewright_media_input::packet_samples::read_only(&mut decoder.input, decoder.stream.index);
        let offset = |at| usize::try_from(2 * (at - frames.start)).expect("bounded read");
        let output = &mut samples[offset(start)..offset(end)];
        if let Some(eof) = decoder.read_positioned(start..end, output)? {
            if eof <= frames.start || eof < start {
                return Err(MediaError::Backend(
                    "No audio in the requested range".into(),
                ));
            }
            samples.truncate(offset(eof));
            source_frames = Some(eof);
            break;
        }
        start = end;
    }
    packet_index::check_wanted(Some(&signal))?;
    Ok(PositionedStereo {
        samples,
        source_frames,
    })
}

impl AudioDecoder {
    fn read_positioned(
        &mut self,
        range: Range<u64>,
        output: &mut [f32],
    ) -> Result<Option<u64>, MediaError> {
        let offset = self.edit_offset.expect("positioned read");
        let range = i64::try_from(range.start).map_err(backend)?
            ..i64::try_from(range.end).map_err(backend)?;
        let mut window = Window {
            range,
            output: output.as_chunks_mut::<2>().0,
            run_start: 0,
            offset,
        };
        // A backward seek can land on picture in the gap. The packet index
        // can still place the first sound beyond the requested start.
        let unindexed_seek = matches!(self.begun, Begun::Sought(None));
        let mut clock: Option<SampleClock> = None;
        let mut next = 0;
        let mut through = 0;
        loop {
            packet_index::check_wanted(self.cancel.as_ref())?;
            self.input.check_reads(&self.path)?;
            let Some(decoded) = self.receive_decoded()? else {
                if self.eof_sent {
                    return Ok(Some(u64::try_from(through).unwrap_or(0)));
                }
                self.send_next_packet()?;
                continue;
            };
            let rate = decoded.rate();
            if rate == 0
                || rate != self.stream.rate
                || decoded.is_corrupt()
                || decoded.has_decode_errors()
            {
                return Err(uncertain());
            }
            let pts = decoded.timestamp().ok_or_else(uncertain)?;
            let stamp = nearest_sample(
                pts.checked_sub(self.stream.start).ok_or_else(uncertain)?,
                self.stream.time_base,
                rate,
            );
            if stamp == i64::MAX {
                return Err(uncertain());
            }
            let size = i64::try_from(decoded.samples()).map_err(backend)?;
            let first = if let Some(clock) = &mut clock {
                clock.place(Some(stamp), decoded.samples())
            } else {
                let first = match &mut self.begun {
                    Begun::AtStart => stamp.max(0),
                    Begun::Sought(None) => stamp,
                    Begun::Sought(cursor) => cursor
                        .take()
                        .and_then(|cursor| cursor.end())
                        .and_then(|end| end.checked_sub(size))
                        .ok_or_else(uncertain)?,
                };
                clock = Some(SampleClock::starting_at(
                    first.checked_add(size).ok_or_else(uncertain)?,
                    rate,
                ));
                first
            };
            if self.resampler.is_none() || first != next {
                if self.resampler.is_some() {
                    if first < next {
                        return Err(uncertain());
                    }
                    self.finish_run(&mut window)?;
                }
                window.run_start = nearest_sample(
                    first,
                    ffmpeg::Rational(1, i32::try_from(rate).map_err(backend)?),
                    AUDIO_RATE,
                )
                .checked_add(offset)
                .ok_or_else(uncertain)?;
                if self.resampler.is_none()
                    && unindexed_seek
                    && window.run_start > window.range.start
                {
                    return Err(uncertain());
                }
                if window.run_start >= window.range.end {
                    return Ok(None);
                }
                self.start_resampler(&decoded)?;
                self.clock = Some(self.aligned_clock(&decoded, first)?);
            }
            next = first.checked_add(size).ok_or_else(uncertain)?;
            let converted = self.resample(&decoded)?;
            through = window.write(&converted, self.clock.as_mut().expect("started run"))?;
            if through >= window.range.end {
                return Ok(None);
            }
        }
    }

    fn finish_run(&mut self, window: &mut Window<'_>) -> Result<(), MediaError> {
        let resampler = self.resampler.as_mut().expect("started run");
        if let Some(delay) = resampler.delay() {
            let format = *resampler.output();
            let capacity = usize::try_from(delay.output).map_err(backend)? + 1;
            let mut tail =
                ffmpeg::frame::Audio::new(format.format, capacity, format.channel_layout);
            resampler.flush(&mut tail).map_err(backend)?;
            window.write(&tail, self.clock.as_mut().expect("started run"))?;
        }
        Ok(())
    }
}

struct Window<'a> {
    range: Range<i64>,
    output: &'a mut [[f32; 2]],
    run_start: i64,
    offset: i64,
}

impl Window<'_> {
    fn write(
        &mut self,
        frame: &ffmpeg::frame::Audio,
        clock: &mut SampleClock,
    ) -> Result<i64, MediaError> {
        let start = clock
            .place(None, frame.samples())
            .checked_add(self.offset)
            .ok_or_else(uncertain)?;
        let end = start
            .checked_add(i64::try_from(frame.samples()).map_err(backend)?)
            .ok_or_else(uncertain)?;
        // Silence used to prime the resampler belongs before this run.
        let first = start.max(self.run_start).max(self.range.start);
        let last = end.min(self.range.end);
        if first < last {
            let skip = usize::try_from(first - start).map_err(backend)?;
            let count = usize::try_from(last - first).map_err(backend)?;
            let at = usize::try_from(first - self.range.start).map_err(backend)?;
            let left = frame.plane::<f32>(0);
            let right = frame.plane::<f32>(1);
            for (i, pair) in self.output[at..at + count].iter_mut().enumerate() {
                *pair = [left[skip + i], right[skip + i]];
            }
        }
        Ok(end)
    }
}
