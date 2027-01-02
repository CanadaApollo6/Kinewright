//! Absolute source frames for edits. A later frame proves a gap. Only a
//! drained decoder proves the end of the source.

mod review;

use std::{collections::VecDeque, ops::Range, path::Path};

use ffmpeg_next as ffmpeg;
use kinewright_core::{ExportCancellation, MediaError};

use super::{
    AudioDecoder, Begun, IndexedStream, ReadOptions, SampleClock, nearest_sample, normalized_start,
    packet_index,
};
use crate::{decode::backend, export::AUDIO_RATE, owned_io::CertifiedSource};

const RATE: u64 = AUDIO_RATE as u64;
// FFmpeg seeks in signed microseconds.
pub(crate) const MAX_SEEK_FRAME: u64 = i64::MAX as u64 / 1_000_000 * RATE;

// Give history-dependent codecs (notably AAC noise synthesis) the same
// preroll for a frame regardless of the requested rectangle.
const BLOCK: u64 = 30 * RATE;
pub(super) const MAX_TAIL_BYTES: u64 = 256 * 1024;

pub(crate) struct PositionedStereo {
    pub samples: Vec<f32>,
    pub source_frames: Option<u64>,
}

pub(super) fn uncertain() -> MediaError {
    MediaError::Backend("Cannot determine audio sample position".into())
}

pub(super) fn picture_offset(
    input: &crate::owned_io::DecodeInput,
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
    let picture = input.picture_start(&video, source)?;
    nearest_sample(
        normalized_start(audio.start_time()),
        audio.time_base(),
        AUDIO_RATE,
    )
    .checked_sub(nearest_sample(picture, video.time_base(), AUDIO_RATE))
    .ok_or_else(uncertain)
}

/// Walk once from the start, including picture offset, holes and filter tail.
/// No output buffer or periodic codec restart is needed to find the end.
pub(super) fn count(
    path: &Path,
    source: Option<&CertifiedSource>,
    cancellation: &ExportCancellation,
) -> Result<u64, MediaError> {
    let options = ReadOptions {
        source,
        cancel: Some(cancellation.shared_signal()),
        positioned: true,
        ..ReadOptions::default()
    };
    packet_index::check_wanted(options.cancel.as_ref())?;
    let mut decoder = AudioDecoder::open_with(path, AUDIO_RATE, 2, 0..MAX_SEEK_FRAME, &options)?;
    kinewright_media_input::packet_samples::read_only(&mut decoder.input, decoder.stream.index);
    let end = decoder.read_positioned(0..MAX_SEEK_FRAME, &mut [], 0, &mut Position::default())?;
    packet_index::check_wanted(options.cancel.as_ref())?;
    match end {
        BlockEnd::Eof(end) => Ok(end),
        _ => Err(uncertain()),
    }
}

/// Read interleaved 48 kHz frames from a pinned source. Allows a 30 second
/// edit plus 2 s of preroll and 100 ms of postroll. The caller verifies source identity.
pub(crate) fn read_positioned_stereo(
    path: &Path,
    source: Option<&CertifiedSource>,
    frames: Range<u64>,
    cancellation: &ExportCancellation,
) -> Result<PositionedStereo, MediaError> {
    const MAX_WINDOW: u64 = BLOCK + 2 * RATE + RATE / 10;
    let signal = cancellation.shared_signal();
    packet_index::check_wanted(Some(&signal))?;
    if frames.is_empty() || frames.end - frames.start > MAX_WINDOW || frames.end > MAX_SEEK_FRAME {
        return Err(MediaError::Backend("Invalid audio sample range".into()));
    }
    let len = usize::try_from(2 * (frames.end - frames.start)).map_err(backend)?;
    let mut samples = Vec::new();
    samples.try_reserve_exact(len).map_err(backend)?;
    samples.resize(len, 0.0);
    let options = ReadOptions {
        source,
        cancel: Some(signal.clone()),
        ..ReadOptions::default()
    };
    let source_frames =
        Stream::default().read(path, &options, frames.clone(), frames.end, &mut samples)?;
    if let Some(eof) = source_frames {
        if eof <= frames.start {
            return Err(MediaError::Backend(
                "No audio in the requested range".into(),
            ));
        }
        samples.truncate(usize::try_from(2 * (eof - frames.start)).map_err(backend)?);
    }
    packet_index::check_wanted(Some(&signal))?;
    Ok(PositionedStereo {
        samples,
        source_frames,
    })
}

/// Continue within one fixed codec block, including any sound already
/// decoded to check the next timestamp.
#[derive(Default)]
pub(super) struct Stream {
    block: Option<Block>,
}

