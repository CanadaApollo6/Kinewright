//! One animated lower third, reused with new words and colours.
//!
//! Each copy is compared with the source shot edited in place by ordinary
//! operations, which is what a correct copy has to look like.

use std::{iter, ops::Range, sync::Arc};

use kinewright_agent::graphic_copy::{Field, Plan, TextOverlap, fields, hold_with_fields, plan};
use kinewright_core::{
    Analysis, ClipId, Command, CompositeId, Document, Event, Export, ExportCancellation,
    ExportSettings, Operation, ParamValue, SolidColor, TemplateField, TemplateFields, TimeCode,
    Title, TitleAlignment, TitlePosition, Track, TrackId, TrackKind, apply_batch,
};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{TempDirectory, single_clip_document},
};
use kinewright_project::{load_document, operation_actor::Core, write_project_document};
use serde_json::json;

const SHOT: CompositeId = CompositeId(1);
const BAR: ClipId = ClipId(2);
const NAME: ClipId = ClipId(3);
/// A grey strip along the top that the author keeps fixed.
const STRIP: ClipId = ClipId(4);
/// The figure to the right of the name on the results card.
const SCORE: ClipId = ClipId(2);
const LENGTH: i64 = 16;
/// Where the source shot, the first copy and the second copy start.
const STARTS: [i64; 3] = [0, 20, 40];

const GREEN: SolidColor = SolidColor { r: 0, g: 150, b: 0 };
const RED: SolidColor = SolidColor { r: 190, g: 0, b: 0 };
const BLUE: SolidColor = SolidColor { r: 0, g: 0, b: 210 };

fn video_track(id: u64) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

fn choose_fields() -> Operation {
    let fields = [(NAME, "Speaker"), (BAR, "Accent")].map(|(clip, name)| TemplateField {
        clip,
        name: name.into(),
        outline: false,
    });
    Operation::SetTemplateFields {
        composite: SHOT,
        fields: TemplateFields::Selected(fields.into()),
    }
}

