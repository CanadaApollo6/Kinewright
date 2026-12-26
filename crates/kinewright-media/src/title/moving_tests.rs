//! What a title looks like while its letters move.

use ab_glyph::{Font, PxScale, ScaleFont};
use kinewright_core::{
    CaptionPreset, KeyframeInterpolation, Lettering, TextMove, TextMovePreset, TextOffsets,
    TextOrder, TextUnit, TimeCode, Title, TitleAlignment, TitlePixelBounds, title_drawing,
    title_layout,
};

use super::*;

const LENGTH: TimeCode = TimeCode(60);
const SIZE: (u32, u32) = (640, 360);

fn entrance(unit: TextUnit, offsets: TextOffsets) -> TextMove {
    TextMove {
        unit,
        order: TextOrder::Forwards,
        delay_hundredths: 200,
        length_frames: 8,
        offsets,
        easing: KeyframeInterpolation::Linear,
    }
}

fn moving(title: &Title, entrance: TextMove) -> Title {
    Title {
        lettering: Some(Box::new(Lettering {
            entrance: Some(entrance),
            ..Lettering::default()
        })),
        ..title.clone()
    }
}

fn plain(text: &str) -> Title {
    Title {
        text: text.to_owned(),
        background_scrim: false,
        ..Title::default()
    }
}

fn raster(title: &Title, at: i64, size: (u32, u32)) -> FrameTexture {
    TitleRasterizer::new()
        .rasterize(&title.evaluated_at(TimeCode(at), LENGTH), size)
        .unwrap()
}

fn alpha(frame: &FrameTexture, x: usize, y: usize) -> f32 {
    let width = usize::try_from(frame.width).unwrap();
    f32::from(frame.rgba[(y * width + x) * 4 + 3])
}

/// Letters that have landed are drawn as in the plain title, before the rest
/// arrive as well as after.
#[test]
fn a_landed_letter_is_the_plain_letter() {
    let offsets = TextOffsets {
        y_hundredths: 80,
        rotation_centidegrees: 3_000,
        opacity_percent: 0,
        ..TextOffsets::REST
    };
    let caption = CaptionPreset::Social.title("HI HO HUM and on to the next line of it");
    for title in [plain("HI HO\nHUM"), caption] {
        let title = Title {
            alignment: TitleAlignment::Center,
            ..title
        };
        let full = raster(&title, 0, SIZE);
        let lit = |frame: &FrameTexture| {
            let pixels = frame.rgba.as_chunks::<4>().0;
            pixels.iter().filter(|pixel| pixel[3] > 0).count()
        };
        let moved = moving(&title, entrance(TextUnit::Letter, offsets));
        assert_eq!(lit(&raster(&moved, 0, SIZE)), 0);
        assert_eq!(raster(&moved, 59, SIZE).rgba, full.rgba);
        assert_ne!(raster(&moved, 6, SIZE).rgba, full.rgba);

        // After ten frames the first two letters are in and "HO" is not. The
        // space keeps the edge of the next word away from them.
        let layout = title_layout(&title, SIZE).unwrap();
        let first_word = i32::try_from(layout.font_pixels).unwrap() * 3 / 5;
        let left = usize::try_from(layout.text_bounds.left).unwrap();
        let top = usize::try_from(layout.text_bounds.top).unwrap();
        let right = left + usize::try_from(first_word).unwrap();
        let bottom = top + usize::try_from(layout.line_height_pixels).unwrap();
        let halfway = raster(&moved, 10, SIZE);
        let mut inked = 0;
        for y in top..bottom {
            for x in left..right {
                let place = (y * 640 + x) * 4;
                let pixel = place..place + 4;
                assert_eq!(halfway.rgba[pixel.clone()], full.rgba[pixel], "{x} {y}");
                inked += usize::from(full.rgba[place + 3] > 0);
            }
        }
        assert!(inked > 50, "{inked}");
        assert_ne!(halfway.rgba, full.rgba);
    }
}

