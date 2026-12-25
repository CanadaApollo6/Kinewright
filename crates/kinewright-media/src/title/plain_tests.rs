//! Titles without a move or letter spacing keep the pixels they had before
//! either existed.

use kinewright_core::{CaptionPreset, Title, TitleAlignment, TitlePosition};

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
