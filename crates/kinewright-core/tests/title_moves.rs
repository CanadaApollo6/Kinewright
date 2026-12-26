//! Titles that arrive and leave letter by letter, and their letter spacing.

use kinewright_core::{
    undo::{History, RetentionPolicy, RoleBounds},
    *,
};

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle;

#[path = "title_moves/bounds.rs"]
mod bounds;
#[path = "title_moves/edges.rs"]
mod edges;

const TITLE: ClipId = ClipId(1);

fn rise() -> TextMove {
    TextMove {
        unit: TextUnit::Letter,
        order: TextOrder::Forwards,
        delay_hundredths: 150,
        length_frames: 6,
        offsets: TextOffsets {
            y_hundredths: 70,
            opacity_percent: 0,
            ..TextOffsets::REST
        },
        easing: KeyframeInterpolation::Linear,
    }
}

fn animate(animation: TitleAnimation) -> Operation {
    Operation::SetTitleAnimation {
        clip: TITLE,
        animation,
    }
}

fn apply(document: &mut Document, operations: impl IntoIterator<Item = Operation>) {
    for operation in operations {
        operation.apply_with_history_oracle(document).unwrap();
    }
}

/// A title at frame 0 with an entrance and an exit.
fn fixture(text: &str, frames: i64) -> Document {
    let mut document = plain(text, frames);
    apply(
        &mut document,
        [
            animate(TitleAnimation::Entrance(Some(rise()))),
            animate(TitleAnimation::Exit(Some(rise()))),
        ],
    );
    document
}

fn plain(text: &str, frames: i64) -> Document {
    let mut document = Document::default();
    apply(
        &mut document,
        [
            Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            },
            Operation::AddTitle {
                track: TrackId(1),
                at: TimeCode::ZERO,
                duration: TimeCode(frames),
                title: Title {
                    text: text.into(),
                    ..Title::default()
                },
            },
        ],
    );
    document
}

fn titles(document: &Document) -> impl Iterator<Item = (&Clip, &Title)> {
    let clips = document.tracks.iter().flat_map(|track| &track.clips);
    clips.filter_map(|clip| Some((clip, clip.content.title()?)))
}

fn title(document: &Document) -> &Title {
    titles(document).next().unwrap().1
}

fn lines(title: &Title) -> Vec<String> {
    title_layout(title, (1_920, 1_080)).unwrap().lines
}

/// The pieces that show at a frame, or `None` at rest.
fn pieces(title: &Title, at: i64, duration: i64) -> Option<Vec<TextPiece>> {
    title
        .evaluated_at(TimeCode(at), TimeCode(duration))
        .text_pieces(&lines(title))
}

#[derive(Debug, Clone, PartialEq)]
enum Shown {
    Nothing,
    AtRest,
    Moving(Vec<TextPiece>),
}

/// What every frame of a timeline shows.
fn picture(document: &Document, frames: i64) -> Vec<Shown> {
    let at = |frame: i64| {
        for (clip, title) in titles(document) {
            let local = frame - clip.timeline_start.0;
            let length = clip.source_range.end.0 - clip.source_range.start.0;
            if (0..length).contains(&local) {
                return pieces(title, local, length).map_or(Shown::AtRest, Shown::Moving);
            }
        }
        Shown::Nothing
    };
    (0..frames).map(at).collect()
}

fn opacities(title: &Title, at: i64, duration: i64) -> Vec<f32> {
    pieces(title, at, duration)
        .unwrap()
        .iter()
        .map(|piece| piece.pose.map_or(1.0, |pose| pose.opacity))
        .collect()
}

#[test]
fn letters_follow_one_another_in_and_out() {
    let document = fixture("abc", 40);
    let title = title(&document);
    assert_eq!(opacities(title, 0, 40), [0.0, 0.0, 0.0]);
    assert_eq!(opacities(title, 3, 40), [0.5, 0.25, 0.0]);
    // Two delays of 1.5 frames and a length of 6: at rest from frame 9.
    assert!(pieces(title, 8, 40).is_some());
    for at in 9..=30 {
        assert_eq!(
            title.evaluated_at(TimeCode(at), TimeCode(40)),
            Title {
                lettering: None,
                ..title.clone()
            },
            "frame {at} is the plain title"
        );
    }
    assert_eq!(
        title.text_at_rest(TimeCode(40), (1_920, 1_080)),
        Some(9..=30)
    );
    // The first letter leaves first and the last one is gone at the end.
    assert_eq!(opacities(title, 36, 40), [0.0, 0.25, 0.5]);
    assert_eq!(opacities(title, 39, 40), [0.0, 0.0, 0.0]);
}