/// A dark plate with the source shot over its first frames. In the shot a bar
/// slides in from the left while the name appears word by word. Only the name
/// and the bar are template fields.
fn project() -> Document {
    let mut document = Document {
        resolution: (320, 180),
        ..Document::default()
    };
    let slide = json!({
        "id": 1, "name": "transform",
        "parameters": {"scale_y_percent": 25, "y_percent": 30},
        "keyframes": {"x_basis_points": {"keyframes": [
            {"at": 0, "value": -8000, "interpolation": "linear"},
            {"at": 8, "value": 0, "interpolation": "linear"}
        ]}}
    });
    let along_the_top = json!({
        "id": 2, "name": "transform",
        "parameters": {"scale_y_percent": 10, "y_percent": -40}
    });
    let reveal = json!({"keyframes": [
        {"at": 0, "value": 1, "interpolation": "linear"},
        {"at": 8, "value": 2, "interpolation": "linear"}
    ]});
    let operations = [
        video_track(1),
        video_track(2),
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(60),
            color: SolidColor {
                r: 24,
                g: 24,
                b: 24,
            },
        },
        Operation::AddComposite {
            composite: SHOT,
            name: "Lower third".into(),
        },
        video_track(3).inside(SHOT),
        video_track(4).inside(SHOT),
        Operation::AddSolidClip {
            track: TrackId(3),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(LENGTH),
            color: GREEN,
        }
        .inside(SHOT),
        Operation::AddTitle {
            track: TrackId(4),
            at: TimeCode::ZERO,
            duration: TimeCode(LENGTH),
            title: Title {
                text: "SAM REED".into(),
                position: TitlePosition::LowerThird,
                background_scrim: false,
                ..Title::default()
            },
        }
        .inside(SHOT),
        video_track(5).inside(SHOT),
        Operation::AddSolidClip {
            track: TrackId(5),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(LENGTH),
            color: SolidColor {
                r: 120,
                g: 120,
                b: 120,
            },
        }
        .inside(SHOT),
        Operation::AddEffect {
            clip: STRIP,
            effect: serde_json::from_value(along_the_top).unwrap(),
        }
        .inside(SHOT),
        Operation::AddEffect {
            clip: BAR,
            effect: serde_json::from_value(slide).unwrap(),
        }
        .inside(SHOT),
        Operation::SetTitleRevealCurve {
            clip: NAME,
            curve: Some(serde_json::from_value(reveal).unwrap()),
        }
        .inside(SHOT),
        choose_fields(),
        Operation::AddCompositeClip {
            track: TrackId(2),
            composite: SHOT,
            at: TimeCode(STARTS[0]),
            source: TimeCode::ZERO..TimeCode(LENGTH),
        },
    ];
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// The lower third of the interview edit on a small dark plate, with larger
/// type to match. The bar leaves on plain keys, so nothing in the project
/// marks them as an exit.
fn interview() -> Document {
    let mut document = Document {
        resolution: (192, 128),
        ..Document::default()
    };
    let slides = json!({
        "id": 1, "name": "transform",
        "parameters": {"scale_x_percent": 44, "scale_y_percent": 20, "y_percent": 22},
        "keyframes": {"x_basis_points": {"keyframes": [
            {"at": 0, "value": 7500, "interpolation": "linear"},
            {"at": 7, "value": 2800, "interpolation": "linear"},
            {"at": 62, "value": 2800, "interpolation": "linear"},
            {"at": 69, "value": 7500, "interpolation": "linear"}
        ]}}
    });
    let name = json!({
        "text": "GUEST NAME", "font_size_token": 2, "color_token": 0,
        "position": "lower_third", "alignment": "right", "background_scrim": false,
        "fade_in_frames": 8, "fade_out_frames": 12,
        "words_revealed_curve": {"keyframes": [
            {"at": 0, "value": 0, "interpolation": "hold"},
            {"at": 6, "value": 1, "interpolation": "linear"},
            {"at": 14, "value": 2, "interpolation": "linear"}
        ]}
    });
    let operations = [
        video_track(1),
        video_track(2),
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(240),
            color: SolidColor {
                r: 24,
                g: 24,
                b: 24,
            },
        },
        Operation::AddComposite {
            composite: SHOT,
            name: "Lower third".into(),
        },
        video_track(3).inside(SHOT),
        video_track(4).inside(SHOT),
        Operation::AddSolidClip {
            track: TrackId(3),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(70),
            color: GREEN,
        }
        .inside(SHOT),
        Operation::AddTitle {
            track: TrackId(4),
            at: TimeCode::ZERO,
            duration: TimeCode(70),
            title: serde_json::from_value(name).unwrap(),
        }
        .inside(SHOT),
        Operation::AddEffect {
            clip: BAR,
            effect: serde_json::from_value(slides).unwrap(),
        }
        .inside(SHOT),
        Operation::AddCompositeClip {
            track: TrackId(2),
            composite: SHOT,
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(70),
        },
    ];
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// The winner's row of a results card on a plain panel, at the size and
/// spacing of the full graphic. The score is the lower layer, so the pair is
/// not in the order the fields are offered.
fn results_card() -> Document {
    let mut document = Document {
        resolution: (1280, 720),
        ..Document::default()
    };
    let line = |track, text: &str, color_token, alignment| Operation::AddTitle {
        track: TrackId(track),
        at: TimeCode::ZERO,
        duration: TimeCode(LENGTH),
        title: Title {
            text: text.into(),
            font_size_token: 2,
            color_token,
            alignment,
            background_scrim: false,
            fade_in_frames: TimeCode(4),
            fade_out_frames: TimeCode(4),
            ..Title::default()
        },
    };
    let moved = |clip, x, y| Operation::AddEffect {
        clip,
        effect: serde_json::from_value(json!({
            "id": 1, "name": "transform",
            "parameters": {"x_basis_points": x, "y_basis_points": y}
        }))
        .unwrap(),
    };
    let named = [(NAME, "Winner surname"), (SCORE, "Winner sets")];
    let operations = [
        video_track(1),
        video_track(2),
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(60),
            color: SolidColor {
                r: 24,
                g: 40,
                b: 66,
            },
        },
        Operation::AddComposite {
            composite: SHOT,
            name: "Match result".into(),
        },
        video_track(3).inside(SHOT),
        video_track(4).inside(SHOT),
        line(3, "2", 2, TitleAlignment::Center).inside(SHOT),
        line(4, "Surname", 0, TitleAlignment::Left).inside(SHOT),
        moved(SCORE, 1625, -944).inside(SHOT),
        moved(NAME, 219, -764).inside(SHOT),
        Operation::SetTemplateFields {
            composite: SHOT,
            fields: TemplateFields::Selected(
                named
                    .map(|(clip, name)| TemplateField {
                        clip,
                        name: name.into(),
                        outline: false,
                    })
                    .into(),
            ),
        },
    ];
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// New words and a new bar colour, by the source shot's own clip ids.
fn look(text: &str, color: SolidColor) -> Vec<Field> {
    vec![
        Field::Text {
            clip: NAME,
            value: text.into(),
        },
        Field::Color {
            clip: BAR,
            value: color,
        },
    ]
}

