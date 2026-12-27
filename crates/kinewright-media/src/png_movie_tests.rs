use std::{
    cell::Cell,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};

use ffmpeg_next as ffmpeg;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use kinewright_core::{
    AssetId, BlendMode, ColorBitDepth, ColorMatrix, ColorPrimaries, ColorRange,
    ColorSourceProfileAssumption, ColorTransfer, MediaError, MediaKind, Rational, TimeCode, Track,
    TrackId, TrackKind,
};
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};

use crate::{
    cache::FrameCache,
    cc1_fixtures::simple_document,
    decode::{VideoDecoder, probe_path},
    frame::WorkingFrame,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::solid,
    mo3_fixtures::working,
    mux_png_movie,
    render::FrameRenderer,
    test_support::TempDirectory,
};

const SIZE: (u32, u32) = (15, 9);
const COUNT: u32 = 4;

fn sample(index: u32, x: u32) -> [u16; 4] {
    let alpha = [0, 24_543, 65_535][((x + index) % 3) as usize];
    [
        32_841,
        14_737 + 3_000 * u16::try_from(index).unwrap(),
        45_013,
        alpha,
    ]
}

fn png(index: u32, alpha: bool) -> Vec<u8> {
    let (width, height) = SIZE;
    let (color, channels) = if alpha {
        (ExtendedColorType::Rgba16, 4)
    } else {
        (ExtendedColorType::Rgb16, 3)
    };
    let row: Vec<_> = (0..width)
        .flat_map(|x| sample(index, x).into_iter().take(channels))
        .collect();
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            bytemuck::cast_slice(&row.repeat(height as usize)),
            width,
            height,
            color,
        )
        .unwrap();
    if alpha {
        // PNG sRGB chunk (perceptual intent), immediately after IHDR.
        bytes.splice(33..33, *b"\0\0\0\x01sRGB\0\xae\xce\x1c\xe9");
    }
    bytes
}

fn straight_linear(index: u32, x: u32) -> [f32; 4] {
    let [r, g, b, alpha] = sample(index, x);
    let [r, g, b] = [r, g, b].map(|code| ((f32::from(code) / 65_535.0 + 0.055) / 1.055).powf(2.4));
    [r, g, b, f32::from(alpha) / 65_535.0]
}

fn check_pixel(pixel: [f32; 4], expected: [f32; 4], index: u32, x: u32) {
    assert!(
        pixel
            .into_iter()
            .zip(expected)
            .all(|(v, e)| (v - e).abs() < 0.001),
        "frame {index}, x={x}: {pixel:?} vs {expected:?}"
    );
}

fn check_seek(decoder: &mut VideoDecoder, index: u32) {
    let mut cache = FrameCache::<WorkingFrame>::new(2);
    let at = TimeCode(i64::from(index));
    decoder.decode_window(at, at, &mut cache).unwrap();
    let frame = cache.frame_at_or_before(at).unwrap();
    for x in 0..SIZE.0 {
        let pixel = frame.pixels.as_chunks::<4>().0[x as usize].map(half::f16::to_f32);
        check_pixel(pixel, straight_linear(index, x), index, x);
    }
}

