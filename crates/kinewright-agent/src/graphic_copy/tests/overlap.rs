//! Reports of new words that run into another title.

use kinewright_core::{TitlePosition, title_layout};

use super::*;

const NAME: ClipId = ClipId(1);
const SCORE: ClipId = ClipId(2);
const ROUND: ClipId = ClipId(3);
/// Track 2 is under the three titles and track 6 is over them.
const UNDER: u64 = 2;
const OVER: u64 = 6;
/// The longest name that clears the score, and one that runs into it. In the
/// rendered result card the second one shares 119 pixels with the score.
const FITS: &str = "Vandenberg-Castellanos";
const TOO_LONG: &str = "Featherstonehaugh-Adeyemi";

fn line(text: &str, font_size_token: u8, alignment: TitleAlignment) -> Title {
    Title {
        text: text.to_owned(),
        font_size_token,
        alignment,
        background_scrim: false,
        ..Title::default()
    }
}

fn still(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.to_owned(),
        parameters: parameters
            .iter()
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn add_effect(clip: ClipId, effect: Effect) -> Operation {
    Operation::AddEffect { clip, effect }
}

fn adjustment(track: u64, effect: Effect) -> Operation {
    Operation::AddAdjustmentClip {
        track: TrackId(track),
        timeline_start: TimeCode(0),
        duration: TimeCode(60),
        effects: vec![effect],
    }
}

fn card(resolution: (u32, u32), layers: impl IntoIterator<Item = Operation>) -> Document {
    let mut document = Document {
        resolution,
        ..Document::default()
    };
    let mut operations = vec![
        lane(1, TrackKind::Video, "Main"),
        Operation::AddComposite {
            composite: CARD,
            name: "Match result".to_owned(),
        },
    ];
    let lanes = (UNDER..=OVER).map(|id| lane(id, TrackKind::Video, "Layer"));
    operations.extend(lanes.chain(layers).map(|step| step.inside(CARD)));
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// The winner's row of the result card. The name fades in over 8 frames.
fn result() -> Document {
    use TitleAlignment::{Center, Left};
    let place = |x, y| {
        still(
            1,
            "transform",
            &[("x_basis_points", x), ("y_basis_points", y)],
        )
    };
    let name = Title {
        fade_in_frames: TimeCode(8),
        ..line("Surname", 2, Left)
    };
    let round = Title {
        position: TitlePosition::Top,
        ..line("Round", 1, Left)
    };
    card(
        (1_280, 720),
        [
            words(3, 0, 60, name),
            words(4, 0, 60, line("0", 2, Center)),
            words(5, 0, 60, round),
            add_effect(NAME, place(219, 181)),
            add_effect(SCORE, place(1_625, 0)),
        ],
    )
}

fn title(document: &mut Document, id: ClipId) -> &mut Title {
    match &mut layer(document, id).content {
        ClipContent::Title(title) => title,
        _ => panic!("layer {id} is a title"),
    }
}

fn pairs(document: &Document, changes: &[Field]) -> Vec<(ClipId, ClipId)> {
    let plan = copy(document, "Copy", changes).unwrap();
    plan.text_overlaps
        .iter()
        .map(|overlap| (overlap.first, overlap.second))
        .collect()
}

#[test]
fn a_name_that_reaches_a_fixed_score_is_reported_and_still_placed() {
    let mut document = result();
    choose(&mut document, &[(NAME, "Winner surname")]);
    assert!(pairs(&document, &[title_text(NAME, FITS)]).is_empty());

    let plan = copy(&document, "Copy", &[title_text(NAME, TOO_LONG)]).unwrap();
    assert_eq!(
        plan.text_overlaps,
        [TextOverlap {
            first: NAME,
            second: SCORE,
            first_label: "Winner surname".to_owned(),
            second_label: "Layer 2".to_owned(),
            at: TimeCode(7),
        }]
    );
    let after = applied(&document, &plan);
    title(&mut document, NAME).text = TOO_LONG.to_owned();
    assert_eq!(look(&after, plan.composite), look(&document, CARD));
}

#[test]
fn the_first_still_frame_is_checked_at_every_length() {
    let mut document = result();
    let leaves = effect(2, "transform", "x_percent", &[(50, 0), (59, -100)]);
    add_effect(NAME, leaves)
        .inside(CARD)
        .apply(&mut document)
        .unwrap();
    let changes = [title_text(NAME, TOO_LONG)];
    let hold = hold_with_fields(document.composite(CARD).unwrap(), &changes).unwrap();
    assert_eq!((hold.start, hold.end), (TimeCode(7), TimeCode(50)));
    for duration in [hold.minimum_duration, TimeCode(60), TimeCode(100)] {
        let at = TimeCode(100);
        let plan = plan(&document, CARD, "Copy", at, None, &changes, Some(duration)).unwrap();
        assert_eq!(plan.duration, duration);
        assert_eq!(plan.text_overlaps.len(), 1);
        assert_eq!(plan.text_overlaps[0].at, hold.start);
    }
}

#[test]
fn an_overlap_in_the_original_is_reported_only_when_it_grows() {
    let mut document = result();
    title(&mut document, NAME).text = TOO_LONG.to_owned();
    for unchanged in [
        vec![],
        fields(&document, CARD).unwrap(),
        vec![title_text(ROUND, "Semifinal two")],
        vec![title_text(NAME, FITS)],
        vec![title_text(NAME, " ")],
    ] {
        assert!(pairs(&document, &unchanged).is_empty(), "{unchanged:?}");
    }
    let wider = title_text(SCORE, "10");
    assert_eq!(pairs(&document, &[wider]), [(NAME, SCORE)]);
}

#[test]
fn every_pair_is_listed_once_in_layer_order() {
    let mut document = result();
    title(&mut document, ROUND).position = TitlePosition::Center;
    document.composites[0].tracks.reverse();
    let round = "Quarterfinal two, played over two days on the outer courts";
    let changes = [title_text(ROUND, round), title_text(NAME, TOO_LONG)];
    assert_eq!(
        pairs(&document, &changes),
        [(NAME, SCORE), (NAME, ROUND), (SCORE, ROUND)]
    );
}

#[test]
fn titles_that_only_touch_do_not_overlap() {
    let size = (1_000, 1_000);
    let left = |text| line(text, 2, TitleAlignment::Left);
    let edges = |text| title_layout(&left(text), size).unwrap().text_bounds;
    // One pixel is ten basis points at this size.
    let touching = i64::from(edges("Castellanos").right - edges("0").left) * 10;
    for (x, expected) in [(touching, 0), (touching - 10, 1), (touching - 100, 1)] {
        let document = card(
            size,
            [
                words(3, 0, 60, left("Surname")),
                words(4, 0, 60, left("0")),
                add_effect(SCORE, still(1, "transform", &[("x_basis_points", x)])),
            ],
        );
        let found = pairs(&document, &[title_text(NAME, "Castellanos")]);
        assert_eq!(found.len(), expected, "moved by {x}");
    }
}

#[test]
fn titles_that_cannot_be_seen_or_followed_are_not_reported() {
    let smaller = || still(5, "transform", &[("scale_percent", 90)]);
    for (step, expected) in [
        (
            Operation::SetClipEnabled {
                clip: SCORE,
                enabled: false,
            },
            0,
        ),
        (add_effect(SCORE, still(5, "opacity", &[("percent", 0)])), 0),
        // Moved below the frame.
        (
            add_effect(SCORE, still(5, "transform", &[("y_percent", 100)])),
            0,
        ),
        // A crop can hide any part of the name.
        (
            add_effect(NAME, still(5, "crop", &[("left_percent", 10)])),
            0,
        ),
        // The name never holds still.
        (
            add_effect(
                NAME,
                effect(5, "transform", "y_percent", &[(0, 0), (59, 1)]),
            ),
            0,
        ),
        // An adjustment layer moves only what is under it.
        (adjustment(OVER, smaller()), 0),
        (adjustment(UNDER, smaller()), 1),
        (
            adjustment(OVER, still(5, "brightness", &[("percent", 10)])),
            1,
        ),
    ] {
        let mut document = result();
        let case = format!("{step:?}");
        step.inside(CARD).apply(&mut document).unwrap();
        let found = pairs(&document, &[title_text(NAME, TOO_LONG)]);
        assert_eq!(found.len(), expected, "{case}");
    }
}

/// A name that keeps its place while it follows a plate far to the right.
#[test]
fn a_name_carried_by_another_layer_is_checked_where_it_is_seen() {
    const PLATE: ClipId = ClipId(4);
    let follow = |clip, parent, keep_at: Option<i64>| Operation::SetClipParent {
        clip,
        parent: Some(parent),
        keep_at: keep_at.map(TimeCode),
        offset: None,
    };
    let moved = |plate: &[(&str, i64)]| {
        let mut document = result();
        for step in [
            solid(UNDER, 0, 60, TEAL),
            add_effect(PLATE, still(1, "transform", plate)),
        ] {
            step.inside(CARD).apply(&mut document).unwrap();
        }
        document
    };
    let long = [title_text(NAME, TOO_LONG)];
    let mut kept = moved(&[("x_percent", 40), ("scale_percent", 50)]);
    let link = follow(NAME, PLATE, Some(7)).inside(CARD);
    link.apply(&mut kept).unwrap();
    assert!(pairs(&kept, &[title_text(NAME, FITS)]).is_empty());
    assert_eq!(pairs(&kept, &long), [(NAME, SCORE)]);
    for duration in [40, 60, 100].map(TimeCode) {
        let at = TimeCode(100);
        let plan = plan(&kept, CARD, "Copy", at, None, &long, Some(duration)).unwrap();
        assert_eq!(plan.text_overlaps.len(), 1, "{duration}");
    }
    // Carried off the picture, it runs into nothing.
    let mut away = moved(&[("x_percent", 100)]);
    let link = follow(NAME, PLATE, None).inside(CARD);
    link.apply(&mut away).unwrap();
    assert!(pairs(&away, &long).is_empty());
    // An adjustment that follows a moved plate moves what is under it.
    let mut above = moved(&[("x_percent", 10)]);
    let grade = still(1, "brightness", &[("percent", 10)]);
    adjustment(OVER, grade)
        .inside(CARD)
        .apply(&mut above)
        .unwrap();
    assert_eq!(pairs(&above, &long), [(NAME, SCORE)]);
    let link = follow(ClipId(5), PLATE, None).inside(CARD);
    link.apply(&mut above).unwrap();
    assert!(pairs(&above, &long).is_empty());
}