/// The ordinary edits a person makes after opening `shot`.
fn edits(shot: CompositeId, changes: Vec<Field>) -> Vec<Operation> {
    changes
        .into_iter()
        .map(|change| {
            match change {
                Field::Text { clip, value } => Operation::SetTitleParam {
                    clip,
                    name: "text".into(),
                    value: ParamValue::Text(value),
                },
                Field::Color { clip, value } => Operation::SetSolidColor { clip, color: value },
                Field::Outline { .. } => unreachable!("the shot has no shapes"),
            }
            .inside(shot)
        })
        .collect()
}

/// The project with its source shot edited in place instead of copied.
fn edited_source(text: &str, color: SolidColor) -> Arc<Document> {
    let mut document = project();
    apply_batch(&mut document, &edits(SHOT, look(text, color))).unwrap();
    Arc::new(document)
}

fn request(core: &Core, command: Command) -> Arc<Document> {
    match core.request(command).unwrap() {
        Event::DocumentChanged { doc, .. } => doc,
        refused => panic!("the edit was refused: {refused:?}"),
    }
}

/// Copy the source shot to `at` through Core.
fn place(
    core: &Core,
    document: &Document,
    name: &str,
    at: i64,
    changes: &[Field],
) -> (Plan, Arc<Document>) {
    let mut plan = plan(document, SHOT, name, TimeCode(at), None, changes, None).unwrap();
    assert_eq!(plan.duration, TimeCode(LENGTH));
    assert_eq!((plan.track, plan.creates_track), (TrackId(2), false));
    let operations = std::mem::take(&mut plan.operations);
    let after = request(core, Command::DoBatch(operations));
    (plan, after)
}

fn frame(media: &dyn Analysis, document: &Arc<Document>, at: i64) -> Vec<u8> {
    let image = media
        .thumbnail_for_document(Arc::clone(document), TimeCode(at), document.resolution.0)
        .unwrap();
    assert_eq!((image.width, image.height), document.resolution);
    image.pixels
}

/// How many pixels show the bar, whose strongest channel is `channel`, and how
/// many show the near-white words.
fn bar_and_words(pixels: &[u8], channel: usize) -> (usize, usize) {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .fold((0, 0), |(bar, words), pixel| {
            let others = (0..3).filter(|other| *other != channel);
            let strongest_other = others.map(|other| pixel[other]).max().unwrap();
            (
                bar + usize::from(pixel[channel] > strongest_other.saturating_add(60)),
                words + usize::from(pixel[..3].iter().all(|value| *value > 180)),
            )
        })
}

