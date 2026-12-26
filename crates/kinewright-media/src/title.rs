use std::sync::Arc;

use kinewright_core::{
    FrameTexture, MediaError, Title, TitlePixelBounds, title_color, title_edge_pixels, title_font,
    title_layout, title_pieces,
};

mod letters;
#[cfg(test)]
mod moving_tests;
#[cfg(test)]
mod plain_tests;

use letters::{Canvas, Ink};

const SCRIM_COLOR: [u8; 4] = [0x05, 0x07, 0x0A, 184];

pub(crate) struct TitleRasterizer;

impl TitleRasterizer {
    /// Load the fonts, so that the first title does not wait for them.
    pub(crate) fn new() -> Self {
        for bold in [false, true] {
            let _ = title_font(bold);
        }
        Self
    }

    /// Rasterize a declarative title to a transparent full-frame RGBA layer.
    #[allow(
        clippy::unused_self,
        reason = "a rasterizer stands for fonts that are loaded"
    )]
    pub(crate) fn rasterize(
        &self,
        title: &Title,
        resolution: (u32, u32),
    ) -> Result<FrameTexture, MediaError> {
        let (width, height) = resolution;
        if width == 0 || height == 0 {
            return Err(MediaError::Backend(
                "title output resolution must be non-zero".to_owned(),
            ));
        }
        let color = title_color(title.color_token)
            .ok_or_else(|| MediaError::Backend("title color token is invalid".to_owned()))?;
        let layout = title_layout(title, resolution)
            .ok_or_else(|| MediaError::Backend("title cannot fit its safe area".to_owned()))?;
        let pixel_count = usize::try_from(width)
            .unwrap_or(usize::MAX)
            .saturating_mul(usize::try_from(height).unwrap_or(usize::MAX));
        let mut rgba = vec![0_u8; pixel_count.saturating_mul(4)];

        if title.background_scrim && !title.text.is_empty() {
            fill_rect(
                &mut rgba,
                resolution,
                (
                    layout.visual_bounds.left,
                    layout.visual_bounds.top,
                    layout.visual_bounds.right,
                    layout.visual_bounds.bottom,
                ),
                SCRIM_COLOR,
            );
        }

        let mut canvas = Canvas {
            rgba: &mut rgba,
            bounds: TitlePixelBounds {
                left: 0,
                top: 0,
                right: i32::try_from(width).unwrap_or(i32::MAX),
                bottom: i32::try_from(height).unwrap_or(i32::MAX),
            },
        };
        let mut ink = Ink::new(color.rgba, title_edge_pixels(title, &layout));
        for piece in title_pieces(title, &layout, width) {
            ink.draw(&mut canvas, piece);
        }

        Ok(FrameTexture {
            width,
            height,
            rgba: Arc::new(rgba),
        })
    }
}

