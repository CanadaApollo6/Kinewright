//! Offline alpha measurements for JA-2 §13.1.

use image::{
    ExtendedColorType, ImageDecoder, ImageEncoder, Luma, PixelWithColorType, Primitive,
    codecs::png::{PngDecoder, PngEncoder},
};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};

const BACKGROUND: u8 = 1;
const FOREGROUND: u8 = 2;

#[derive(PartialEq)]
enum Support {
    Excluded,
    Valid,
    Uncertain,
}

struct Pixel {
    alpha: f32,
    reference: f32,
    support: Support,
    edge: bool,
}

impl Pixel {
    fn class(&self) -> u8 {
        match self.support {
            Support::Valid if self.reference >= 0.5 => FOREGROUND,
            Support::Valid => BACKGROUND,
            _ => 0,
        }
    }
}

fn mark_edges(pixels: &mut [Pixel], width: usize) {
    const RADIUS: usize = 5;
    let mut horizontal = Vec::with_capacity(pixels.len());
    for row in pixels.chunks_exact(width) {
        for x in 0..width {
            let near = &row[x.saturating_sub(RADIUS)..(x + RADIUS + 1).min(width)];
            horizontal.push(near.iter().fold(0, |mask, p| mask | p.class()));
        }
    }
    let height = pixels.len() / width;
    for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
        let top = y.saturating_sub(RADIUS);
        let bottom = (y + RADIUS + 1).min(height);
        let near = &horizontal[top * width..bottom * width];
        for (x, pixel) in row.iter_mut().enumerate() {
            pixel.edge = near
                .chunks_exact(width)
                .fold(0, |mask, line| mask | line[x])
                == (FOREGROUND | BACKGROUND);
        }
    }
}

#[derive(Default)]
struct Errors {
    count: u32,
    sum: f64,
}

impl Errors {
    fn add(&mut self, error: f64) {
        self.count += 1;
        self.sum += error.abs();
    }

    fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / f64::from(self.count))
    }
}

#[derive(Default)]
struct Frame {
    pixels: Vec<Pixel>,
    gray8: Vec<u8>,
    gray16: Vec<u16>,
}