#[test]
fn units_hold_letters_words_and_lines_together() {
    let family = "\u{1F469}\u{200D}\u{1F467}";
    let text = format!("e\u{301}a {family}\n\nשלום x");
    let title = |unit, order| Title {
        text: text.as_str().into(),
        lettering: Some(Box::new(Lettering {
            entrance: Some(TextMove {
                unit,
                order,
                ..rise()
            }),
            ..Lettering::default()
        })),
        ..Title::default()
    };
    let places = |unit| -> Vec<(usize, std::ops::Range<usize>)> {
        pieces(&title(unit, TextOrder::Forwards), 0, 90)
            .unwrap()
            .into_iter()
            .map(|piece| (piece.line, piece.characters))
            .collect()
    };
    assert_eq!(
        places(TextUnit::Letter),
        [
            (0, 0..2),
            (0, 2..3),
            (0, 4..7),
            (2, 0..1),
            (2, 1..2),
            (2, 2..3),
            (2, 3..4),
            (2, 5..6)
        ]
    );
    assert_eq!(
        places(TextUnit::Word),
        [(0, 0..3), (0, 4..7), (2, 0..4), (2, 5..6)]
    );
    assert_eq!(places(TextUnit::Line), [(0, 0..7), (2, 0..6)]);

    let shown = |order| opacities(&title(TextUnit::Letter, order), 3, 90);
    let forwards = shown(TextOrder::Forwards);
    let mut backwards = shown(TextOrder::Backwards);
    backwards.reverse();
    assert_eq!(forwards, backwards);
    // Each line starts from its own middle letter.
    assert_eq!(
        shown(TextOrder::FromCenter),
        [0.25, 0.5, 0.25, 0.0, 0.25, 0.5, 0.25, 0.0]
    );
}

#[test]
fn a_word_broken_over_lines_moves_at_one_time() {
    let mut title = CaptionPreset::Social.title("W".repeat(40));
    title.set_text(format!("{} end", "W".repeat(40)));
    title.lettering = Some(Box::new(Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Word,
            ..rise()
        }),
        ..Lettering::default()
    }));
    let shown = pieces(&title, 3, 90).unwrap();
    let opacity: Vec<_> = shown.iter().map(|p| p.pose.unwrap().opacity).collect();
    assert!(shown.len() > 2, "{shown:?}");
    let (end, word) = opacity.split_last().unwrap();
    assert!(word.iter().all(|value| (value - 0.5).abs() < 1e-6));
    assert!((end - 0.25).abs() < 1e-6);
}

#[test]
fn long_text_plays_faster_and_still_arrives() {
    let document = fixture("abc", 40);
    for (letters, frames) in [(1, 40), (60, 40), (500, 40), (500, 3), (3, 2), (9, 1)] {
        let mut title = title(&document).clone();
        let line = |rest: usize| "m".repeat(rest.min(60));
        let text: Vec<_> = (0..letters)
            .step_by(60)
            .map(|at| line(letters - at))
            .collect();
        title.set_text(text.join("\n"));
        let rest = (0..frames).filter(|at| pieces(&title, *at, frames).is_none());
        assert!(rest.count() >= 1, "{letters} letters in {frames} frames");
        if frames > 2 {
            let gone = vec![0.0; letters];
            assert_eq!(opacities(&title, 0, frames), gone);
            assert_eq!(opacities(&title, frames - 1, frames), gone);
        }
    }
}

#[test]
fn trims_keep_both_moves_whole() {
    let source = fixture("abcdef", 60);
    for range in [10..60, 0..45, 20..52] {
        let mut document = source.clone();
        apply(
            &mut document,
            [Operation::TrimClip {
                clip: TITLE,
                new_source: TimeCode(range.start)..TimeCode(range.end),
            }],
        );
        let length = range.end - range.start;
        assert_eq!(title(&document), title(&source));
        let (short, long) = (title(&document), title(&source));
        for at in 0..12 {
            assert_eq!(pieces(short, at, length), pieces(long, at, 60));
            assert_eq!(
                pieces(short, length - 1 - at, length),
                pieces(long, 59 - at, 60)
            );
        }
    }
}

/// Every split, at every frame, with moves that fit and moves that were sped
/// up, then split again.
#[test]
fn a_split_title_shows_what_it_showed_before() {
    for frames in [12, 21, 28, 40] {
        let whole = fixture("abcdef", frames);
        let before = picture(&whole, frames);
        for at in 1..frames {
            let mut document = whole.clone();
            let split = |clip, at| Operation::SplitClip {
                clip,
                at: TimeCode(at),
            };
            split(TITLE, at).apply(&mut document).unwrap();
            assert_eq!(picture(&document, frames), before, "{frames} cut at {at}");
            if at > 5 {
                split(TITLE, at - 5).apply(&mut document).unwrap();
                assert_eq!(picture(&document, frames), before);
            }
        }
    }
}

