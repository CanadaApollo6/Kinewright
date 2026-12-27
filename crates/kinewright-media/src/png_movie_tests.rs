use std::fs::File;

use ffmpeg_next as ffmpeg;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use kinewright_core::{
    AssetId, BlendMode, ColorBitDepth, ColorMatrix, ColorPrimaries, ColorRange,
    ColorSourceProfileAssumption, ColorTransfer, MediaKind, Rational, TimeCode, Track, TrackId,
    TrackKind,
};

use crate::{
    cache::FrameCache,
    cc1_fixtures::simple_document,
    decode::{VideoDecoder, probe_path},
    frame::WorkingFrame,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::solid,
    mo3_fixtures::working,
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

fn png(index: u32) -> Vec<u8> {
    let (width, height) = SIZE;
    let row: Vec<_> = (0..width).flat_map(|x| sample(index, x)).collect();
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            bytemuck::cast_slice(&row.repeat(height as usize)),
            width,
            height,
            ExtendedColorType::Rgba16,
        )
        .unwrap();
    // PNG sRGB chunk (perceptual intent), immediately after IHDR.
    bytes.splice(33..33, *b"\0\0\0\x01sRGB\0\xae\xce\x1c\xe9");
    bytes
}

fn write_fixture(file: File) {
    let io = ffmpeg::format::context::StreamIo::from_write_seek(file).unwrap();
    let mut output = ffmpeg::format::output_to_stream(io, None, Some("mov")).unwrap();
    let mut parameters = ffmpeg::codec::Parameters::new();
    parameters.set_medium(ffmpeg::media::Type::Video);
    parameters.set_id(ffmpeg::codec::Id::PNG);
    let mut video = ffmpeg::codec::Context::from_parameters(parameters)
        .unwrap()
        .encoder()
        .video()
        .unwrap();
    video.set_width(SIZE.0);
    video.set_height(SIZE.1);
    video.set_format(ffmpeg::format::Pixel::RGBA64BE);
    video.set_colorspace(ffmpeg::color::Space::RGB);
    video.set_color_range(ffmpeg::color::Range::JPEG);
    video.set_color_primaries(ffmpeg::color::Primaries::BT709);
    video.set_color_transfer_characteristic(ffmpeg::color::TransferCharacteristic::IEC61966_2_1);
    let mut stream = output.add_stream_with(&video).unwrap();
    stream.set_time_base((1, 30_000));
    stream.set_avg_frame_rate((30_000, 1_001));
    let mut options = ffmpeg::Dictionary::new();
    options.set("movie_timescale", "30000");
    options.set("video_track_timescale", "30000");
    output.write_header_with(options).unwrap();
    for i in 0..COUNT {
        let mut packet = ffmpeg::Packet::copy(&png(i));
        packet.set_stream(0);
        packet.set_pts(Some(i64::from(i) * 1001));
        packet.set_dts(packet.pts());
        packet.set_duration(1001);
        packet.set_flags(ffmpeg::packet::Flags::KEY);
        packet.write(&mut output).unwrap();
    }
    output.write_trailer().unwrap();
}

fn straight_linear(index: u32, x: u32) -> [f32; 4] {
    let [r, g, b, a] = sample(index, x);
    let [r, g, b] = [r, g, b].map(|code| ((f32::from(code) / 65_535.0 + 0.055) / 1.055).powf(2.4));
    [r, g, b, f32::from(a) / 65_535.0]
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

#[test]
fn moving_png_alpha_survives_probe_seek_and_working_composite() {
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("bl1-alpha");
    let path = dir.path("render.mov");
    write_fixture(File::create_new(&path).unwrap());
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
        let mut cache = FrameCache::<WorkingFrame>::new(2);
        let at = TimeCode(i64::from(index));
        decoder.decode_window(at, at, &mut cache).unwrap();
        let frame = cache.frame_at_or_before(at).unwrap();
        for x in 0..SIZE.0 {
            let pixel = frame.pixels.as_chunks::<4>().0[x as usize].map(half::f16::to_f32);
            check_pixel(pixel, straight_linear(index, x), index, x);
        }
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
            let [r, g, b, a] = straight_linear(index, x);
            let expected = [r * a, g * a, b * a + (1.0 - a), 1.0];
            let pixel = actual.pixels.as_chunks::<4>().0[x as usize];
            check_pixel(pixel, expected, index, x);
        }
    }
}