/// Every offset together against a slow reference: the plain letter drawn at
/// eight times the size, looked up through the move at 64 points in each pixel.
/// The rasterizer flattens curves by the pixel, so one pixel of even a plain
/// letter is a little off. A moving one may be no worse.
#[test]
fn a_moving_letter_matches_a_sampled_reference() {
    let title = Title {
        font_size_token: 5,
        ..plain("R")
    };
    let offsets = TextOffsets {
        x_hundredths: 60,
        y_hundredths: -40,
        scale_percent: 160,
        rotation_centidegrees: 5_000,
        ..TextOffsets::REST
    };
    let moved = moving(&title, entrance(TextUnit::Letter, offsets));
    // Halfway: half of each offset, and a scale of 1.3.
    let halfway = off_the_reference(&title, &raster(&moved, 4, SIZE), (0.3, -0.2), 25.0, 1.3);
    let still = off_the_reference(&title, &raster(&title, 4, SIZE), (0.0, 0.0), 0.0, 1.0);
    assert!(halfway.0 <= still.0 * 1.25, "{halfway:?} {still:?}");
    assert!(halfway.1 < 0.01 && still.1 < 0.01, "{halfway:?} {still:?}");
}

/// The worst pixel's error, and all errors as a share of the letter.
fn off_the_reference(
    title: &Title,
    drawn: &FrameTexture,
    shift: (f32, f32),
    degrees: f32,
    scale: f32,
) -> (f32, f32) {
    const TIMES: u32 = 8;
    let large_size = (SIZE.0 * TIMES, SIZE.1 * TIMES);
    let large = raster(title, 0, large_size);
    // The middle of the letter and its size, in each picture's own pixels.
    #[allow(clippy::cast_precision_loss)]
    let middle = |size: (u32, u32)| {
        let layout = title_layout(title, size).unwrap();
        let font = title_font(true);
        let scaled = font.as_scaled(PxScale::from(layout.font_pixels as f32));
        let baseline = layout.text_bounds.top as f32 + scaled.ascent();
        (
            size.0 as f32 / 2.0,
            baseline - f32::midpoint(scaled.ascent(), scaled.descent()),
            layout.font_pixels as f32,
        )
    };
    let (center, source) = (middle(SIZE), middle(large_size));
    assert_eq!(source.2.to_bits(), (center.2 * 8.0).to_bits());
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (mut worst, mut total, mut lit) = (0.0_f32, 0.0_f32, 0.0_f32);
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let mut sum = 0.0;
            for sample in 0..TIMES * TIMES {
                let place = |pixel: u32, step: u32| {
                    f64::from(pixel) + (f64::from(step) + 0.5) / f64::from(TIMES)
                };
                #[allow(clippy::cast_possible_truncation)]
                let (px, py) = (
                    place(x, sample % TIMES) as f32 - center.0 - shift.0 * center.2,
                    place(y, sample / TIMES) as f32 - center.1 - shift.1 * center.2,
                );
                let back = |value: f32, middle: f32| value / scale * 8.0 + middle;
                let (sx, sy) = (
                    back(px * cos + py * sin, source.0),
                    back(py * cos - px * sin, source.1),
                );
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                if sx >= 0.0 && sy >= 0.0 && sx < 5_120.0 && sy < 2_880.0 {
                    sum += alpha(&large, sx as usize, sy as usize);
                }
            }
            let expected = sum / 64.0;
            let actual = alpha(drawn, x as usize, y as usize);
            worst = worst.max((expected - actual).abs());
            total += (expected - actual).abs();
            lit += expected;
        }
    }
    assert!(lit > 255.0 * 200.0, "the letter is on the frame");
    (worst, total / lit)
}