fn measure(
    frame: u32,
    current: &Frame,
    previous: &Frame,
    coverage: impl Fn(&Frame, usize) -> f64,
) -> Value {
    let mut spatial = Errors::default();
    let mut boundary = Errors::default();
    let mut residual = Errors::default();
    let mut flicker = Errors::default();
    let mut moving = Errors::default();
    let (mut excluded, mut uncertain) = (0_u32, 0_u32);
    let (mut intersection, mut union) = (0_u32, 0_u32);
    for (index, pixel) in current.pixels.iter().enumerate() {
        match pixel.support {
            Support::Excluded => {
                excluded += 1;
                continue;
            }
            Support::Uncertain => {
                uncertain += 1;
                continue;
            }
            Support::Valid => {}
        }
        let alpha = coverage(current, index);
        let error = alpha - f64::from(pixel.reference);
        spatial.add(error);
        let foreground = alpha >= 0.5;
        let expected = pixel.reference >= 0.5;
        intersection += u32::from(foreground && expected);
        union += u32::from(foreground || expected);
        if pixel.edge {
            boundary.add(error);
        }
        if let Some(prev) = previous.pixels.get(index)
            && prev.support == Support::Valid
        {
            let prev_alpha = coverage(previous, index);
            residual.add(error - (prev_alpha - f64::from(prev.reference)));
            let reference_change = (pixel.reference - prev.reference).abs();
            if reference_change > 0.0 {
                if pixel.edge || prev.edge {
                    moving.add(error);
                }
            } else {
                flicker.add(alpha - prev_alpha);
            }
        }
    }
    json!({
        "frame": frame, "valid": spatial.count, "uncertain": uncertain, "excluded": excluded,
        "mae": spatial.mean(), "sad": (spatial.count > 0).then_some(spatial.sum / 1000.),
        "union": union, "iou": (union > 0).then(|| f64::from(intersection) / f64::from(union)),
        "boundary_pixels": boundary.count, "boundary_mae": boundary.mean(),
        "pairs": residual.count, "residual": residual.mean(),
        "static_pixels": flicker.count, "flicker": flicker.mean(),
        "moving_edge_pixels": moving.count, "moving_edge_mae": moving.mean()
    })
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn png_roundtrip<T>(pixels: &[Pixel], width: u32, height: u32) -> io::Result<(Vec<T>, usize)>
where
    T: Primitive + bytemuck::Pod + Into<f64>,
    Luma<T>: PixelWithColorType,
{
    let max: f64 = T::DEFAULT_MAX_VALUE.into();
    let codes: Vec<T> = pixels
        .iter()
        .map(|p| T::from((f64::from(p.alpha) * max).round()).unwrap())
        .collect();
    let color = Luma::<T>::COLOR_TYPE;
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(bytemuck::cast_slice(&codes), width, height, color)
        .map_err(io::Error::other)?;
    let reader = PngDecoder::new(Cursor::new(&png)).map_err(io::Error::other)?;
    if reader.dimensions() != (width, height)
        || ExtendedColorType::from(reader.color_type()) != color
    {
        return Err(invalid("PNG shape or precision changed"));
    }
    let mut decoded = vec![T::zeroed(); codes.len()];
    reader
        .read_image(bytemuck::cast_slice_mut(&mut decoded))
        .map_err(io::Error::other)?;
    if decoded != codes {
        return Err(invalid("PNG changed alpha samples"));
    }
    Ok((decoded, png.len()))
}

fn score(
    mut input: impl Read + Seek,
    compare_png: bool,
    mut report: impl FnMut(Value),
) -> io::Result<()> {
    let size = input.seek(SeekFrom::End(0))?;
    input.rewind()?;
    let mut header = [0; 12];
    input.read_exact(&mut header)?;
    let width = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let height = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let frames = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let pixels = u64::from(width) * u64::from(height);
    if !(1..=2_073_600).contains(&pixels) || !(1..=108_000).contains(&frames) {
        return Err(invalid("invalid dimensions or frame count"));
    }
    if size != 12 + pixels * 9 * u64::from(frames) {
        return Err(invalid("wrong sequence length"));
    }
    let mut reader = BufReader::new(input);
    let mut previous = Frame::default();
    for frame in 0..frames {
        let mut current = Frame {
            pixels: Vec::with_capacity(usize::try_from(pixels).unwrap()),
            ..Frame::default()
        };
        for _ in 0..pixels {
            let mut record = [0; 9];
            reader.read_exact(&mut record)?;
            let alpha = f32::from_le_bytes(record[0..4].try_into().unwrap());
            let reference = f32::from_le_bytes(record[4..8].try_into().unwrap());
            if !(0.0..=1.0).contains(&alpha) || !(0.0..=1.0).contains(&reference) {
                return Err(invalid("invalid alpha or reference"));
            }
            let support = match record[8] {
                0 => Support::Excluded,
                1 => Support::Valid,
                2 => Support::Uncertain,
                _ => return Err(invalid("unknown reference support")),
            };
            current.pixels.push(Pixel {
                alpha,
                reference,
                support,
                edge: false,
            });
        }
        mark_edges(&mut current.pixels, width as usize);
        let mut row = measure(frame, &current, &previous, |f, i| {
            f64::from(f.pixels[i].alpha)
        });
        if compare_png {
            let (bytes8, bytes16);
            (current.gray8, bytes8) = png_roundtrip(&current.pixels, width, height)?;
            (current.gray16, bytes16) = png_roundtrip(&current.pixels, width, height)?;
            row["gray8"] = measure(frame, &current, &previous, |f, i| {
                f64::from(f.gray8[i]) / 255.
            });
            row["gray8"]["png_bytes"] = json!(bytes8);
            row["gray16"] = measure(frame, &current, &previous, |f, i| {
                f64::from(f.gray16[i]) / 65_535.
            });
            row["gray16"]["png_bytes"] = json!(bytes16);
        }
        report(row);
        previous = current;
    }
    Ok(())
}

type Sample = (f32, f32, u8);

fn stream(
    width: u32,
    height: u32,
    frames: u32,
    samples: impl IntoIterator<Item = Sample>,
) -> Vec<u8> {
    let mut bytes: Vec<_> = [width, height, frames]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    for (alpha, reference, support) in samples {
        bytes.extend(alpha.to_le_bytes());
        bytes.extend(reference.to_le_bytes());
        bytes.push(support);
    }
    bytes
}

fn scores(bytes: Vec<u8>) -> Vec<Value> {
    let mut rows = Vec::new();
    score(Cursor::new(bytes), false, |row| rows.push(row)).unwrap();
    rows
}

#[test]
fn score_fixture() -> io::Result<()> {
    let dir = kinewright_media::test_support::TempDirectory::new("ja2-matte");
    let fixture = dir.path("paired.raw");
    let samples = [(0., 0., 1), (1., 1., 1), (0.25, 0., 1), (1., 0.5, 1)];
    std::fs::write(&fixture, stream(2, 1, 2, samples))?;
    let mut rows = Vec::new();
    score(File::open(fixture)?, false, |row| rows.push(row))?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["residual"], 0.375);

    if let Some(path) = std::env::var_os("KINEWRIGHT_JA2_MATTE") {
        let compare_png = std::env::var_os("KINEWRIGHT_JA2_COMPARE_PNG").is_some_and(|v| v == "1");
        score(File::open(path)?, compare_png, |row| println!("{row}"))?;
    }
    Ok(())
}