#[test]
fn a_cut_drops_the_moves_it_removed() {
    let mut document = fixture("abc", 40);
    apply(
        &mut document,
        [Operation::SplitClip {
            clip: TITLE,
            at: TimeCode(20),
        }],
    );
    let halves: Vec<_> = titles(&document)
        .map(|(_, title)| title.lettering.as_deref().cloned().unwrap())
        .collect();
    assert_eq!(
        halves,
        [
            Lettering {
                entrance: Some(rise()),
                ..Lettering::default()
            },
            Lettering {
                exit: Some(rise()),
                ..Lettering::default()
            }
        ]
    );

    // A move chosen for a piece cut part-way through plays from its start.
    let mut document = fixture("abc", 40);
    apply(
        &mut document,
        [Operation::SplitClip {
            clip: TITLE,
            at: TimeCode(4),
        }],
    );
    let (right, cut) = titles(&document).nth(1).unwrap();
    assert_eq!(cut.lettering.as_ref().unwrap().hidden_before, TimeCode(4));
    let clip = right.id;
    apply(
        &mut document,
        [Operation::SetTitleAnimation {
            clip,
            animation: TitleAnimation::Entrance(Some(rise())),
        }],
    );
    let (_, whole) = titles(&document).nth(1).unwrap();
    assert_eq!(opacities(whole, 0, 36), [0.0, 0.0, 0.0]);
}

#[test]
fn bad_moves_are_refused_in_the_edit_and_on_load() {
    let document = plain("One", 40);
    let refuse = |animation| {
        let mut after = document.clone();
        let error = animate(animation).apply(&mut after).unwrap_err();
        assert_eq!(after, document);
        assert!(matches!(error, OpError::TitleParamOutOfRange { .. }));
    };
    let offsets = |change: fn(&mut TextOffsets)| {
        let mut bad = rise();
        change(&mut bad.offsets);
        TitleAnimation::Exit(Some(bad))
    };
    refuse(TitleAnimation::Entrance(Some(TextMove {
        length_frames: 0,
        ..rise()
    })));
    refuse(TitleAnimation::Entrance(Some(TextMove {
        delay_hundredths: -1,
        ..rise()
    })));
    refuse(offsets(|o| o.x_hundredths = 2_001));
    refuse(offsets(|o| o.y_hundredths = -2_001));
    refuse(offsets(|o| o.scale_percent = -1));
    refuse(offsets(|o| o.rotation_centidegrees = 72_001));
    refuse(offsets(|o| o.opacity_percent = 101));
    refuse(offsets(|o| o.spread_percent = -101));
    refuse(TitleAnimation::LetterSpacing(Some(spacing(&[(0, 1_001)]))));

    let mut loaded = fixture("One", 40);
    loaded.validate().unwrap();
    let ClipContent::Title(title) = &mut loaded.tracks[0].clips[0].content else {
        panic!("expected a title");
    };
    title.lettering.as_mut().unwrap().hidden_after = TimeCode(-1);
    assert!(loaded.validate().is_err());
}