#[test]
fn moving_png_alpha_survives_probe_seek_and_working_composite() {
    let dir = TempDirectory::new("bl1-alpha");
    let path = dir.path("render.mov");
    mux_png_movie(
        File::create_new(&path).unwrap(),
        SIZE,
        Rational::new(30_000, 1_001).unwrap(),
        COUNT,
        |index| Ok(png(index, true)),
        || false,
    )
    .unwrap();
    let asset = probe_path(&path, AssetId(1)).unwrap();
    assert_eq!(asset.kind, MediaKind::Video);
    assert_eq!(asset.resolution, Some(SIZE));
    assert_eq!(asset.fps, Rational::new(30_000, 1_001).unwrap());
    assert_eq!(asset.duration, TimeCode(i64::from(COUNT)));
    let color = &asset.color_description;
    assert_eq!(color.bit_depth, ColorBitDepth::Sixteen);
    assert_eq!(color.primaries, ColorPrimaries::Bt709);
    assert_eq!(color.transfer, ColorTransfer::Srgb);
    assert_eq!(color.matrix, ColorMatrix::Rgb);
    assert_eq!(color.range, ColorRange::Full);

    let mut decoder = VideoDecoder::open_scaled_managed(
        &path,
        asset.fps,
        None,
        color,
        Some(ColorSourceProfileAssumption::D65),
    )
    .unwrap();
    for index in [3, 0, 2, 1] {
        check_seek(&mut decoder, index);
    }

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut doc = simple_document(asset, SIZE);
    let mut blue = solid(2, [0, 0, 255], BlendMode::Normal, vec![]);
    blue.source_range.end = doc.duration;
    doc.tracks.insert(
        0,
        Track {
            id: TrackId(2),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![blue],
        },
    );
    doc.validate().unwrap();
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    for index in [0, 1, 3, 2, 0] {
        let actual = working(&mut renderer, &doc, i64::from(index));
        assert_eq!((actual.width, actual.height), SIZE);
        for x in 0..SIZE.0 {
            let [r, g, b, alpha] = straight_linear(index, x);
            let expected = [r * alpha, g * alpha, b * alpha + (1.0 - alpha), 1.0];
            let pixel = actual.pixels.as_chunks::<4>().0[x as usize];
            check_pixel(pixel, expected, index, x);
        }
    }
}

fn output_file() -> File {
    File::from(memfd_create("png-movie", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap())
}

fn check_native_frame(frame: &ffmpeg::frame::Video, index: u32, alpha: bool) {
    let (format, channels) = if alpha {
        (ffmpeg::format::Pixel::RGBA64BE, 4)
    } else {
        (ffmpeg::format::Pixel::RGB48BE, 3)
    };
    assert_eq!((frame.width(), frame.height()), SIZE);
    assert_eq!(frame.format(), format);
    let expected: Vec<_> = (0..SIZE.0)
        .flat_map(|x| sample(index, x).into_iter().take(channels))
        .flat_map(u16::to_be_bytes)
        .collect();
    for y in 0..SIZE.1 as usize {
        let start = y * frame.stride(0);
        assert_eq!(&frame.data(0)[start..start + expected.len()], expected);
    }
}

#[test]
fn png_packets_pixels_and_both_mov_clocks_are_exact() {
    for (num, den, count, alpha) in [
        (24_000, 1001, 1, true),
        (30_000, 1001, COUNT, true),
        (24, 1, 1, false),
        (1, 1, 2, false),
        (240, 1, 3, true),
        (999_999, 100_000, 3, false),
    ] {
        let fps = Rational::new(num, den).unwrap();
        let mut file = output_file();
        let frames: Vec<_> = (0..count).map(|index| png(index, alpha)).collect();
        let mut indices = vec![];
        mux_png_movie(
            file.try_clone().unwrap(),
            SIZE,
            fps,
            count,
            |index| {
                indices.push(index);
                Ok(frames[index as usize].clone())
            },
            || false,
        )
        .unwrap();
        assert_eq!(indices, (0..count).collect::<Vec<_>>());

        let mut movie = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut movie).unwrap();
        let colr = b"colrnclc\0\x01\0\x0d\0\0";
        assert!(movie.windows(colr.len()).any(|bytes| bytes == colr));
        for tag in [b"mvhd", b"mdhd"] {
            let at = movie.windows(4).position(|bytes| bytes == tag).unwrap();
            assert_eq!(movie[at + 4], 0);
            assert_eq!(movie[at + 16..at + 20], num.to_be_bytes());
            assert_eq!(movie[at + 20..at + 24], (den * count).to_be_bytes());
        }

        file.rewind().unwrap();
        let io = ffmpeg::format::context::StreamIo::from_read_seek(file).unwrap();
        let mut input = ffmpeg::format::input_from_stream(io, None, None).unwrap();
        assert_eq!(input.nb_streams(), 1);
        let stream = input.stream(0).unwrap();
        assert_eq!(stream.parameters().id(), ffmpeg::codec::Id::PNG);
        assert_eq!(stream.start_time(), 0);
        assert_eq!(stream.frames(), i64::from(count));
        assert_eq!(
            stream.time_base(),
            ffmpeg::Rational(1, i32::try_from(num).unwrap())
        );
        assert_eq!(
            stream.avg_frame_rate(),
            ffmpeg::Rational(i32::try_from(num).unwrap(), i32::try_from(den).unwrap())
        );
        assert_eq!(stream.duration(), i64::from(count * den));
        let mut context = ffmpeg::codec::Context::from_parameters(stream.parameters()).unwrap();
        context.set_threading(ffmpeg::codec::threading::Config::count(1));
        let mut decoder = context.decoder().video().unwrap();
        assert_eq!(decoder.color_space(), ffmpeg::color::Space::RGB);
        assert_eq!(decoder.color_range(), ffmpeg::color::Range::JPEG);
        assert_eq!(decoder.color_primaries(), ffmpeg::color::Primaries::BT709);
        assert_eq!(
            decoder.color_transfer_characteristic(),
            ffmpeg::color::TransferCharacteristic::IEC61966_2_1
        );
        for i in 0..count {
            let mut packet = ffmpeg::Packet::empty();
            packet.read(&mut input).unwrap();
            assert!(packet.is_key());
            assert_eq!(packet.pts(), Some(i64::from(i * den)));
            assert_eq!(packet.dts(), packet.pts());
            assert_eq!(packet.duration(), i64::from(den));
            assert_eq!(packet.data().unwrap(), frames[i as usize]);
            decoder.send_packet(&packet).unwrap();
            let mut frame = ffmpeg::frame::Video::empty();
            decoder.receive_frame(&mut frame).unwrap();
            check_native_frame(&frame, i, alpha);
        }
        assert_eq!(
            ffmpeg::Packet::empty().read(&mut input),
            Err(ffmpeg::Error::Eof)
        );
    }
}