/// Glyphs that overlap fade as one picture: letters set so tight that they
/// cross, and captions whose dark edges run into each other.
#[test]
fn overlapping_glyphs_fade_as_one() {
    let hidden = TextOffsets {
        opacity_percent: 0,
        ..TextOffsets::REST
    };
    let tight = |title: Title| Title {
        lettering: Some(Box::new(Lettering {
            spacing: -200,
            ..Lettering::default()
        })),
        ..title
    };
    let caption = |text: &str| CaptionPreset::Social.title(text);
    for (title, unit) in [
        (caption("O"), TextUnit::Letter),
        (caption("HI"), TextUnit::Word),
        (tight(caption("HI")), TextUnit::Word),
        (caption("e\u{301}"), TextUnit::Letter),
        (plain("e\u{327}"), TextUnit::Letter),
        (tight(plain("OOOO")), TextUnit::Line),
    ] {
        let full = raster(&title, 0, SIZE);
        let mut fading = title.clone();
        let lettering = fading.lettering.get_or_insert_default();
        lettering.entrance = Some(entrance(unit, hidden));
        let half = raster(&fading, 4, SIZE);
        for (full, half) in full
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(half.rgba.as_chunks::<4>().0)
        {
            let off = (i32::from(full[3]) - 2 * i32::from(half[3])).abs();
            assert!(off <= 2, "{:?} {full:?} {half:?}", title.text);
            if half[3] > 8 {
                assert!(full[..3].iter().zip(half).all(|(a, b)| a.abs_diff(*b) <= 2));
            }
        }
    }
}

/// The dark edge of a letter covers the one before it, on its way as in its
/// place.
#[test]
fn letters_of_a_moving_word_are_drawn_in_their_order() {
    let title = CaptionPreset::Social.title("HI");
    let shift = TextOffsets {
        y_hundredths: 1,
        ..TextOffsets::REST
    };
    let full = raster(&title, 0, SIZE);
    // Too small a move to show, so every pixel is that of the still text.
    let mut nearly = entrance(TextUnit::Word, shift);
    nearly.length_frames = 10_000;
    let mut moved = moving(&title, nearly);
    moved.lettering.as_mut().unwrap().hidden_before = TimeCode(9_900);
    let frame = raster(&moved, 0, SIZE);
    let worst = full
        .rgba
        .iter()
        .zip(&*frame.rgba)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(worst < Some(4), "{worst:?}");
}

#[test]
fn a_letter_off_the_frame_or_far_larger_than_it_takes_little_memory() {
    for (offsets, drawn) in [
        (
            TextOffsets {
                x_hundredths: 2_000,
                y_hundredths: 2_000,
                scale_percent: 1_000,
                ..TextOffsets::REST
            },
            false,
        ),
        (
            TextOffsets {
                scale_percent: 1_000,
                opacity_percent: 50,
                ..TextOffsets::REST
            },
            true,
        ),
    ] {
        let title = Title {
            font_size_token: 6,
            ..CaptionPreset::Social.title("WWWWWWWWWW")
        };
        let title =
            moving(&title, entrance(TextUnit::Letter, offsets)).evaluated_at(TimeCode(0), LENGTH);
        let layout = title_layout(&title, SIZE).unwrap();
        let mut frame = vec![0; 640 * 360 * 4];
        let mut canvas = Canvas {
            rgba: &mut frame,
            bounds: TitlePixelBounds {
                left: 0,
                top: 0,
                right: 640,
                bottom: 360,
            },
        };
        let mut ink = Ink::new([255; 4], title_edge_pixels(&title, &layout));
        for piece in title_pieces(&title, &layout, SIZE.0) {
            let larger = |glyph: &kinewright_core::TitleGlyph| {
                let bounds = glyph.bounds();
                bounds.right - bounds.left > 640
            };
            assert!(piece.glyphs.iter().all(larger), "the whole letter is large");
            ink.draw(&mut canvas, piece);
        }
        // The frame and the reach of the edge around it.
        assert!(
            ink.memory() <= 644 * 364 * 2 + 640 * 360 * 4,
            "{}",
            ink.memory()
        );
        assert_eq!(frame.iter().any(|value| *value > 0), drawn);
    }
}