#[test]
fn an_old_title_saves_unchanged_and_a_move_is_one_undo() {
    let before = plain("Lower third", 40);
    let saved = serde_json::to_string(&before).unwrap();
    assert!(!saved.contains("lettering"));
    let reopened: Document = serde_json::from_str(&saved).unwrap();
    assert_eq!(serde_json::to_string(&reopened).unwrap(), saved);
    let old = title(&reopened);
    assert_eq!(&old.evaluated_at(TimeCode(5), TimeCode(40)), old);

    let mut history =
        History::new(before.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    let entrance = animate(TitleAnimation::Entrance(Some(rise())));
    history.execute(Command::Do(entrance)).unwrap();
    let after = history.document().clone();
    let animated = serde_json::to_string(after.as_ref()).unwrap();
    let reopened: Document = serde_json::from_str(&animated).unwrap();
    assert_eq!(&reopened, after.as_ref());
    history.execute(Command::Undo).unwrap();
    assert_eq!(*history.document().as_ref(), before);

    let mut cleared = after.as_ref().clone();
    apply(&mut cleared, [animate(TitleAnimation::Entrance(None))]);
    assert_eq!(cleared, before, "an empty pair of moves is not kept");
}

fn spacing(keys: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: keys
            .iter()
            .map(|&(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

#[test]
fn letter_spacing_keys_leave_the_layout_still() {
    let mut document = plain("Wide words", 40);
    apply(
        &mut document,
        [animate(TitleAnimation::LetterSpacing(Some(spacing(&[
            (0, 400),
            (20, 0),
        ]))))],
    );
    let source = title(&document);
    let at = |frame| source.evaluated_at(TimeCode(frame), TimeCode(40));
    assert_eq!(at(10).letter_spacing_at(TimeCode::ZERO), 200);
    assert_eq!(at(25), at(39), "equal spacing shares one raster");
    let size = (1_920, 1_080);
    let widest = title_layout(&at(0), size).unwrap();
    for frame in [7, 20, 39] {
        assert_eq!(title_layout(&at(frame), size).unwrap(), widest);
    }
    let plain = title_layout(title(&plain("Wide words", 40)), size).unwrap();
    // Nine gaps of 0.4 of a 64 pixel font.
    let extra = widest.text_bounds.right
        - widest.text_bounds.left
        - (plain.text_bounds.right - plain.text_bounds.left);
    assert!((229..=232).contains(&extra), "{extra}");

    // A trim keeps the keys on their frames.
    let evaluated = at(12);
    apply(
        &mut document,
        [Operation::TrimClip {
            clip: TITLE,
            new_source: TimeCode(5)..TimeCode(40),
        }],
    );
    assert_eq!(
        title(&document).evaluated_at(TimeCode(7), TimeCode(35)),
        evaluated
    );
}

#[test]
fn spacing_goes_between_letters_and_never_inside_one() {
    use ab_glyph::{Font, PxScale};

    assert_eq!(
        letter_starts("e\u{301}a b").collect::<Vec<_>>(),
        [0, 2, 3, 4]
    );
    let font = title_font(false).as_scaled(PxScale::from(100.0));
    let width = |text, spacing| title_line_width(&font, text, spacing);
    let added = width("e\u{301}a", 10.0) - width("e\u{301}a", 0.0);
    assert!((added - 10.0).abs() < 0.01, "{added}");
}

#[test]
fn presets_are_recognised_and_valid_at_any_rate() {
    for (numerator, denominator) in [(24, 1), (30_000, 1_001), (60, 1), (240, 1)] {
        let fps = Rational::new(numerator, denominator).unwrap();
        for preset in TextMovePreset::ALL {
            let (entrance, exit) = (preset.entrance(fps), preset.exit(fps));
            assert_eq!(TextMovePreset::of(&entrance), Some(preset));
            assert_eq!(TextMovePreset::of(&exit), Some(preset));
            let mut document = plain("One", 40);
            apply(
                &mut document,
                [
                    animate(TitleAnimation::Entrance(Some(entrance))),
                    animate(TitleAnimation::Exit(Some(exit))),
                ],
            );
        }
    }
    assert_eq!(TextMovePreset::of(&rise()), None);
}

/// Making a shot, showing part of it and breaking it apart cuts the title in
/// the middle of both moves.
#[test]
fn a_shot_broken_apart_mid_move_shows_the_same_letters() {
    let document = fixture("abcdef", 40);
    let whole = picture(&document, 40);
    let mut shot = document.clone();
    apply(
        &mut shot,
        [Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Name".into(),
            clips: vec![TITLE],
        }],
    );
    let holder = shot.tracks[0].clips[0].id;
    apply(
        &mut shot,
        [
            Operation::TrimClip {
                clip: holder,
                new_source: TimeCode(5)..TimeCode(34),
            },
            Operation::BreakComposite {
                clips: vec![holder],
            },
        ],
    );
    let apart = picture(&shot, 40);
    let shows = |shown: &&Shown| **shown != Shown::Nothing;
    let from = apart.iter().take_while(|shown| !shows(shown)).count();
    assert_eq!(apart[from..from + 29], whole[5..34]);
    assert_eq!(apart.iter().filter(shows).count(), 29);
}

#[test]
fn a_pasted_title_keeps_its_letters_moves() {
    let document = fixture("abcdef", 40);
    let copied = CopiedClips::copy(&document, &[TITLE].into()).unwrap();
    let mut other = plain("other", 10);
    let pasted = copied
        .paste(&other, TimeCode(20), ThreePointMode::Overwrite)
        .unwrap();
    apply_batch(&mut other, &pasted.operations).unwrap();
    let arrived = titles(&other).find(|(_, title)| title.text.as_ref() == "abcdef");
    assert_eq!(arrived.unwrap().1, title(&document));
}