struct Block {
    decoder: AudioDecoder,
    next: u64,
    state: Position,
}

#[derive(Default)]
struct Position {
    run: Option<Run>,
    previous_end: Option<i64>,
    run_start: i64,
    tail: VecDeque<(i64, ffmpeg::frame::Audio)>,
    ahead: Option<ffmpeg::frame::Audio>,
    cold: Option<Cold>,
}

struct Cold {
    recording: Option<packet_index::Recording>,
    source: Option<CertifiedSource>,
    sent: usize,
    audio_span: Option<(i64, i64)>,
}

impl Cold {
    // Restart the allowance at each audio packet. A long interleaved
    // recording can have many more video packets than a video-only tail.
    fn next_packet(
        &self,
        decoder: &mut AudioDecoder,
    ) -> Result<Option<ffmpeg::Packet>, MediaError> {
        const BUDGET: usize = 8 * 1024 * 1024;
        if self.sent == 0 {
            return decoder.read_packet();
        }
        let mut skipped = 0;
        let mut bytes = 0_usize;
        let mut span = self.audio_span;
        let horizon = self
            .audio_span
            .map(|(start, _)| start.saturating_add(i64::from(AUDIO_RATE) / 10));
        decoder.read_until_audio(|packet, input| {
            skipped += 1;
            bytes = bytes.saturating_add(packet.size());
            // Even uncompressed pictures can arrive between two adjacent
            // audio packets. Follow up to 100 ms of advancing video within
            // the known sound interval. Only audio can clear the window.
            span = span.and_then(|(previous, end)| {
                let stream = input.stream(packet.stream())?;
                let stamp = nearest_sample(packet.dts()?, stream.time_base(), AUDIO_RATE);
                (stream.parameters().medium() == ffmpeg::media::Type::Video
                    && (previous < stamp || (skipped == 1 && previous == stamp))
                    && stamp <= end)
                    .then_some((stamp, end))
            });
            let advancing = span
                .zip(horizon)
                .is_some_and(|((stamp, _), until)| stamp <= until || bytes < 2 * BUDGET);
            skipped >= 128 || (skipped >= 8 && bytes >= BUDGET && !advancing)
        })
    }

    fn check_tail(
        &self,
        decoder: &mut AudioDecoder,
        window: &Window<'_>,
    ) -> Result<bool, MediaError> {
        let recording = self.recording.as_ref().ok_or_else(uncertain)?;
        let index = packet_index::INDEXES.live(&decoder.path, recording, self.source.as_ref());
        packet_index::check_wanted(decoder.cancel.as_ref())?;
        decoder.input.check_reads(&decoder.path)?;
        if index.is_empty() || !recording.unchanged() {
            return Err(uncertain());
        }
        if let Some(first) = index.disputed_from
            && window.at(first, decoder.stream.rate)? < window.range.end
        {
            return Err(uncertain());
        }
        Ok(index.all_packets_read(self.sent))
    }
}

impl Position {
    fn resume(&mut self, window: &mut Window<'_>) -> Result<(), MediaError> {
        while let Some((start, frame)) = self.tail.front() {
            window.copy(frame, *start)?;
            if window.through > window.range.end {
                break;
            }
            self.tail.pop_front();
        }
        Ok(())
    }

    fn retain(&mut self, start: i64, frame: ffmpeg::frame::Audio) -> bool {
        // Several short packets can fit inside the allowed timestamp jitter.
        let bytes = |audio: &ffmpeg::frame::Audio| audio.data(0).len() as u64 * 2;
        let held = self.tail.iter().map(|(_, audio)| bytes(audio)).sum::<u64>();
        if held + bytes(&frame) > MAX_TAIL_BYTES {
            return false;
        }
        self.tail.push_back((start, frame));
        true
    }
}

enum BlockEnd {
    Filled,
    Reopen,
    Eof(u64),
    RetryAt(u64),
}

impl Stream {
    /// A complete index covers the final guard up front. A cold reader
    /// checks each requested range, including its guards, before returning.
    pub(super) fn read(
        &mut self,
        path: &Path,
        input: &ReadOptions<'_>,
        frames: Range<u64>,
        until: u64,
        output: &mut [f32],
    ) -> Result<Option<u64>, MediaError> {
        if frames.end > until || until > MAX_SEEK_FRAME {
            return Err(uncertain());
        }
        let mut start = frames.start;
        while start < frames.end {
            let origin = start / BLOCK * BLOCK;
            let limit = until.min(origin + BLOCK);
            let end = frames.end.min(limit);
            let options = ReadOptions {
                source: input.source,
                cancel: input.cancel.clone(),
                run_origin: Some(origin),
                positioned: true,
                live: input.live,
                processing_budget: input.processing_budget,
            };
            let offset = |at| usize::try_from(2 * (at - frames.start)).expect("bounded read");
            let part = &mut output[offset(start)..offset(end)];
            if let Some(eof) = self.read_block(path, start..end, limit, part, options)? {
                if eof < start {
                    return Err(uncertain());
                }
                return Ok(Some(eof));
            }
            start = end;
        }
        Ok(None)
    }