#[test]
fn copies_of_a_lower_third_play_their_own_words_colour_and_animation() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let before = Arc::new(project());
    let core = Core::for_test(Arc::clone(&before)).unwrap();
    let source_shot = before.composite(SHOT).unwrap();

    let alex = look("ALEX KIM", RED);
    // One word more than the source, so the reveal has further to go.
    let morgan = look("MORGAN LEE JONES", BLUE);
    let (first, one) = place(&core, &before, "Alex", STARTS[1], &alex);
    let (second, two) = place(&core, &one, "Morgan", STARTS[2], &morgan);
    assert_ne!(first.composite, second.composite);
    assert_eq!(two.composite(SHOT), Some(source_shot));
    assert_eq!(request(&core, Command::Undo), one, "one copy is one undo");
    assert_eq!(request(&core, Command::Redo), two);

    let alex = edited_source("ALEX KIM", RED);
    let morgan = edited_source("MORGAN LEE JONES", BLUE);
    let expected = [&before, &alex, &morgan];
    for local in [0, 4, 12, LENGTH - 1] {
        let pictures = expected.map(|document| frame(&media, document, local));
        for (index, start) in STARTS.into_iter().enumerate() {
            assert!(
                frame(&media, &two, start + local) == pictures[index],
                "use {index} is wrong {local} frames in"
            );
        }
        assert!(
            frame(&media, &one, STARTS[1] + local) == pictures[1],
            "the second copy changed the first {local} frames in"
        );
    }

    // The comparison above means something only if the shots really animate.
    for (start, channel) in STARTS.into_iter().zip([1, 0, 2]) {
        let (bar, words) = bar_and_words(&frame(&media, &two, start), channel);
        let (full_bar, all_words) = bar_and_words(&frame(&media, &two, start + 12), channel);
        assert!(bar > 500 && full_bar > 2 * bar, "bar {bar} to {full_bar}");
        assert!(words > 20 && all_words > words, "{words} to {all_words}");
    }
    let empty = frame(&media, &two, 18);
    for start in STARTS {
        assert!(frame(&media, &two, start + LENGTH) == empty, "{start} ends");
        assert!(start == 0 || frame(&media, &two, start - 1) == empty);
        let middle = (18 * 320 + 160) * 4;
        let shown = frame(&media, &two, start);
        assert!(shown[middle] > empty[middle] + 40, "the strip is missing");
    }

    // Opening one use and editing it leaves the others as they were. The copy
    // offers only the author's fields, so its strip stays grey.
    let steady = STARTS.map(|start| frame(&media, &two, start + 12));
    let restyled = fields(&two, first.composite)
        .unwrap()
        .into_iter()
        .map(|field| match field {
            Field::Text { clip, .. } => Field::Text {
                clip,
                value: "ALEX STONE".into(),
            },
            Field::Color { clip, .. } => Field::Color { clip, value: BLUE },
            Field::Outline { .. } => unreachable!("the shot has no shapes"),
        })
        .collect();
    let copy_edited = request(&core, Command::DoBatch(edits(first.composite, restyled)));
    let stone = frame(&media, &edited_source("ALEX STONE", BLUE), 12);
    let shown = STARTS.map(|start| frame(&media, &copy_edited, start + 12));
    assert!(
        shown.each_ref() == [&steady[0], &stone, &steady[2]],
        "only the edited copy should change"
    );

    let source_edits = edits(SHOT, look("PAT", RED));
    let source_edited = request(&core, Command::DoBatch(source_edits));
    let pat = frame(&media, &edited_source("PAT", RED), 12);
    let shown = STARTS.map(|start| frame(&media, &source_edited, start + 12));
    assert!(
        shown.each_ref() == [&pat, &stone, &steady[2]],
        "editing the original should leave both copies alone"
    );
}

#[test]
fn shorter_and_longer_copies_of_a_lower_third_enter_and_leave_at_the_same_speed() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let before = Arc::new(interview());
    let core = Core::for_test(Arc::clone(&before)).unwrap();
    // A word more than the source, so the reveal is refitted as well.
    let changes = look("MIA LEE HILL", RED);

    // Where each copy starts, its length, and how long it has to hold still
    // between 14 frames of entrance and 12 of exit.
    let copies = [(75, 50, 24), (130, 100, 74)];
    let mut after = Arc::clone(&before);
    for (start, length, _) in copies {
        let (name, at) = (format!("{length} frames"), TimeCode(start));
        let duration = Some(TimeCode(length));
        let plan = plan(&after, SHOT, &name, at, None, &changes, duration).unwrap();
        assert_eq!(plan.duration, TimeCode(length));
        after = request(&core, Command::DoBatch(plan.operations));
    }

    // The reference is the source at its own 70 frames, edited in place.
    let mut edited = Document::clone(&before);
    apply_batch(&mut edited, &edits(SHOT, changes)).unwrap();
    let edited = Arc::new(edited);
    let pictures = |frames: Range<i64>| -> Vec<Vec<u8>> {
        frames.map(|at| frame(&media, &edited, at)).collect()
    };
    let (entrance, exit) = (pictures(0..15), pictures(58..70));
    let still = &entrance[14];

    let empty = frame(&media, &before, 72);
    for (start, length, held) in copies {
        let expected = entrance[..14]
            .iter()
            .chain(iter::repeat_n(still, held))
            .chain(&exit);
        for (local, picture) in (0..).zip(expected) {
            assert!(
                frame(&media, &after, start + local) == *picture,
                "the {length}-frame copy is wrong {local} frames in"
            );
        }
        for outside in [start - 1, start + length] {
            assert!(frame(&media, &after, outside) == empty, "frame {outside}");
        }
    }
    let mut rest = Document::clone(&after);
    rest.composites.retain(|shot| shot.id == SHOT);
    rest.tracks[1].clips.truncate(1);
    assert_eq!(rest, *before, "only the copies are new");

    // Timing that is one frame out shows only if neighbouring frames differ.
    // The bar arrives at 7 and the second word at 8. The name fades on its own
    // from 58, and the bar joins it from 62.
    assert!(exit[0] == *still, "the source moves between 14 and 58");
    for moving in [&entrance[..9], &exit[..]] {
        assert!(moving.windows(2).all(|pair| pair[0] != pair[1]));
    }
    // An exit that is missing or early shows only if the bar and the name are
    // both there while the shot is still, and both go.
    let seen = |picture: &[u8]| bar_and_words(picture, 0);
    let (bar, words) = seen(still);
    assert!(bar > 1000 && words > 20, "bar {bar}, words {words}");
    for (sliding, no_words) in [seen(&entrance[2]), seen(&exit[9])] {
        assert!(sliding > 0 && 2 * sliding < bar && no_words == 0);
    }
    assert_eq!(seen(&exit[11]), (0, 0));
    let (unnamed, first_word) = (seen(&entrance[5]).1, seen(&entrance[7]).1);
    assert!(unnamed == 0 && first_word > 0 && first_word < words);
}

