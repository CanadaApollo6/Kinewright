//! How many samples each coded audio packet decodes to, without decoding it.
use ffmpeg_next::{self as ffmpeg, ffi};
use std::ptr;

/// Reads packet lengths of one audio stream. Feed it every packet in order:
/// the length of a Vorbis packet also depends on the packet before it.
pub struct PacketSamples {
    parameters: ffmpeg::codec::Parameters,
    context: ffmpeg::codec::context::Context,
    /// Null for codecs whose packets all decode to the same length.
    parser: *mut ffi::AVCodecParserContext,
}

impl PacketSamples {
    /// # Errors
    /// Returns `FFmpeg`'s error when it refuses the stream's codec parameters.
    pub fn new(parameters: ffmpeg::codec::Parameters) -> Result<Self, ffmpeg::Error> {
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

    /// The samples per channel this packet holds, before any codec delay or
    /// padding is trimmed. `None` when only a decoder can tell.
    pub fn of(&mut self, packet: &ffmpeg::Packet) -> Option<u32> {
        let data = packet.data()?;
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

impl Drop for PacketSamples {
    fn drop(&mut self) {
        // SAFETY: the parser came from `av_parser_init`, and closing null is a no-op.
        unsafe { ffi::av_parser_close(self.parser) };
    }
}