    fn read_block(
        &mut self,
        path: &Path,
        range: Range<u64>,
        limit: u64,
        output: &mut [f32],
        mut options: ReadOptions<'_>,
    ) -> Result<Option<u64>, MediaError> {
        let mut from = range.start;
        let mut origin = None;
        loop {
            let mut block = if let Some(block) = self.block.take().filter(|b| b.next == from) {
                block
            } else {
                let mut decoder =
                    AudioDecoder::open_with(path, AUDIO_RATE, 2, from..limit, &options)?;
                let mut state = Position::default();
                if options.live.is_some()
                    && let Begun::Uncounted(recording) = &mut decoder.begun
                {
                    // Discarding video inside FFmpeg can hide the whole tail in one read.
                    state.cold = Some(Cold {
                        recording: recording.take(),
                        source: options.source.cloned(),
                        sent: 0,
                        audio_span: None,
                    });
                } else {
                    kinewright_media_input::packet_samples::read_only(
                        &mut decoder.input,
                        decoder.stream.index,
                    );
                }
                Block {
                    decoder,
                    next: from,
                    state,
                }
            };
            let target = *origin.get_or_insert(block.decoder.target_sample);
            match block
                .decoder
                .read_positioned(range.clone(), output, target, &mut block.state)?
            {
                BlockEnd::Filled => {
                    if range.end < limit {
                        block.next = range.end;
                        self.block = Some(block);
                    }
                    return Ok(None);
                }
                BlockEnd::Reopen => return Ok(None),
                BlockEnd::Eof(end) => return Ok(Some(end)),
                // A disputed landing must never turn a late edit into
                // a synchronous decode of the entire recording.
                BlockEnd::RetryAt(earlier)
                    if earlier < from && target.saturating_sub(earlier) <= BLOCK =>
                {
                    output.fill(0.0);
                    from = earlier;
                    options.run_origin = Some(earlier);
                }
                BlockEnd::RetryAt(_) => return Err(uncertain()),
            }
        }
    }
}

impl AudioDecoder {
    fn read_positioned(
        &mut self,
        range: Range<u64>,
        output: &mut [f32],
        target: u64,
        state: &mut Position,
    ) -> Result<BlockEnd, MediaError> {
        let offset = self.edit_offset.expect("positioned read");
        let mut window = Window::new(range, output, offset, state)?;
        // A backward seek can land on picture in the gap. The packet index
        // can still place the first sound beyond the requested start.
        let unindexed_seek = matches!(self.begun, Begun::Sought(None));
        self.input.check_reads(&self.path)?;
        state.resume(&mut window)?;
        let mut filled = BlockEnd::Filled;
        while let Some((decoded, stamp)) = self.next_edit_frame(state, &mut window)? {
            let size = i64::try_from(decoded.samples()).map_err(backend)?;
            // The index has already followed drift from the first packet.
            // Use every resulting position so a seek never resets that prediction.
            let end = if let Begun::Sought(Some(cursor)) = &self.begun {
                cursor.end().ok_or_else(uncertain)?
            } else {
                let clock = state.run.get_or_insert_with(|| {
                    let start = if unindexed_seek { stamp } else { stamp.max(0) };
                    Run::starting_at(start, self.stream)
                });
                clock.advance(state.previous_end.map(|_| stamp), size)?
            };
            let first = end.checked_sub(size).ok_or_else(uncertain)?;
            if state.previous_end != Some(first) {
                if state
                    .previous_end
                    .is_some_and(|previous| first < previous || first != stamp)
                {
                    // The packet lengths disagree with the decoded frames.
                    return Ok(BlockEnd::RetryAt(0));
                }
                self.finish_run(&mut window)?;
                window.run_start = window.at(first, decoded.rate())?;
                if state.previous_end.is_none()
                    && first > stamp
                    && matches!(self.begun, Begun::Sought(Some(_)))
                {
                    // A slow timestamp clock can consume all the preroll.
                    // Correct once against the fixed decoder origin.
                    let base = ffmpeg::Rational(1, i32::try_from(decoded.rate()).map_err(backend)?);
                    let delay = nearest_sample(first.saturating_sub(stamp), base, AUDIO_RATE);
                    if self.target_sample == target
                        && delay.unsigned_abs() > super::preroll_samples(AUDIO_RATE) / 2
                    {
                        return Ok(BlockEnd::RetryAt(target.saturating_sub_signed(delay)));
                    }
                    if window.run_start > i64::try_from(target).map_err(backend)? {
                        return Ok(BlockEnd::RetryAt(0));
                    }
                }
                if self.resampler.is_none()
                    && unindexed_seek
                    && window.run_start > window.range.start
                {
                    return Err(uncertain());
                }
                // A future packet proves silence. Keep it for the next
                // chunk so a long gap does not restart the codec repeatedly.
                if window.through > window.range.end
                    || (window.run_start >= window.range.end
                        && window.range.end == self.end_sample.cast_signed())
                {
                    return Ok(BlockEnd::Reopen);
                }
                self.start_resampler(&decoded)?;
                self.clock = Some(self.aligned_clock(&decoded, first)?);
            }
            state.previous_end = Some(end);
            let converted = self.resample(&decoded)?;
            let start = window.write(&converted, self.clock.as_mut().expect("started run"))?;
            state.run_start = window.run_start;
            if window.through > window.range.end
                && window.range.end < self.end_sample.cast_signed()
                && converted.samples() > 0
                && !state.retain(start, converted)
            {
                // An oversized tail can be decoded again, but must still
                // pass the same timestamp check before this read returns.
                filled = BlockEnd::Reopen;
            }
        }
        if window.through >= window.range.end {
            return Ok(filled);
        }
        self.finish_run(&mut window)?;
        Ok(if window.through > window.range.end {
            BlockEnd::Reopen
        } else {
            BlockEnd::Eof(u64::try_from(window.through).unwrap_or(0))
        })
    }