#[test]
fn single_png_movie_probes_as_a_still() {
    let dir = TempDirectory::new("bl1-still");
    let path = dir.path("still.mov");
    mux_png_movie(
        File::create_new(&path).unwrap(),
        SIZE,
        Rational::new(24_000, 1001).unwrap(),
        1,
        |i| Ok(png(i, false)),
        || false,
    )
    .unwrap();
    let asset = probe_path(&path, AssetId(1)).unwrap();
    assert_eq!(asset.kind, MediaKind::Image);
    assert_eq!(asset.duration, TimeCode(1));
    assert_eq!(asset.resolution, Some(SIZE));
    assert_eq!(asset.color_description.transfer, ColorTransfer::Srgb);
    assert_eq!(asset.color_description.range, ColorRange::Full);
    assert_eq!(asset.color_description.bit_depth, ColorBitDepth::Sixteen);
}

#[test]
fn errors_and_cancellation_stop_frame_reads() {
    let stop = Cell::new(true);
    let mut reads = vec![];
    let mut run = |cancel_at: Option<u32>| {
        mux_png_movie(
            output_file(),
            SIZE,
            Rational::default(),
            COUNT,
            |index| {
                reads.push(index);
                if Some(index) == cancel_at {
                    stop.set(true);
                }
                if index == 2 {
                    return Err(MediaError::Backend("read failed".into()));
                }
                Ok(png(index, true))
            },
            || stop.get(),
        )
    };
    assert_eq!(run(None), Err(MediaError::Cancelled));
    stop.set(false);
    assert_eq!(run(Some(1)), Err(MediaError::Cancelled));
    stop.set(false);
    assert_eq!(run(None), Err(MediaError::Backend("read failed".into())));
    assert_eq!(reads, [0, 1, 0, 1, 2]);
}

