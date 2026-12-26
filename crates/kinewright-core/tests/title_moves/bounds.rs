//! Moves whose length depends on how the text was laid out, and what the
//! letters of a title touch.

use ab_glyph::{Font, PxScale, ScaleFont};
use unicode_segmentation::UnicodeSegmentation;

use super::*;

const WIDE: (u32, u32) = (1_920, 1_080);
const TALL: (u32, u32) = (1_080, 1_920);
const SMALL: (u32, u32) = (405, 720);

fn line_move(order: TextOrder) -> TextMove {
    TextMove {
        unit: TextUnit::Line,
        order,
        delay_hundredths: 200,
        ..rise()
    }
}

fn both_ways(mut title: Title, text_move: TextMove) -> Title {
    title.lettering = Some(Box::new(Lettering {
        entrance: Some(text_move),
        exit: Some(text_move),
        ..Lettering::default()
    }));
    title
}

fn pieces_at(title: &Title, at: i64, duration: i64, size: (u32, u32)) -> Option<Vec<TextPiece>> {
    let shown = title.evaluated_at(TimeCode(at), TimeCode(duration));
    let layout = title_layout(&shown, size).unwrap();
    shown.text_pieces(&layout.lines)
}

/// One grapheme of 41 characters.
fn family() -> String {
    format!("{}\u{1F469}", "\u{1F469}\u{200D}".repeat(20))
}

#[test]
fn a_plain_social_caption_keeps_its_original_wrap() {
    let plain = CaptionPreset::Social.title("#VancouverCanada🇨🇦");
    let layout = title_layout(&plain, TALL).unwrap();
    assert_eq!(layout.lines, ["#VancouverCanada🇨", "🇦"]);
    assert_eq!(layout.font_pixels, 96);
}

#[test]
fn a_cut_and_the_still_frame_cache_keep_an_animated_captions_line_breaks() {
    let text = "#VancouverCanada🇨🇦";
    let mut doc = plain(text, 60);
    let ClipContent::Title(caption) = &mut doc.tracks[0].clips[0].content else {
        unreachable!()
    };
    *caption = CaptionPreset::Social.title(text);
    apply(
        &mut doc,
        [animate(TitleAnimation::Entrance(Some(line_move(
            TextOrder::Forwards,
        ))))],
    );
    let expected = ["#VancouverCanada", "🇨🇦"];
    let layout = |caption: &Title| title_layout(caption, TALL).unwrap().lines;
    for at in 0..60 {
        let shown = title(&doc).evaluated_at(TimeCode(at), TimeCode(60));
        assert_eq!(layout(&shown), expected, "frame {at}");
        assert_eq!(layout(&shown.settled(TALL)), expected, "cached frame {at}");
    }
    apply(
        &mut doc,
        [Operation::SplitClip {
            clip: TITLE,
            at: TimeCode(40),
        }],
    );
    let saved = serde_json::to_string(&doc).unwrap();
    let mut reopened: Document = serde_json::from_str(&saved).unwrap();
    reopened.validate().unwrap();
    let (right, tail) = titles(&reopened).nth(1).unwrap();
    assert_eq!(tail.lettering, Some(Box::default()));
    assert!(pieces_at(tail, 0, 20, TALL).is_none());
    assert_eq!(layout(tail), expected);
    assert_eq!(
        layout(&tail.evaluated_at(TimeCode(0), TimeCode(20))),
        expected
    );
    let clip = right.id;
    let range = right.source_range.clone();
    for op in [
        Operation::TrimClip {
            clip,
            new_source: range.start..TimeCode(range.end.0 - 1),
        },
        Operation::SetTitleParam {
            clip,
            name: "letter_spacing".into(),
            value: ParamValue::Integer(0),
        },
        Operation::SetTitleAnimation {
            clip,
            animation: TitleAnimation::Exit(None),
        },
    ] {
        apply(&mut reopened, [op]);
        let tail = reopened.clip(clip).unwrap().content.title().unwrap();
        assert_eq!(layout(tail), expected);
    }
    for movement in [Some(rise()), None] {
        apply(
            &mut reopened,
            [Operation::SetTitleAnimation {
                clip,
                animation: TitleAnimation::Entrance(movement),
            }],
        );
    }
    let plain = reopened.clip(clip).unwrap().content.title().unwrap();
    assert!(plain.lettering.is_none());
    assert_eq!(layout(plain), ["#VancouverCanada🇨", "🇦"]);
}