    fn next_edit_frame(
        &mut self,
        state: &mut Position,
        window: &mut Window<'_>,
    ) -> Result<Option<(ffmpeg::frame::Audio, i64)>, MediaError> {
        let ready = window.through >= window.range.end;
        if ready && !matches!(self.begun, Begun::Uncounted(_)) {
            return Ok(None);
        }
        let decoded = loop {
            packet_index::check_wanted(self.cancel.as_ref())?;
            self.input.check_reads(&self.path)?;
            if let Some(frame) = state.ahead.take() {
                break frame;
            }
            if let Some(frame) = self.receive_decoded()? {
                break frame;
            }
            if self.eof_sent {
                return Ok(None);
            }
            if ready {
                window.lookahead_left =
                    window.lookahead_left.checked_sub(1).ok_or_else(uncertain)?;
            }
            let Some(cold) = state.cold.as_mut() else {
                self.send_next_packet()?;
                continue;
            };
            let mut packet = cold.next_packet(self)?;
            if packet
                .as_ref()
                .is_some_and(|p| p.stream() != self.stream.index)
            {
                // The complete index can clear a filled window. Only the
                // last audio packet lets us drain a codec or its filter.
                packet = if cold.check_tail(self, window)? {
                    None
                } else if ready {
                    return Ok(None);
                } else {
                    self.read_packet()?
                };
            }
            if let Some(audio) = &packet {
                cold.sent += 1;
                cold.audio_span = audio.dts().and_then(|start| {
                    let end = start.checked_add(audio.duration())?;
                    let at = |ts| nearest_sample(ts, self.stream.time_base, AUDIO_RATE);
                    Some((at(start), at(end)))
                });
            }
            self.send_audio_packet(packet)?;
        };
        let stamp = self.edit_timestamp(&decoded)?;
        // A stamp can dispute the preceding sound. Follow the clock
        // through any jitter until a stamp clears this window.
        if ready {
            let first = stamp.min(state.previous_end.ok_or_else(uncertain)?);
            if window.at(first, self.stream.rate)? >= window.range.end {
                state.ahead = Some(decoded);
                return Ok(None);
            }
        }
        Ok(Some((decoded, stamp)))
    }

    fn edit_timestamp(&self, decoded: &ffmpeg::frame::Audio) -> Result<i64, MediaError> {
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
        Ok(stamp)
    }

    fn finish_run(&mut self, window: &mut Window<'_>) -> Result<(), MediaError> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(());
        };
        while let Some(delay) = resampler.delay() {
            packet_index::check_wanted(self.cancel.as_ref())?;
            let format = *resampler.output();
            let capacity = usize::try_from(delay.output).map_err(backend)? + 1;
            let mut tail =
                ffmpeg::frame::Audio::new(format.format, capacity, format.channel_layout);
            resampler.flush(&mut tail).map_err(backend)?;
            if tail.samples() == 0 {
                break;
            }
            window.write(&tail, self.clock.as_mut().expect("started run"))?;
        }
        Ok(())
    }
}