#[test]
fn invalid_movie_limits_and_files_fail_before_reading() {
    let refuse = |file, size, num, den, count| {
        let result = mux_png_movie(
            file,
            size,
            Rational::new(num, den).unwrap(),
            count,
            |_| panic!("unexpected frame read"),
            || false,
        );
        assert!(matches!(result, Err(MediaError::Backend(_))));
    };
    for size in [
        (0, 1),
        (1, 0),
        (8193, 1),
        (1, 8193),
        (8192, 4097),
        (u32::MAX, u32::MAX),
    ] {
        refuse(output_file(), size, 24, 1, 1);
    }
    for (num, den, count) in [
        (24, 1, 0),
        (24, 1, 100_001),
        (1, 2, 1),
        (241, 1, 1),
        (1_000_001, 10_000, 1),
        (200_003, 100_001, 1),
    ] {
        refuse(output_file(), SIZE, num, den, count);
    }
    let mut used = output_file();
    used.write_all(b"original").unwrap();
    used.rewind().unwrap();
    refuse(used.try_clone().unwrap(), SIZE, 24, 1, 1);
    let mut contents = String::new();
    used.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "original");
    let mut offset = output_file();
    offset.seek(SeekFrom::Start(1)).unwrap();
    refuse(offset, SIZE, 24, 1, 1);
    let dir = TempDirectory::new("bl1-append");
    let path = dir.path("append.mov");
    refuse(
        File::options()
            .append(true)
            .create_new(true)
            .open(&path)
            .unwrap(),
        SIZE,
        24,
        1,
        1,
    );
    refuse(File::open(&path).unwrap(), SIZE, 24, 1, 1);
}

#[test]
fn invalid_png_and_write_failures_are_reported() {
    let write = |file, second: Vec<u8>| {
        mux_png_movie(
            file,
            SIZE,
            Rational::default(),
            2,
            |i| Ok(if i == 0 { png(i, true) } else { second.clone() }),
            || false,
        )
    };
    let mut invalid = vec![vec![], png(1, false), png(1, true)[..32].to_vec()];
    for (offset, value) in [(0, 0), (19, 1), (23, 1), (24, 8), (25, 0), (28, 1)] {
        let mut bytes = png(1, true);
        bytes[offset] = value;
        invalid.push(bytes);
    }
    for bytes in invalid {
        assert!(matches!(
            write(output_file(), bytes),
            Err(MediaError::Backend(_))
        ));
    }
    let sealed = output_file();
    fcntl_add_seals(&sealed, SealFlags::GROW).unwrap();
    assert!(matches!(
        write(sealed, png(1, true)),
        Err(MediaError::Backend(_))
    ));
}

fn one_cursor_source(path: &Path) -> crate::owned_io::CertifiedSource {
    let cursor = Arc::new(());
    crate::audio::packet_index::tests::certify(
        path,
        Arc::new(move |bytes| {
            if bytes != crate::owned_io::CURSOR_RESERVATION_BYTES {
                return Ok(Arc::new(()));
            }
            if Arc::strong_count(&cursor) > 1 {
                return Err("one cursor budget".into());
            }
            Ok(cursor.clone())
        }),
    )
}

fn primary_png(channel: usize, alpha: bool) -> Vec<u8> {
    let mut pixel = [0_u16; 4];
    pixel[channel] = u16::MAX;
    pixel[3] = u16::MAX;
    let (format, channels) = if alpha {
        (ExtendedColorType::Rgba16, 4)
    } else {
        (ExtendedColorType::Rgb16, 3)
    };
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(bytemuck::cast_slice(&pixel[..channels]), 1, 1, format)
        .unwrap();
    bytes
}