#[test]
fn spatial_and_signed_temporal_errors_use_their_own_support() {
    let rows = scores(stream(
        3,
        2,
        2,
        [
            (0.25, 0.5, 1),
            (0.75, 0.25, 1),
            (1., 1., 1),
            (0.75, 0., 1),
            (0., 1., 2),
            (0., 1., 0),
            (0.75, 0.5, 1),
            (0., 0.75, 1),
            (0., 0., 2),
            (0.75, 0., 0),
            (1., 1., 1),
            (0., 0., 1),
        ],
    ));
    assert_eq!(
        rows[0],
        json!({
            "frame": 0, "valid": 4, "uncertain": 1, "excluded": 1,
            "mae": 0.375, "sad": 0.0015, "union": 4, "iou": 0.25,
            "boundary_pixels": 4, "boundary_mae": 0.375,
            "pairs": 0, "residual": null, "static_pixels": 0, "flicker": null,
            "moving_edge_pixels": 0, "moving_edge_mae": null
        })
    );
    assert_eq!(
        rows[1],
        json!({
            "frame": 1, "valid": 4, "uncertain": 1, "excluded": 1,
            "mae": 0.25, "sad": 0.001, "union": 3, "iou": 2.0 / 3.0,
            "boundary_pixels": 4, "boundary_mae": 0.25,
            "pairs": 2, "residual": 0.875, "static_pixels": 1, "flicker": 0.5,
            "moving_edge_pixels": 1, "moving_edge_mae": 0.75
        })
    );
}

#[test]
fn missing_reference_breaks_pairs_and_cannot_seed_edges() {
    let rows = scores(stream(
        2,
        1,
        3,
        [
            (0., 0., 1),
            (1., 1., 2),
            (1., 0., 0),
            (1., 0., 2),
            (1., 0., 1),
            (0., 0., 1),
        ],
    ));
    assert_eq!(rows[0]["mae"], 0.0);
    assert_eq!(rows[0]["union"], 0);
    assert!(rows[0]["iou"].is_null());
    assert_eq!(rows[1]["valid"], 0);
    for key in ["mae", "sad", "iou"] {
        assert!(rows[1][key].is_null());
    }
    for row in &rows {
        assert_eq!(row["boundary_pixels"], 0);
        assert_eq!(row["pairs"], 0);
        for key in ["boundary_mae", "residual", "flicker", "moving_edge_mae"] {
            assert!(row[key].is_null(), "{row}");
        }
    }
    assert_eq!(rows[2]["mae"], 0.5);
    assert_eq!(rows[2]["iou"], 0.0);
}

#[test]
fn reference_band_reaches_five_pixels_on_both_axes() {
    for (width, height) in [(14, 1), (1, 14)] {
        let line = (0..14).map(|i| {
            let reference = f32::from(i >= 7);
            let alpha = if matches!(i, 1 | 2 | 11 | 12) {
                1. - reference
            } else {
                reference
            };
            (alpha, reference, 1)
        });
        let rows = scores(stream(width, height, 1, line));
        assert_eq!(rows[0]["boundary_pixels"], 10);
        assert_eq!(rows[0]["boundary_mae"], 0.2);
    }
}

