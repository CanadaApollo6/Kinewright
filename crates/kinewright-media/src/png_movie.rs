use std::{fs::File, io::Seek};

use ffmpeg_next::{self as ffmpeg, format::Pixel};
use kinewright_core::{MediaError, Rational};
use rustix::fs::{OFlags, fcntl_getfl};

use crate::{decode::backend, locator::DenyLocatorOpens, owned_io::MAX_DECODER_DIMENSION};

const MAX_PNG_BYTES: usize = 288 * 1024 * 1024;

/// Copy a sequence of verified sRGB PNGs into a single video track in a MOV.
///
/// Supply a fresh, seekable file. The caller must bound and validate each PNG
/// before returning it for its zero-based index. Use noninterlaced 16-bit RGB
/// or straight RGBA consistently throughout the sequence.
///
/// # Errors
///
/// Returns the reader's error, [`MediaError::Cancelled`] on cancellation, or
/// [`MediaError::Backend`] for invalid parameters, incompatible frames or a
/// failed write. Discard the output on any error.
pub fn mux_png_movie(
    mut output: File,
    size: (u32, u32),
    fps: Rational,
    count: u32,
    mut read_png: impl FnMut(u32) -> Result<Vec<u8>, MediaError>,
    cancelled: impl Fn() -> bool,
) -> Result<(), MediaError> {
    let _deny = DenyLocatorOpens::enter();
    let check = || {
        if cancelled() {
            Err(MediaError::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;
    let fps = Rational::new(fps.numerator(), fps.denominator()).map_err(backend)?;
    let (num, den) = (fps.numerator(), fps.denominator());
    if !(1..=MAX_DECODER_DIMENSION).contains(&size.0)
        || !(1..=MAX_DECODER_DIMENSION).contains(&size.1)
        || u64::from(size.0) * u64::from(size.1) > 33_554_432
        || !(1..=100_000).contains(&count)
        || num > 1_000_000
        || den > 100_000
        || num < den
        || u64::from(num) > 240 * u64::from(den)
    {
        return Err(backend("Invalid PNG movie size, frame count or rate."));
    }
    let metadata = output.metadata().map_err(backend)?;
    let flags = fcntl_getfl(&output).map_err(backend)?;
    if !metadata.is_file()
        || metadata.len() != 0
        || flags.contains(OFlags::APPEND)
        || !matches!(flags & OFlags::RWMODE, OFlags::WRONLY | OFlags::RDWR)
        || output.stream_position().map_err(backend)? != 0
    {
        return Err(backend("A PNG movie needs a fresh seekable output file."));
    }

    crate::initialize_ffmpeg()?;
    let io = ffmpeg::format::context::StreamIo::from_write_seek(output).map_err(backend)?;
    let mut movie = ffmpeg::format::output_to_stream(io, None, Some("mov")).map_err(backend)?;
    let mut format = None;
    for index in 0..count {
        check()?;
        let bytes = read_png(index)?;
        check()?;
        let pixel = png_format(&bytes, size)?;
        if let Some(expected) = format {
            if pixel != expected {
                return Err(backend("PNG color type changed during the render."));
            }
        } else {
            write_header(&mut movie, size, pixel, fps)?;
            format = Some(pixel);
        }

        let mut packet = ffmpeg::Packet::new(bytes.len());
        packet
            .data_mut()
            .ok_or_else(|| backend("Could not allocate a PNG packet."))?
            .copy_from_slice(&bytes);
        drop(bytes);
        let pts = i64::from(index) * i64::from(den);
        packet.set_stream(0);
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration(i64::from(den));
        packet.set_flags(ffmpeg::packet::Flags::KEY);
        check()?;
        packet.write(&mut movie).map_err(backend)?;
    }
    check()?;
    movie.write_trailer().map_err(backend)?;
    check()
}

fn png_format(bytes: &[u8], (width, height): (u32, u32)) -> Result<Pixel, MediaError> {
    if !(33..=MAX_PNG_BYTES).contains(&bytes.len())
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        || bytes[16..20] != width.to_be_bytes()
        || bytes[20..24] != height.to_be_bytes()
        || bytes[24] != 16
        || bytes[26..29] != [0, 0, 0]
        || !bytes.ends_with(b"\0\0\0\0IEND\xae\x42\x60\x82")
    {
        return Err(backend("Invalid PNG movie frame."));
    }
    match bytes[25] {
        2 => Ok(Pixel::RGB48BE),
        6 => Ok(Pixel::RGBA64BE),
        _ => Err(backend("PNG movie frames must be RGB or RGBA.")),
    }
}

fn write_header(
    movie: &mut ffmpeg::format::context::Output,
    (width, height): (u32, u32),
    pixel: Pixel,
    fps: Rational,
) -> Result<(), MediaError> {
    // Only use the unopened video context for its stream parameter setters.
    let mut parameters = ffmpeg::codec::Parameters::new();
    parameters.set_medium(ffmpeg::media::Type::Video);
    parameters.set_id(ffmpeg::codec::Id::PNG);
    let mut video = ffmpeg::codec::Context::from_parameters(parameters)
        .and_then(|context| context.encoder().video())
        .map_err(backend)?;
    video.set_width(width);
    video.set_height(height);
    video.set_format(pixel);
    video.set_colorspace(ffmpeg::color::Space::RGB);
    video.set_color_range(ffmpeg::color::Range::JPEG);
    video.set_color_primaries(ffmpeg::color::Primaries::BT709);
    video.set_color_transfer_characteristic(ffmpeg::color::TransferCharacteristic::IEC61966_2_1);

    // Both MOV clocks need an integer number of ticks per frame, including
    // the last sample. The default movie clock rounds to milliseconds.
    let num = i32::try_from(fps.numerator()).map_err(backend)?;
    let den = i32::try_from(fps.denominator()).map_err(backend)?;
    let mut stream = movie.add_stream_with(&video).map_err(backend)?;
    stream.set_time_base((1, num));
    stream.set_avg_frame_rate((num, den));
    let mut options = ffmpeg::Dictionary::new();
    let timescale = num.to_string();
    options.set("movie_timescale", &timescale);
    options.set("video_track_timescale", &timescale);
    if movie
        .write_header_with(options)
        .map_err(backend)?
        .iter()
        .next()
        .is_some()
    {
        return Err(backend("MOV writer rejected the frame clock."));
    }
    Ok(())
}