/// How many pixels both lines of the results card `shot` change at main
/// timeline frame `at`. Each line is drawn without the other, over the empty
/// panel of `before`.
fn shared_pixels(
    media: &dyn Analysis,
    before: &Arc<Document>,
    after: &Document,
    shot: CompositeId,
    at: i64,
) -> usize {
    let layers = fields(after, shot).unwrap();
    let [
        Field::Text { clip: name, .. },
        Field::Text { clip: score, .. },
    ] = layers.as_slice()
    else {
        panic!("the copy offers other fields: {layers:?}");
    };
    let without = |clip| {
        let mut document = Document::clone(after);
        let hide = Operation::SetClipEnabled {
            clip,
            enabled: false,
        };
        apply_batch(&mut document, &[hide.inside(shot)]).unwrap();
        frame(media, &Arc::new(document), at)
    };
    let panel = frame(media, before, at);
    let drawn = |picture: Vec<u8>| -> Vec<bool> {
        let pixels = picture.as_chunks::<4>().0.iter();
        let panel = panel.as_chunks::<4>().0;
        pixels.zip(panel).map(|(a, b)| a != b).collect()
    };
    let (name, score) = (drawn(without(*score)), drawn(without(*name)));
    for line in [&name, &score] {
        let pixels = line.iter().filter(|drawn| **drawn).count();
        assert!(pixels > 200, "a line is missing at frame {at}");
    }
    name.iter().zip(&score).filter(|(a, b)| **a && **b).count()
}

#[test]
fn a_results_card_warns_when_the_longer_name_covers_the_score() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let before = Arc::new(results_card());
    for (surname, collides) in [
        ("Vandenberg-Castellanos", false),
        ("Featherstonehaugh-Adeyemi", true),
    ] {
        let changes = [Field::Text {
            clip: NAME,
            value: surname.into(),
        }];
        let hold = hold_with_fields(before.composite(SHOT).unwrap(), &changes).unwrap();
        assert!(hold.start > TimeCode::ZERO, "the card fades in");

        // Core takes the copy with or without a warning, words and all.
        let core = Core::for_test(Arc::clone(&before)).unwrap();
        let (copy, after) = place(&core, &before, surname, STARTS[1], &changes);
        let layers = fields(&after, copy.composite).unwrap();
        assert!(matches!(&layers[0], Field::Text { value, .. } if value == surname));
        let at = STARTS[1] + hold.start.0;
        let shared = shared_pixels(&media, &before, &after, copy.composite, at);
        assert_eq!(shared > 0, collides, "{surname} shares {shared} pixels");

        let warning = TextOverlap {
            first: SCORE,
            second: NAME,
            first_label: "Winner sets".into(),
            second_label: "Winner surname".into(),
            at: hold.start,
        };
        let expected = if shared > 0 {
            vec![warning]
        } else {
            Vec::new()
        };
        assert_eq!(copy.text_overlaps, expected, "{surname}");
    }
}