/// The version review looks for a title where `title_drawing` says it is.
#[test]
fn a_moving_title_draws_inside_the_place_it_reports() {
    let fps = kinewright_core::Rational::new(30, 1).unwrap();
    let swing = TextMove {
        delay_hundredths: 100,
        length_frames: 20,
        ..entrance(
            TextUnit::Letter,
            TextOffsets {
                x_hundredths: 300,
                y_hundredths: -150,
                scale_percent: 250,
                rotation_centidegrees: 9_000,
                spread_percent: 60,
                ..TextOffsets::REST
            },
        )
    };
    let moves = TextMovePreset::ALL.map(|preset| preset.entrance(fps));
    let mut tightest = 0;
    for title in [plain("Hey you"), CaptionPreset::Social.title("Hey you")] {
        for text_move in moves.into_iter().chain([swing]) {
            for at in 0..30 {
                let title = moving(&title, text_move).evaluated_at(TimeCode(at), LENGTH);
                let frame = TitleRasterizer::new().rasterize(&title, SIZE).unwrap();
                let mut ink: Option<TitlePixelBounds> = None;
                for (place, pixel) in (0_i32..).zip(frame.rgba.as_chunks::<4>().0) {
                    if pixel[3] > 0 {
                        let (left, top) = (place % 640, place / 640);
                        let here = TitlePixelBounds {
                            left,
                            top,
                            right: left + 1,
                            bottom: top + 1,
                        };
                        ink = Some(ink.map_or(here, |ink| ink.joined(here)));
                    }
                }
                let drawing = title_drawing(&title, SIZE).unwrap();
                let Some(ink) = ink else { continue };
                let place = drawing.bounds.unwrap();
                assert!(place.contains(ink), "frame {at}: {ink:?} in {place:?}");
                if drawing.moving && drawing.shown > 0.9 {
                    tightest += 1;
                    let slack = (place.right - place.left) - (ink.right - ink.left);
                    assert!(slack <= 6, "frame {at}: {ink:?} in {place:?}");
                }
            }
        }
    }
    assert!(tightest > 20, "{tightest}");
}

#[test]
fn aligned_lines_spread_from_the_side_they_are_held_at() {
    let spread = TextOffsets {
        spread_percent: 100,
        ..TextOffsets::REST
    };
    let ink = |title: &Title, at| {
        let frame = raster(title, at, SIZE);
        let columns = |frame: &FrameTexture| {
            let width = usize::try_from(frame.width).unwrap();
            let lit: Vec<usize> = (0..width)
                .filter(|x| (0..360).any(|y| alpha(frame, *x, y) > 127.0))
                .collect();
            (lit[0], *lit.last().unwrap())
        };
        columns(&frame)
    };
    for alignment in [
        TitleAlignment::Left,
        TitleAlignment::Center,
        TitleAlignment::Right,
    ] {
        let title = Title {
            alignment,
            ..plain("HHHH")
        };
        let rest = ink(&title, 0);
        let mut track = entrance(TextUnit::Letter, spread);
        track.delay_hundredths = 0;
        let wide = ink(&moving(&title, track), 0);
        let (left, right) = (rest.0.abs_diff(wide.0), rest.1.abs_diff(wide.1));
        assert!(wide.1 - wide.0 > (rest.1 - rest.0) * 3 / 2);
        match alignment {
            TitleAlignment::Left => assert!(left < right / 4, "{left} {right}"),
            TitleAlignment::Center => assert!(left.abs_diff(right) <= 1, "{left} {right}"),
            TitleAlignment::Right => assert!(right < left / 4, "{left} {right}"),
        }
    }
}

#[test]
fn letter_spacing_opens_the_line_inside_the_same_block() {
    let title = |spacing| Title {
        lettering: Some(Box::new(Lettering {
            spacing,
            ..Lettering::default()
        })),
        ..plain("HHH")
    };
    assert_eq!(
        raster(&title(0), 0, SIZE).rgba,
        raster(&plain("HHH"), 0, SIZE).rgba
    );
    let wide = title(500);
    let layout = title_layout(&wide, SIZE).unwrap();
    let frame = raster(&wide, 0, SIZE);
    let lit: Vec<usize> = (0..640)
        .filter(|x| (0..360).any(|y| alpha(&frame, *x, y) > 0.0))
        .collect();
    let bounds = layout.text_bounds;
    assert!(usize::try_from(bounds.left).unwrap() <= lit[0]);
    assert!(*lit.last().unwrap() < usize::try_from(bounds.right).unwrap());
    let plain = title_layout(&plain("HHH"), SIZE).unwrap().text_bounds;
    assert!(bounds.right - bounds.left > plain.right - plain.left + 15);
}