#[test]
fn wrapping_animated_captions_never_breaks_a_letter() {
    let flags = "\u{1F1E8}\u{1F1E6}".repeat(30);
    let accents = "e\u{301}".repeat(60);
    for text in [family(), flags, accents] {
        for before in 0..4 {
            let text = format!("{}{text}", "i".repeat(before));
            for size in [WIDE, TALL, SMALL] {
                let caption = both_ways(CaptionPreset::Social.title(&text), rise());
                let layout = title_layout(&caption, size).unwrap();
                let laid_out: Vec<_> = layout
                    .lines
                    .iter()
                    .flat_map(|l| l.graphemes(true))
                    .collect();
                let letters: Vec<_> = text.graphemes(true).collect();
                assert_eq!(laid_out, letters, "{size:?} {:?}", layout.lines);
            }
        }
    }
}

/// The one letter of the text is one line, so the line's move is not cut off.
#[test]
fn a_letter_of_many_characters_moves_as_one_line() {
    let title = both_ways(
        CaptionPreset::Social.title(family()),
        line_move(TextOrder::Forwards),
    );
    for at in 0..6 {
        assert_eq!(pieces_at(&title, at, 40, TALL).unwrap().len(), 1);
    }
    assert_eq!(title.text_at_rest(TimeCode(40), TALL), Some(6..=33));
    assert!(pieces_at(&title, 6, 40, TALL).is_none());
}

/// A caption on one line rests after one line's move, though a smaller picture
/// may wrap it over more.
#[test]
fn a_wrapped_caption_rests_as_soon_as_its_lines_have_landed() {
    let title = both_ways(
        CaptionPreset::Social.title("Hello world today"),
        line_move(TextOrder::Forwards),
    );
    assert_eq!(title_layout(&title, WIDE).unwrap().lines.len(), 1);
    assert_eq!(title.text_at_rest(TimeCode(30), WIDE), Some(6..=23));
    let still = |at| {
        let shown = title.evaluated_at(TimeCode(at), TimeCode(30));
        shown.settled(WIDE)
    };
    let plain = CaptionPreset::Social.title("Hello world today");
    for at in 0..30 {
        let rests = (6..=23).contains(&at);
        assert_eq!(pieces_at(&title, at, 30, WIDE).is_none(), rests, "{at}");
        assert_eq!(still(at) == plain, rests, "{at}");
    }
}

/// What a cut stores is right for a picture of any size: a move that has ended
/// in one picture may still run in another.
#[test]
fn a_cut_keeps_a_move_that_may_still_run_in_another_picture() {
    let text = "One caption that wraps over a few lines here";
    for order in [
        TextOrder::Forwards,
        TextOrder::Backwards,
        TextOrder::FromCenter,
    ] {
        let mut document = plain("x", 60);
        let caption = both_ways(CaptionPreset::Social.title(text), line_move(order));
        document.tracks[0].clips[0].content = ClipContent::Title(caption.clone());
        document.validate().unwrap();
        let lines = [WIDE, TALL, SMALL].map(|size| title_layout(&caption, size).unwrap().lines);
        assert!(lines[0].len() < lines[1].len(), "{lines:?}");
        let uncut = [WIDE, TALL, SMALL].map(|size| {
            let frames = (0..60).step_by(3);
            (
                size,
                frames
                    .map(|at| pieces_at(&caption, at, 60, size))
                    .collect::<Vec<_>>(),
            )
        });
        // Inside both moves, where they end in one picture only, and between.
        for at in [4, 10, 20, 31, 45, 56] {
            let mut cut = document.clone();
            Operation::SplitClip {
                clip: TITLE,
                at: TimeCode(at),
            }
            .apply(&mut cut)
            .unwrap();
            if at == 20 {
                let (_, right) = titles(&cut).nth(1).unwrap();
                let held = right.lettering.as_ref().unwrap();
                assert!(held.entrance.is_some(), "all have landed, but not surely");
            }
            for (size, uncut) in &uncut {
                for (frame, before) in (0..60).step_by(3).zip(uncut) {
                    let (clip, title) = titles(&cut).nth(usize::from(frame >= at)).unwrap();
                    let local = frame - clip.timeline_start.0;
                    let length = clip.source_range.end.0 - clip.source_range.start.0;
                    let shown = pieces_at(title, local, length, *size);
                    assert_eq!(&shown, before, "{size:?} cut at {at}, frame {frame}");
                }
            }
        }
    }
}