#[test]
fn png_movie_fractional_clock_survives_local_and_certified_seeks() {
    let dir = TempDirectory::new("png-clock");
    let fps = Rational::new(999_999, 100_000).unwrap();
    for (count, alpha) in [(1, false), (3, false), (100_000, true)] {
        let path = dir.path(&format!("clock-{count}.mov"));
        let [red, green, blue] = [0, 1, 2].map(|channel| primary_png(channel, alpha));
        let last = count - 1;
        mux_png_movie(
            File::create_new(&path).unwrap(),
            (1, 1),
            fps,
            count,
            |index| {
                Ok(match index {
                    0 => red.clone(),
                    i if i == last => blue.clone(),
                    _ => green.clone(),
                })
            },
            || false,
        )
        .unwrap();
        let input = crate::decode::media_input(&path).unwrap();
        let stream = input.stream(0).unwrap();
        assert_eq!(stream.frames(), i64::from(count));
        assert_eq!(stream.time_base(), ffmpeg::Rational(1, 999_999));
        assert_eq!(stream.duration(), i64::from(count) * 100_000);

        let local = probe_path(&path, AssetId(1)).unwrap();
        let source = one_cursor_source(&path);
        let probe = source.probe_with_cancellation(None).unwrap();
        let expected = if count == 1 { Rational::default() } else { fps };
        assert_eq!(local.fps, expected);
        assert_eq!(probe.fps, expected);
        assert_eq!(local.duration, TimeCode(i64::from(count)));
        assert_eq!(probe.duration, local.duration);
        assert_eq!(
            local.kind,
            if count == 1 {
                MediaKind::Image
            } else {
                MediaKind::Video
            }
        );
        assert_eq!(probe.kind, local.kind);

        let white = Some(ColorSourceProfileAssumption::D65);
        let file = VideoDecoder::open_scaled_managed(
            &path,
            local.fps,
            None,
            &local.color_description,
            white,
        )
        .unwrap();
        let certified = VideoDecoder::open_certified(
            &dir.path("missing.mov"),
            probe.fps,
            None,
            &probe.color_description,
            white,
            &source,
            None,
        )
        .unwrap();
        let mut seeks = vec![(0, [1.0, 0.0, 0.0, 1.0])];
        if count > 1 {
            seeks.insert(0, (last, [0.0, 0.0, 1.0, 1.0]));
            seeks.push((count / 2, [0.0, 1.0, 0.0, 1.0]));
        }
        for mut decoder in [file, certified] {
            for &(index, expected) in &seeks {
                let at = TimeCode(i64::from(index));
                let mut cache = FrameCache::<WorkingFrame>::new(2);
                decoder.decode_window(at, at, &mut cache).unwrap();
                assert!(cache.contains(at), "missing frame {index} of {count}");
                let frame = cache.frame_at_or_before(at).unwrap();
                let pixel = frame.pixels.as_chunks::<4>().0[0].map(half::f16::to_f32);
                check_pixel(pixel, expected, index, 0);
            }
        }
    }
}

#[test]
fn certified_png_movie_matches_the_file_probe_and_seeks_to_the_last_frame() {
    let dir = TempDirectory::new("bl1-certified");
    for count in [COUNT, 1] {
        let path = dir.path(&format!("frames-{count}.mov"));
        mux_png_movie(
            File::create_new(&path).unwrap(),
            SIZE,
            Rational::new(30_000, 1001).unwrap(),
            count,
            |index| Ok(png(index, true)),
            || false,
        )
        .unwrap();
        let asset = probe_path(&path, AssetId(1)).unwrap();
        let source = one_cursor_source(&path);
        let probe = source.probe_with_cancellation(None).unwrap();
        assert_eq!(probe.kind, asset.kind, "{count} PNG packets");
        assert_eq!(probe.duration, asset.duration);
        assert_eq!(probe.fps, asset.fps);
        assert_eq!(probe.resolution, asset.resolution);
        assert_eq!(probe.color_description, asset.color_description);

        let mut decoder = VideoDecoder::open_certified(
            &dir.path("missing.mov"),
            probe.fps,
            None,
            &probe.color_description,
            Some(ColorSourceProfileAssumption::D65),
            &source,
            None,
        )
        .unwrap();
        check_seek(&mut decoder, count - 1);
    }
}