#[test]
fn png_scores_resolve_sub_gray8_motion_only_on_valid_pairs() {
    let step = 1.0 / 65_536.;
    let input = stream(
        4,
        1,
        4,
        [
            (step, 0., 1),
            (0.5, 1., 1),
            (1., 0., 0),
            (0., 1., 2),
            (2. * step, 0., 1),
            (0.5, 0.75, 1),
            (0., 0., 1),
            (1., 1., 1),
            (1., 0., 0),
            (0., 1., 2),
            (0., 1., 2),
            (1., 0., 0),
            (0., 0., 1),
            (1., 1., 1),
            (0., 0., 1),
            (1., 1., 1),
        ],
    );
    let raw = scores(input.clone());
    let mut rows = Vec::new();
    score(Cursor::new(input), true, |row| rows.push(row)).unwrap();
    assert_eq!(rows.len(), 4);
    for (row, original) in rows.iter().zip(&raw) {
        assert_eq!(row["mae"], original["mae"]);
        assert_eq!(row["residual"], original["residual"]);
    }
    for (key, low, half) in [
        ("gray8", 0., 128. / 255.),
        ("gray16", 1. / 65_535., 32_768. / 65_535.),
    ] {
        let [first, second, gap, after] = [0_usize, 1, 2, 3].map(|i| &rows[i][key]);
        let close = |value: &Value, expected: f64| {
            assert!(
                (value.as_f64().unwrap() - expected).abs() < 1e-12,
                "{key} got {value}, expected {expected}"
            );
        };
        assert_eq!(first["valid"], 2);
        assert_eq!(first["excluded"], 1);
        assert_eq!(first["uncertain"], 1);
        close(&first["mae"], f64::midpoint(low, 1. - half));
        assert_eq!(second["pairs"], 2);
        assert_eq!(second["static_pixels"], 1);
        assert_eq!(second["moving_edge_pixels"], 1);
        close(&second["flicker"], low);
        close(&second["moving_edge_mae"], 0.75 - half);
        close(&second["boundary_mae"], (2. * low + 0.75 - half) / 4.);
        close(&second["residual"], f64::midpoint(low, 0.25));
        assert_eq!(gap["valid"], 0);
        assert!(gap["mae"].is_null());
        for row in [first, gap, after] {
            assert_eq!(row["pairs"], 0);
            assert!(row["residual"].is_null());
        }
        for row in &rows {
            assert!(row[key]["png_bytes"].as_u64().unwrap() > 33);
        }
    }
}

#[test]
fn preserves_sub_gray8_coverage() {
    let step = 1.0_f32 / 65_535.;
    let rows = scores(stream(2, 1, 1, [(1., 0., 1), (step, 0., 1)]));
    assert_eq!(rows[0]["mae"], f64::midpoint(1., f64::from(step)));
}

#[test]
fn receding_edge_counts_but_change_outside_both_bands_does_not() {
    let rows = scores(stream(
        2,
        1,
        3,
        [
            (0., 0., 1),
            (1., 1., 1),
            (0., 0., 1),
            (1., 0., 1),
            (0., 0.25, 1),
            (1., 0., 1),
        ],
    ));
    assert_eq!(rows[1]["moving_edge_mae"], 1.);
    assert_eq!(rows[2]["residual"], 0.125);
    assert_eq!(rows[2]["static_pixels"], 1);
    assert_eq!(rows[2]["moving_edge_pixels"], 0);
    assert!(rows[2]["moving_edge_mae"].is_null());
}

#[test]
fn rejects_invalid_samples_even_outside_support() {
    for bad in [f32::NAN, f32::INFINITY, -0.001, 1.001] {
        for pixel in [(bad, 0., 1), (0., bad, 1), (bad, 0., 0), (0., bad, 2)] {
            assert_invalid(stream(1, 1, 1, [pixel]));
        }
    }
    assert_invalid(stream(1, 1, 1, [(0., 0., 3)]));
}

fn assert_invalid(bytes: Vec<u8>) {
    let mut reader = Cursor::new(bytes);
    for compare_png in [false, true] {
        assert!(score(&mut reader, compare_png, |_| panic!("unexpected frame")).is_err());
    }
}