#[allow(clippy::cast_possible_wrap)]
fn fill_rect(rgba: &mut [u8], resolution: (u32, u32), rect: (i32, i32, i32, i32), color: [u8; 4]) {
    let width = resolution.0 as i32;
    let height = resolution.1 as i32;
    let left = rect.0.clamp(0, width);
    let top = rect.1.clamp(0, height);
    let right = rect.2.clamp(left, width);
    let bottom = rect.3.clamp(top, height);
    for y in top..bottom {
        for x in left..right {
            let offset = (usize::try_from(y).unwrap() * usize::try_from(width).unwrap()
                + usize::try_from(x).unwrap())
                * 4;
            rgba[offset..offset + 4].copy_from_slice(&color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{CaptionPreset, TitleAlignment};

    #[test]
    fn same_title_rasterizes_to_identical_pixels() {
        let rasterizer = TitleRasterizer::new();
        let title = Title {
            text: "Deterministic\nTitle".to_owned(),
            ..Title::default()
        };
        let first = rasterizer.rasterize(&title, (320, 180)).unwrap();
        let second = rasterizer.rasterize(&title, (320, 180)).unwrap();
        assert_eq!(first.rgba, second.rgba);
        assert!(
            first
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0)
        );
    }

    #[test]
    fn bold_words_put_down_more_ink() {
        let ink = |font_size_token| -> u64 {
            let title = Title {
                text: "Weight".to_owned(),
                background_scrim: false,
                font_size_token,
                ..Title::default()
            };
            let frame = TitleRasterizer::new().rasterize(&title, (640, 360));
            let pixels = frame.unwrap().rgba;
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u64::from(p[3]))
                .sum()
        };
        assert!(ink(3) * 10 > ink(1) * 11);
    }

    #[test]
    fn vertical_social_caption_pixels_stay_inside_shared_safe_bounds() {
        let rasterizer = TitleRasterizer::new();
        let title = CaptionPreset::Social
            .title("This finished vertical caption wraps inside the delivery safe area");
        let resolution = (1_080, 1_920);
        let layout = title_layout(&title, resolution).unwrap();
        let frame = rasterizer.rasterize(&title, resolution).unwrap();
        let mut rendered = kinewright_core::TitlePixelBounds {
            left: i32::MAX,
            top: i32::MAX,
            right: i32::MIN,
            bottom: i32::MIN,
        };
        for (index, pixel) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] == 0 {
                continue;
            }
            let x = i32::try_from(index % usize::try_from(resolution.0).unwrap()).unwrap();
            let y = i32::try_from(index / usize::try_from(resolution.0).unwrap()).unwrap();
            rendered.left = rendered.left.min(x);
            rendered.top = rendered.top.min(y);
            rendered.right = rendered.right.max(x.saturating_add(1));
            rendered.bottom = rendered.bottom.max(y.saturating_add(1));
        }

        assert!(layout.lines.len() > 1);
        assert!(layout.safe_bounds.contains(rendered));
    }

    const EDGES: [TitleAlignment; 2] = [TitleAlignment::Left, TitleAlignment::Right];

    /// The first and one-past-last inked columns in a band of rows.
    fn ink_columns(frame: &FrameTexture, rows: std::ops::Range<i32>) -> (i32, i32) {
        let width = usize::try_from(frame.width).unwrap();
        let columns = |row: &[u8]| -> Vec<i32> {
            let pixels = row.as_chunks::<4>().0.iter().enumerate();
            pixels
                .filter(|(_, pixel)| pixel[3] > 0)
                .map(|(x, _)| i32::try_from(x).unwrap())
                .collect()
        };
        let inked: Vec<i32> = frame
            .rgba
            .chunks_exact(width * 4)
            .skip(usize::try_from(rows.start).unwrap())
            .take(rows.len())
            .flat_map(columns)
            .collect();
        (
            *inked.iter().min().unwrap(),
            inked.iter().max().unwrap() + 1,
        )
    }

    /// Every line begins and ends with the same upright letter, so its ink
    /// sits equally far from the edge of the line.
    #[test]
    fn aligned_lines_draw_at_the_margin_whatever_the_text() {
        let rasterizer = TitleRasterizer::new();
        let resolution = (1_920, 1_080);
        for (alignment, scrim) in EDGES
            .into_iter()
            .flat_map(|edge| [(edge, false), (edge, true)])
        {
            let mut drawn = Vec::new();
            for text in [
                "HIH",
                "HARRISON SMITH",
                "HANNAH\nH 27 GOALS IN 61 GAMES H\nHIGH",
            ] {
                let title = Title {
                    text: text.to_owned(),
                    position: kinewright_core::TitlePosition::LowerThird,
                    alignment,
                    background_scrim: scrim,
                    ..Title::default()
                };
                let layout = title_layout(&title, resolution).unwrap();
                let mut frame = rasterizer.rasterize(&title, resolution).unwrap();
                let visual = layout.visual_bounds;
                if scrim {
                    assert_eq!(
                        ink_columns(&frame, visual.top..visual.bottom),
                        (visual.left, visual.right),
                        "the scrim fills the block"
                    );
                    // Only the letters are as bright as the title color.
                    let mut rgba = frame.rgba.to_vec();
                    for pixel in rgba.as_chunks_mut::<4>().0 {
                        pixel[3] = if pixel[1] > 0x40 { 255 } else { 0 };
                    }
                    frame.rgba = Arc::new(rgba);
                }
                let height = i32::try_from(layout.line_height_pixels).unwrap();
                for line in 0..i32::try_from(layout.lines.len()).unwrap() {
                    let top = layout.text_bounds.top + line * height;
                    let (left, right) = ink_columns(&frame, top..top + height);
                    assert!(layout.text_bounds.left <= left && right <= layout.text_bounds.right);
                    drawn.push(match alignment {
                        TitleAlignment::Right => right,
                        _ => left,
                    });
                }
                let (edge, margin) = match alignment {
                    TitleAlignment::Right => (visual.right, layout.safe_bounds.right),
                    _ => (visual.left, layout.safe_bounds.left),
                };
                assert_eq!(edge, margin, "{alignment:?} {text:?}");
            }
            let (low, high) = (drawn.iter().min().unwrap(), drawn.iter().max().unwrap());
            // A right-hand line starts at a fraction of a pixel.
            assert!(high - low <= 1, "{alignment:?} scrim={scrim}: {drawn:?}");
        }
    }

    fn ink(frame: &FrameTexture) -> usize {
        let pixels = frame.rgba.as_chunks::<4>().0;
        pixels.iter().filter(|pixel| pixel[3] > 0).count()
    }

    #[test]
    fn words_appear_in_place_without_moving_the_rest() {
        let rasterizer = TitleRasterizer::new();
        let plain = Title {
            text: "One two\nthree".to_owned(),
            background_scrim: false,
            ..Title::default()
        };
        let caption = CaptionPreset::Social.title("One caption that wraps over a few lines here");
        let [left, right] = EDGES.map(|alignment| Title {
            alignment,
            ..plain.clone()
        });
        for title in [plain, left, right, caption] {
            let resolution = (360, 640);
            let show = |words| {
                let title = Title {
                    words_revealed: words,
                    ..title.clone()
                };
                rasterizer.rasterize(&title, resolution).unwrap()
            };
            let full = rasterizer.rasterize(&title, resolution).unwrap();
            let words = u16::try_from(title.word_count()).unwrap();
            assert_eq!(show(words).rgba, full.rgba);
            let mut before = 0;
            for count in 1..=words {
                let shown = show(count);
                assert!(ink(&shown) > before, "word {count} adds ink");
                before = ink(&shown);
                let same = shown
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(full.rgba.as_chunks::<4>().0)
                    .all(|(shown, full)| shown[3] == 0 || shown == full);
                assert!(same, "word {count} of {:?} moved", title.text);
            }
        }
    }

    #[test]
    fn a_title_with_no_words_showing_keeps_only_its_scrim() {
        let rasterizer = TitleRasterizer::new();
        let mut title = Title {
            text: "One two".to_owned(),
            words_revealed: 0,
            background_scrim: false,
            ..Title::default()
        };
        assert_eq!(ink(&rasterizer.rasterize(&title, (320, 180)).unwrap()), 0);
        title.background_scrim = true;
        let hidden = rasterizer.rasterize(&title, (320, 180)).unwrap();
        title.words_revealed = kinewright_core::TITLE_MAX_WORDS;
        let full = rasterizer.rasterize(&title, (320, 180)).unwrap();
        assert_eq!(ink(&hidden), ink(&full), "the scrim covers the full block");
        assert_ne!(hidden.rgba, full.rgba);
    }

    #[test]
    fn a_word_broken_over_lines_appears_whole() {
        let rasterizer = TitleRasterizer::new();
        let mut title =
            CaptionPreset::Social.title("Donaudampfschifffahrtsgesellschaftskapitaen end");
        title.words_revealed = 1;
        let resolution = (180, 320);
        let layout = title_layout(&title, resolution).unwrap();
        let frame = rasterizer.rasterize(&title, resolution).unwrap();
        let rows: Vec<usize> = frame
            .rgba
            .as_chunks::<{ 180 * 4 }>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, row)| row.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0))
            .map(|(index, _)| index)
            .collect();
        assert!(layout.lines.len() > 2, "{:?}", layout.lines);
        let height = rows.last().unwrap() - rows[0];
        assert!(height > usize::try_from(layout.line_height_pixels).unwrap());
    }
}