/// Native samples advance by the decoded count. Only the prediction of
/// the next timestamp tracks drift, so the filter stays continuous.
pub(super) struct Run {
    next: i64,
    predicted: i64,
    jitter: u64,
}

impl Run {
    pub(super) fn starting_at(first: i64, stream: IndexedStream) -> Self {
        // WebM recordings can stamp several seconds of packets 20 ms late.
        // Allow that plus one tick of rounding, even after remuxing to MP4.
        let rate = i64::from(stream.rate);
        let tick = nearest_sample(1, stream.time_base, stream.rate);
        let jitter = (rate / 50)
            .saturating_add(tick.max(rate / 1_000))
            .unsigned_abs();
        Self {
            next: first,
            predicted: first,
            jitter,
        }
    }

    pub(super) const fn next_sample(&self) -> i64 {
        self.next
    }

    /// Native end of the packet. The first decoded frame places the
    /// packets that precede it, so their timestamps are ignored.
    pub(super) fn advance(&mut self, stamp: Option<i64>, size: i64) -> Result<i64, MediaError> {
        let stamp = stamp.unwrap_or(self.predicted);
        let error = stamp.checked_sub(self.predicted).ok_or_else(uncertain)?;
        if error.unsigned_abs() > self.jitter {
            if error < 0 || stamp <= self.next {
                return Err(uncertain());
            }
            self.next = stamp;
            self.predicted = stamp;
        } else {
            let step = size / 1_000 + 1;
            self.predicted = self
                .predicted
                .checked_add(error.clamp(-step, step))
                .ok_or_else(uncertain)?;
        }
        self.predicted = self.predicted.checked_add(size).ok_or_else(uncertain)?;
        self.next = self.next.checked_add(size).ok_or_else(uncertain)?;
        Ok(self.next)
    }
}

struct Window<'a> {
    range: Range<i64>,
    output: &'a mut [[f32; 2]],
    run_start: i64,
    through: i64,
    offset: i64,
    lookahead_left: usize,
}

impl<'a> Window<'a> {
    fn new(
        range: Range<u64>,
        output: &'a mut [f32],
        offset: i64,
        state: &Position,
    ) -> Result<Self, MediaError> {
        let range = i64::try_from(range.start).map_err(backend)?
            ..i64::try_from(range.end).map_err(backend)?;
        Ok(Self {
            // An exact packet boundary may also be the physical end. A
            // resumed decoder can report EOF without yielding another frame.
            through: if state.previous_end.is_some() {
                range.start
            } else {
                0
            },
            range,
            output: output.as_chunks_mut::<2>().0,
            run_start: state.run_start,
            offset,
            lookahead_left: packet_index::MAX_SILENT_PACKETS,
        })
    }

    fn at(&self, native: i64, rate: u32) -> Result<i64, MediaError> {
        let base = ffmpeg::Rational(1, i32::try_from(rate).map_err(backend)?);
        nearest_sample(native, base, AUDIO_RATE)
            .checked_add(self.offset)
            .ok_or_else(uncertain)
    }

    fn write(
        &mut self,
        frame: &ffmpeg::frame::Audio,
        clock: &mut SampleClock,
    ) -> Result<i64, MediaError> {
        let start = clock
            .place(None, frame.samples())
            .checked_add(self.offset)
            .ok_or_else(uncertain)?;
        self.copy(frame, start)?;
        Ok(start)
    }

    fn copy(&mut self, frame: &ffmpeg::frame::Audio, start: i64) -> Result<(), MediaError> {
        let end = start
            .checked_add(i64::try_from(frame.samples()).map_err(backend)?)
            .ok_or_else(uncertain)?;
        // Silence used to prime the resampler belongs before this run.
        let first = start.max(self.run_start).max(self.range.start);
        let last = end.min(self.range.end);
        if !self.output.is_empty() && first < last {
            let skip = usize::try_from(first - start).map_err(backend)?;
            let count = usize::try_from(last - first).map_err(backend)?;
            let at = usize::try_from(first - self.range.start).map_err(backend)?;
            let left = frame.plane::<f32>(0);
            let right = frame.plane::<f32>(1);
            for (i, pair) in self.output[at..at + count].iter_mut().enumerate() {
                *pair = [left[skip + i], right[skip + i]];
            }
        }
        self.through = end;
        Ok(())
    }
}