#[test]
fn rejects_empty_oversize_and_misshapen_sequences() {
    for (w, h, frames) in [
        (0, 1, 1),
        (1, 0, 1),
        (1, 1, 0),
        (u32::MAX, u32::MAX, 1),
        (1, 1, u32::MAX),
    ] {
        assert_invalid(stream(w, h, frames, []));
    }
    assert_invalid(Vec::new());
    assert_invalid(stream(1, 2, 1, [(1., 1., 1)]));
    assert_invalid(stream(1, 1, 2, [(1., 1., 1)]));
    let mut extra = stream(1, 1, 1, [(1., 1., 1)]);
    extra.push(0);
    assert_invalid(extra);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Matte {
    Clean,
    Eroded,
    Alternating,
    Frozen,
}

fn translating_rectangle(matte: Matte) -> Vec<Value> {
    let mut samples = Vec::new();
    for t in 0_i16..3 {
        let shift = 2 * t;
        let inset = if matte == Matte::Eroded { 3. } else { 0. };
        let offset = if matte == Matte::Frozen { 0 } else { shift };
        let overlap =
            |p: f32, lo: f32, hi: f32| ((p + 1.).min(hi - inset) - p.max(lo + inset)).max(0.);
        for y in 0_i16..20 {
            for x in 0_i16..32 {
                let horizontal = match x - shift {
                    6 => 0.75,
                    7..=19 => 1.,
                    20 => 0.25,
                    _ => 0.,
                };
                let vertical = match y {
                    4 | 15 => 0.5,
                    5..=14 => 1.,
                    _ => 0.,
                };
                let mut alpha =
                    overlap(f32::from(x - offset), 6.25, 20.25) * overlap(f32::from(y), 4.5, 15.5);
                if matte == Matte::Alternating && t % 2 == 1 {
                    alpha = (alpha + 0.1).min(1.);
                }
                samples.push((alpha, horizontal * vertical, 1));
            }
        }
    }
    let rows = scores(stream(32, 20, 3, samples));
    assert_eq!(rows.len(), 3);
    for row in &rows {
        println!("{matte:?} {row}");
    }
    rows
}

const MAE: f64 = 0.02;
const IOU: f64 = 0.97;
const BOUNDARY: f64 = 0.08;
const TEMPORAL: f64 = 0.01;

#[test]
fn clean_translation_meets_provisional_targets() {
    let rows = translating_rectangle(Matte::Clean);
    for (frame, row) in rows.iter().enumerate() {
        assert_eq!(row["valid"], 640);
        assert!(row["mae"].as_f64().unwrap() <= MAE);
        assert!(row["iou"].as_f64().unwrap() >= IOU);
        assert!(row["boundary_mae"].as_f64().unwrap() <= BOUNDARY);
        if frame > 0 {
            assert_eq!(row["pairs"], 640);
            assert!(row["residual"].as_f64().unwrap() <= TEMPORAL);
            assert!(row["flicker"].as_f64().unwrap() <= TEMPORAL);
            assert!(row["moving_edge_mae"].as_f64().unwrap() <= BOUNDARY);
        }
    }
}

#[test]
fn three_pixel_erosion_fails_spatial_targets() {
    for row in translating_rectangle(Matte::Eroded) {
        assert!(row["mae"].as_f64().unwrap() > MAE);
        assert!(row["iou"].as_f64().unwrap() < IOU);
        assert!(row["boundary_mae"].as_f64().unwrap() > BOUNDARY);
    }
}

#[test]
fn alternating_alpha_fails_static_flicker() {
    let rows = translating_rectangle(Matte::Alternating);
    for row in &rows[1..] {
        assert!(row["flicker"].as_f64().unwrap() > TEMPORAL);
        assert!(row["residual"].as_f64().unwrap() > TEMPORAL);
    }
}

#[test]
fn freezing_motion_fails_despite_zero_candidate_change() {
    let rows = translating_rectangle(Matte::Frozen);
    for row in &rows[1..] {
        assert_eq!(row["flicker"], 0.);
        assert!(row["moving_edge_mae"].as_f64().unwrap() > BOUNDARY);
        assert!(row["residual"].as_f64().unwrap() > TEMPORAL);
    }
}