/// At rest every preset shows the plain title, and on the way it does not.
/// One sheet for each preset, to look at. Set `KINEWRIGHT_TEXT_MOVE_STRIPS` to
/// a directory to write them.
#[test]
fn presets_draw_every_frame_of_a_name_and_a_two_line_title() {
    let name = Title {
        text: "Maya Chen".to_owned(),
        font_size_token: 4,
        position: kinewright_core::TitlePosition::LowerThird,
        alignment: TitleAlignment::Left,
        background_scrim: false,
        ..Title::default()
    };
    let two_lines = Title {
        text: "The long way home\nA film in three parts".to_owned(),
        font_size_token: 2,
        background_scrim: false,
        ..Title::default()
    };
    let fps = kinewright_core::Rational::new(30, 1).unwrap();
    let directory = std::env::var_os("KINEWRIGHT_TEXT_MOVE_STRIPS");
    let frames: &[i64] = if directory.is_some() {
        &[0, 3, 6, 9, 13, 18, 24, 32, 45, 51, 56, 59]
    } else {
        &[]
    };
    // Long enough for the slowest preset to rest on both titles.
    let length = TimeCode(150);
    for preset in TextMovePreset::ALL {
        let ready = preset.entrance(fps);
        let mut cells = Vec::new();
        for title in [&name, &two_lines] {
            let mut title = moving(title, ready);
            title.lettering.as_mut().unwrap().exit = Some(preset.exit(fps));
            let plain = Title {
                lettering: None,
                ..title.clone()
            };
            let full = raster(&plain, 0, SIZE);
            cells.extend(frames.iter().map(|&at| raster(&title, at, SIZE)));
            let draw = |at| {
                let shown = title.evaluated_at(TimeCode(at), length);
                TitleRasterizer::new().rasterize(&shown, SIZE).unwrap()
            };
            let rest = title.text_at_rest(length, SIZE).unwrap();
            assert!(rest.clone().count() > 10, "{preset:?} {rest:?}");
            for at in [*rest.start(), (rest.start() + rest.end()) / 2, *rest.end()] {
                assert_eq!(draw(at).rgba, full.rgba, "{preset:?} rests at {at}");
            }
            let ink = |frame: &FrameTexture| -> u64 {
                let pixels = frame.rgba.as_chunks::<4>().0.iter();
                pixels.map(|pixel| u64::from(pixel[3])).sum()
            };
            for at in [rest.start() / 2, 149 - (149 - rest.end()) / 2] {
                let (way, whole) = (ink(&draw(at)), ink(&full));
                assert!(
                    way > whole / 20,
                    "{preset:?} draws at {at}: {way} of {whole}"
                );
                assert_ne!(draw(at).rgba, full.rgba, "{preset:?} moves at {at}");
            }
            assert_eq!(ink(&draw(0)), 0, "{preset:?} starts with nothing");
        }
        if let Some(directory) = &directory {
            write_sheet(std::path::Path::new(directory), preset, &cells);
        }
    }
}

/// Frames six across on a dark ground, as a PPM picture.
fn write_sheet(directory: &std::path::Path, preset: TextMovePreset, cells: &[FrameTexture]) {
    const ACROSS: usize = 6;
    let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
    let rows = cells.len().div_ceil(ACROSS);
    let mut sheet = format!("P6\n{} {}\n255\n", width * ACROSS, height * rows).into_bytes();
    let header = sheet.len();
    sheet.resize(header + width * ACROSS * height * rows * 3, 0);
    for (index, cell) in cells.iter().enumerate() {
        let (left, top) = (index % ACROSS * width, index / ACROSS * height);
        for (place, pixel) in cell.rgba.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (place % width, place / width);
            let ground = if x == 0 || y == 0 {
                [70, 80, 92]
            } else {
                [24, 30, 38]
            };
            let alpha = u32::from(pixel[3]);
            let at = header + ((top + y) * width * ACROSS + left + x) * 3;
            for channel in 0..3 {
                let mixed = u32::from(pixel[channel]) * alpha + ground[channel] * (255 - alpha);
                sheet[at + channel] = u8::try_from(mixed / 255).unwrap();
            }
        }
    }
    let name = format!("{preset:?}.ppm").to_lowercase();
    std::fs::write(directory.join(name), sheet).unwrap();
}