#[test]
fn a_word_broken_over_lines_moves_at_one_time_from_the_center_too() {
    let mut title = CaptionPreset::Social.title(format!("{} a b", "W".repeat(40)));
    title.lettering = Some(Box::new(Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Word,
            order: TextOrder::FromCenter,
            ..rise()
        }),
        ..Lettering::default()
    }));
    let layout = title_layout(&title, WIDE).unwrap();
    assert!(
        layout.lines.last().unwrap().ends_with("W a b"),
        "{layout:?}"
    );
    let shown = pieces_at(&title, 3, 90, WIDE).unwrap();
    let opacity: Vec<_> = shown.iter().map(|p| p.pose.unwrap().opacity).collect();
    let word = &opacity[..layout.lines.len()];
    assert!(
        word.iter().all(|value| (value - word[0]).abs() < 1e-6),
        "{opacity:?}"
    );
}

#[test]
fn hidden_frames_without_a_move_are_refused() {
    let document = plain("One", 40);
    let hidden = Lettering {
        hidden_before: TimeCode(10),
        ..Lettering::default()
    };
    let title = Title {
        text: "One".into(),
        lettering: Some(Box::new(hidden)),
        ..Title::default()
    };
    let add = Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(50),
        duration: TimeCode(40),
        title: title.clone(),
    };
    let mut after = document.clone();
    assert!(add.apply(&mut after).is_err());
    assert_eq!(after, document);
    let mut loaded = document;
    loaded.tracks[0].clips[0].content = ClipContent::Title(title);
    assert!(loaded.validate().is_err());
}

#[test]
fn the_schema_states_the_limits_and_defaults_of_a_move() {
    let schema = serde_json::to_value(schemars::schema_for!(TextMove)).unwrap();
    let defaults: TextOffsets = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults, TextOffsets::REST);
    let found = |name: &str| {
        let fields = [
            &schema["properties"],
            &schema["$defs"]["TextOffsets"]["properties"],
        ];
        let field = fields.into_iter().find_map(|fields| fields.get(name));
        field
            .unwrap_or_else(|| panic!("no {name} in {schema}"))
            .clone()
    };
    let rest = |name: &str| match name {
        "scale_percent" | "opacity_percent" => Some(100),
        "delay_hundredths" | "length_frames" => None,
        _ => Some(0),
    };
    for (name, range) in TEXT_MOVE_LIMITS {
        let field = found(name);
        assert_eq!(field["minimum"], *range.start(), "{name}");
        assert_eq!(field["maximum"], *range.end(), "{name}");
        if let Some(rest) = rest(name) {
            assert_eq!(field["default"], rest, "{name}");
        }
    }
}

/// Letters whose own width is less than what the tightest spacing takes away.
#[test]
fn tight_narrow_letters_stay_in_their_block() {
    let font = title_font(false);
    let scaled = font.as_scaled(PxScale::from(1_000.0));
    let advance = |character| scaled.h_advance(font.glyph_id(character));
    // No wider than the spacing takes away, so a line of them runs backwards.
    assert!(advance('\u{200B}') < 1.0);
    for (text, narrow) in [
        ("\u{301}".repeat(20) + "a", '\u{301}'),
        ("\u{200B}".repeat(20) + "a", '\u{200B}'),
        ("'".repeat(20) + "a", '\''),
        ("i".repeat(20), 'i'),
        ("a".repeat(5), 'a'),
    ] {
        for alignment in [
            TitleAlignment::Left,
            TitleAlignment::Center,
            TitleAlignment::Right,
        ] {
            for keys in [None, Some(spacing(&[(0, 100), (10, -200)]))] {
                let title = Title {
                    text: text.as_str().into(),
                    alignment,
                    lettering: Some(Box::new(Lettering {
                        spacing: -200,
                        spacing_curve: keys,
                        ..Lettering::default()
                    })),
                    ..Title::default()
                };
                let shown = title.evaluated_at(TimeCode(10), TimeCode(20));
                assert_eq!(shown.letter_spacing_at(TimeCode(0)), -200);
                let layout = title_layout(&shown, WIDE).unwrap();
                assert_eq!(title_layout(&title, WIDE).unwrap(), layout);
                let drawn = title_pieces(&shown, &layout, WIDE.0);
                let drawn = drawn.iter().flat_map(|piece| &piece.glyphs);
                for glyph in drawn.map(TitleGlyph::bounds) {
                    let block = layout.visual_bounds;
                    assert!(
                        block.left <= glyph.left && glyph.right <= block.right,
                        "{narrow:?} {alignment:?}: {glyph:?} in {block:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn an_empty_field_has_no_letters_to_wait_for() {
    let document = fixture("  ", 30);
    let mut title = title(&document).clone();
    assert_eq!(title.text_at_rest(TimeCode(30), WIDE), Some(0..=29));
    title.set_text("A".to_owned());
    assert_eq!(title.text_at_rest(TimeCode(30), WIDE), Some(6..=23));
}
