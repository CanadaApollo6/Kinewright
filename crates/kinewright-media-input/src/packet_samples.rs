//! How many samples each coded audio packet decodes to, without decoding it.
use ffmpeg_next::{self as ffmpeg, ffi};
use std::ptr;

/// Reads packet lengths of one audio stream. Feed it every packet in order:
/// the length of a Vorbis packet also depends on the packet before it.
pub struct PacketSamples {
    /// A copy. The stream's own parameters belong to the input, which may
    /// change them while it reads and may close first.
    parameters: ffmpeg::codec::Parameters,
    context: ffmpeg::codec::context::Context,
    /// Null for codecs whose packets all decode to the same length.
    parser: *mut ffi::AVCodecParserContext,
}

// SAFETY: the parser is reached only through this value and is not tied to
// the thread that made it. The other fields are `Send` themselves.
unsafe impl Send for PacketSamples {}

impl PacketSamples {
    /// # Errors
    /// Returns `FFmpeg`'s error when it refuses the stream's codec parameters.
    pub fn new(parameters: &ffmpeg::codec::Parameters) -> Result<Self, ffmpeg::Error> {
        let parameters = parameters.clone();
        let context = ffmpeg::codec::context::Context::from_parameters(parameters.clone())?;
        // SAFETY: the codec id is plain data. A null result means no parser.
        let parser = unsafe { ffi::av_parser_init(parameters.id().into()) };
        if !parser.is_null() {
            // SAFETY: `parser` was just allocated and nothing else refers to it.
            unsafe { (*parser).flags |= ffi::PARSER_FLAG_COMPLETE_FRAMES };
        }
        Ok(Self {
            parameters,
            context,
            parser,
        })
    }

    /// The samples per channel this packet holds once the padding it marks at
    /// its end is dropped, but before any codec delay is trimmed. `None` when
    /// only a decoder can tell.
    pub fn of(&mut self, packet: &ffmpeg::Packet) -> Option<u32> {
        // The parser takes an empty packet as the end of the stream.
        let data = packet.data().filter(|data| !data.is_empty())?;
        Some(self.coded(data)?.saturating_sub(padding(packet)))
    }

    fn coded(&mut self, data: &[u8]) -> Option<u32> {
        let size = i32::try_from(data.len()).ok()?;
        // SAFETY: the parameters are live, and FFmpeg only reads them.
        let fixed =
            unsafe { ffi::av_get_audio_frame_duration2(self.parameters.as_mut_ptr(), size) };
        if let Ok(fixed @ 1..) = u32::try_from(fixed) {
            return Some(fixed);
        }
        if self.parser.is_null() {
            return None;
        }
        let mut output = ptr::null_mut();
        let mut output_size = 0;
        // SAFETY: the parser and context are live and exclusively borrowed.
        // `data` is an FFmpeg packet, so it carries the input padding the
        // parser may read. The output points into `data` and is not kept.
        unsafe {
            (*self.parser).duration = 0;
            ffi::av_parser_parse2(
                self.parser,
                self.context.as_mut_ptr(),
                &raw mut output,
                &raw mut output_size,
                data.as_ptr(),
                size,
                ffi::AV_NOPTS_VALUE,
                ffi::AV_NOPTS_VALUE,
                -1,
            );
            u32::try_from((*self.parser).duration)
                .ok()
                .filter(|samples| *samples > 0)
        }
    }
}

/// The samples a packet's side data tells the decoder to drop from its end.
fn padding(packet: &ffmpeg::Packet) -> u32 {
    packet
        .side_data()
        .find(|side| side.kind() == ffmpeg::codec::packet::side_data::Type::SkipSamples)
        .and_then(|side| side.data().get(4..8)?.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

/// Keep a decoder that is about to open from skipping the codec's delay. That
/// belongs to the first packets of the file, which say so themselves, and a
/// read that starts later would lose as much sound from its own first packets.
pub fn keep_first_samples(context: &mut ffmpeg::codec::context::Context) {
    // SAFETY: both are plain numbers in a live context that is not open yet.
    unsafe {
        (*context.as_mut_ptr()).delay = 0;
        (*context.as_mut_ptr()).initial_padding = 0;
    }
}

/// Whether a stream's own list of packets, read with the file's header, has
/// them further apart or closer together than the sound they hold.
#[must_use]
pub fn stamps_stray(stream: &ffmpeg::Stream<'_>) -> bool {
    // SAFETY: the stream and its parameters are live and only read here.
    let (stream, parameters) = unsafe {
        let stream = stream.as_ptr().cast_mut();
        (stream, &*(*stream).codecpar)
    };
    // SAFETY: FFmpeg checks the range of `at`, and the entry is copied before
    // the demuxer can move it.
    let stamp = |at| unsafe {
        ffi::avformat_index_get_entry(stream, at)
            .as_ref()
            .map(|entry| i128::from(entry.timestamp))
    };
    // SAFETY: the stream is live.
    let (packets, base) = unsafe {
        let packets = ffi::avformat_index_get_entries_count(stream);
        (packets, (*stream).time_base)
    };
    let (Some(first), Some(second)) = (stamp(0), stamp(1)) else {
        return false;
    };
    let ticks = i128::from(base.den);
    let rate = i128::from(base.num) * i128::from(parameters.sample_rate);
    // A packet of unknown length is taken to be as long as the first.
    let length = match i128::from(parameters.frame_size) {
        0 => (second - first) * rate,
        samples => samples * ticks,
    };
    (1..packets)
        .filter_map(|at| Some((i128::from(at), stamp(at)? - first)))
        .any(|(at, ticks_in)| ticks_in * rate != at * length)
}

/// Leave the other streams' packets out of what `input` reads. A container
/// that lists its packets then never reads them from the disk.
pub fn read_only(input: &mut ffmpeg::format::context::Input, stream: usize) {
    // SAFETY: the context holds `nb_streams` live streams, and `discard` is a
    // plain setting that callers may change between reads.
    unsafe {
        let context = &*input.as_mut_ptr();
        for at in (0..context.nb_streams as usize).filter(|at| *at != stream) {
            (**context.streams.add(at)).discard = ffi::AVDiscard::AVDISCARD_ALL;
        }
    }
}

/// The error that reading the file itself ended in, if it did. A demuxer may
/// hide it and report damage or the end of the file.
#[must_use]
pub fn io_error(input: &ffmpeg::format::context::Input) -> Option<ffmpeg::Error> {
    // SAFETY: the format context is live, and FFmpeg is idle during the borrow.
    let error = unsafe { (*input.as_ptr()).pb.as_ref()?.error };
    (error < 0 && error != ffi::AVERROR_EOF).then(|| ffmpeg::Error::from(error))
}

impl Drop for PacketSamples {
    fn drop(&mut self) {
        // SAFETY: the parser came from `av_parser_init`, and closing null is a no-op.
        unsafe { ffi::av_parser_close(self.parser) };
    }
}