/// The score waits beside the name until both have faded in, and is clear of it
/// before the card holds still, so only the first frames can clash.
#[test]
fn a_results_card_warns_when_the_longer_name_covers_the_score_as_it_arrives() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let mut before = results_card();
    let rise = json!({
        "id": 2, "name": "transform", "parameters": {},
        "keyframes": {"y_percent": {"keyframes": [
            {"at": 3, "value": 0, "interpolation": "linear"},
            {"at": 8, "value": -32, "interpolation": "linear"}
        ]}}
    });
    let rise = Operation::AddEffect {
        clip: SCORE,
        effect: serde_json::from_value(rise).unwrap(),
    };
    apply_batch(&mut before, &[rise.inside(SHOT)]).unwrap();
    let before = Arc::new(before);
    for (surname, collides) in [
        ("Vandenberg-Castellanos", false),
        ("Featherstonehaugh-Adeyemi", true),
    ] {
        let changes = [Field::Text {
            clip: NAME,
            value: surname.into(),
        }];
        let hold = hold_with_fields(before.composite(SHOT).unwrap(), &changes).unwrap();
        let core = Core::for_test(Arc::clone(&before)).unwrap();
        let (copy, after) = place(&core, &before, surname, STARTS[1], &changes);
        let shared = |at: TimeCode| {
            let at = STARTS[1] + at.0;
            shared_pixels(&media, &before, &after, copy.composite, at)
        };
        assert_eq!(shared(hold.start), 0, "{surname} is clear while it holds");
        if collides {
            let [warning] = copy.text_overlaps.as_slice() else {
                panic!("one pair clashes: {:?}", copy.text_overlaps);
            };
            assert_eq!((warning.first, warning.second), (SCORE, NAME));
            assert_eq!(warning.first_label, "Winner sets");
            assert_eq!(warning.second_label, "Winner surname");
            assert!(warning.at < hold.start, "{warning:?}");
            let original_core = Core::for_test(Arc::clone(&before)).unwrap();
            let (original, unchanged) = place(&original_core, &before, "Original", STARTS[1], &[]);
            let at = STARTS[1] + warning.at.0;
            assert_eq!(
                shared_pixels(&media, &before, &unchanged, original.composite, at),
                0
            );
            assert!(shared(warning.at) > 0, "{warning:?}");
        } else {
            assert_eq!(copy.text_overlaps, []);
            for at in 1..hold.start.0 {
                assert_eq!(shared(TimeCode(at)), 0, "{surname} at {at}");
            }
        }
    }
}

#[test]
fn copies_of_a_lower_third_survive_saving_and_h264_export() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let directory = TempDirectory::new("graphic-copy");
    let before = Arc::new(project());
    let core = Core::for_test(Arc::clone(&before)).unwrap();
    let (_, one) = place(&core, &before, "Alex", STARTS[1], &look("ALEX KIM", RED));
    let morgan = look("MORGAN LEE JONES", BLUE);
    let (_, two) = place(&core, &one, "Morgan", STARTS[2], &morgan);

    let path = directory.path("copies.kinewright");
    write_project_document(&two, &path, None).unwrap();
    let loaded = Arc::new(load_document(&path).unwrap().0);
    assert_eq!(loaded, two);

    let output = directory.path("copies.mp4");
    let settings = ExportSettings {
        fps: loaded.fps,
        resolution: loaded.resolution,
        delivery_color: loaded.color_context.delivery.clone(),
        video_codec: "libx264".into(),
        audio_codec: "aac".into(),
        video_bitrate: 2_000_000,
        audio_bitrate: 128_000,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    };
    let (progress, _updates) = crossbeam_channel::unbounded();
    media
        .export_document(Arc::clone(&loaded), &output, settings, progress)
        .unwrap();
    let exported = media.probe(&output).unwrap();
    assert_eq!(exported.duration, loaded.duration);
    let exported = Arc::new(single_clip_document(exported));
    assert_eq!(exported.resolution, loaded.resolution);

    // Encoding shifts every value a little, so each exported frame has to be
    // closest to its own preview: right words, right colour, right moment.
    let moments = STARTS.map(|start| [start, start + 12]).concat();
    let previews: Vec<_> = moments
        .iter()
        .map(|at| frame(&media, &loaded, *at))
        .collect();
    for at in &moments {
        let decoded = frame(&media, &exported, *at);
        let distance = |preview: &Vec<u8>| -> u64 {
            let values = preview.iter().zip(&decoded);
            values.map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
        };
        let closest = (0..moments.len())
            .min_by_key(|index| distance(&previews[*index]))
            .unwrap();
        assert_eq!(moments[closest], *at, "exported frame {at}");
    }
}
