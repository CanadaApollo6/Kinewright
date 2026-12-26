//! Titles without a move or letter spacing keep the pixels they had before
//! either existed.

use kinewright_core::{CaptionPreset, Lettering, Title, TitleAlignment, TitlePosition};

use super::TitleRasterizer;

#[test]
fn plain_titles_keep_their_pixels() {
    let mut titles = Vec::new();
    for font_size_token in 0..=6 {
        for (alignment, position) in [
            (TitleAlignment::Left, TitlePosition::LowerThird),
            (TitleAlignment::Center, TitlePosition::Center),
            (TitleAlignment::Right, TitlePosition::Top),
        ] {
            titles.push(Title {
                text: "AVATAR To We\ne\u{301}te\u{301}, fi 27%".to_owned(),
                font_size_token,
                alignment,
                position,
                background_scrim: font_size_token % 2 == 0,
                ..Title::default()
            });
        }
    }
    titles.push(CaptionPreset::Social.title("HI HO HUM and on to the next line of it"));
    let half = Title {
        words_revealed: 2,
        ..titles[4].clone()
    };
    titles.push(half);
    let mut pixels = Vec::new();
    for size in [(640, 360), (405, 720)] {
        for title in &titles {
            let frame = TitleRasterizer::new().rasterize(title, size).unwrap();
            pixels.extend(crate::sha256_bytes(&frame.rgba).into_bytes());
        }
    }
    // Taken from the renderer at 43765a04, before moves were added.
    assert_eq!(
        crate::sha256_bytes(&pixels),
        "779d6f95728be11b4d27479f1a87b9527d8375c111e51c7d6093877f99b7e6bc"
    );
}

/// The dark edge of a caption and letter spacing, which `plain_titles` hardly
/// covers.
#[test]
fn edged_and_spaced_titles_keep_their_pixels() {
    let mut pixels = Vec::new();
    for size in [(640, 360), (405, 720)] {
        for font_size_token in 0..=6 {
            for (alignment, caption_preset, spacing) in [
                (TitleAlignment::Left, Some(CaptionPreset::Social), 0),
                (TitleAlignment::Center, Some(CaptionPreset::Minimal), 0),
                (TitleAlignment::Right, Some(CaptionPreset::Social), 120),
                (TitleAlignment::Center, None, -40),
                (TitleAlignment::Right, None, 300),
            ] {
                let title = Title {
                    text: "AVATAR To We\ne\u{301}te\u{301}, fi 27%".to_owned(),
                    font_size_token,
                    alignment,
                    caption_preset,
                    background_scrim: false,
                    lettering: (spacing != 0).then(|| {
                        Box::new(Lettering {
                            spacing,
                            ..Lettering::default()
                        })
                    }),
                    ..Title::default()
                };
                let frame = TitleRasterizer::new().rasterize(&title, size).unwrap();
                pixels.extend(crate::sha256_bytes(&frame.rgba).into_bytes());
            }
        }
    }
    // Taken from the renderer at fcb3dd99, before each glyph was drawn once.
    assert_eq!(
        crate::sha256_bytes(&pixels),
        "0de85fc3d86e5c32ef7932ad1243cd3c0b25b261cbb1ee642c18c9861df2469f"
    );
}

/// This oversized hashtag used to wrap between the two regional indicators.
#[test]
fn an_existing_social_caption_keeps_its_pixels_at_a_flag_boundary() {
    let title = CaptionPreset::Social.title("#VancouverCanada🇨🇦");
    let size = (1_080, 1_920);
    let frame = TitleRasterizer::new().rasterize(&title, size).unwrap();
    // RGBA from the pre-lettering renderer at 05a5dd11.
    assert_eq!(
        crate::sha256_bytes(&frame.rgba),
        "504a645a975b3638f5992b5d5d2df362e72921a60c7e36a91bc1c90f3e53fd2f"
    );
}
