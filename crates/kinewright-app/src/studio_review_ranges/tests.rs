use kinewright_core::{
    Clip, ClipContent, MAIN_TIMELINE, Rational, Title, Track, TrackId, TrackKind,
};

use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};

mod studio_tests;

const MAIN: ClipId = ClipId(10);
const INNER: ClipId = ClipId(20);
const NAME: ClipId = ClipId(30);

fn track(id: u64, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips,
    }
}

/// A name in shot 1, inside shot 2, which the cut shows from frame 60.
fn project() -> Document {
    let shows = |id, content, frames: std::ops::Range<i64>, at| {
        Clip::showing(
            id,
            content,
            TimeCode(frames.start)..TimeCode(frames.end),
            TimeCode(at),
        )
    };
    let name = ClipContent::Title(Title {
        text: "Jane Doe".into(),
        ..Title::default()
    });
    let mut document = Document {
        tracks: vec![track(1, vec![shows(NAME, name, 0..60, 10)])],
        fps: Rational::new(30, 1).unwrap(),
        resolution: (640, 360),
        duration: TimeCode(70),
        ..Document::default()
    };
    for (shot, inside) in [(1, NAME), (2, INNER)] {
        let composite = CompositeId(shot);
        kinewright_core::apply_batch(
            &mut document,
            &[kinewright_core::Operation::MakeComposite {
                composite,
                name: format!("Shot {shot}"),
                clips: vec![inside],
            }],
        )
        .unwrap();
        let clip = &mut document.tracks[0].clips[0];
        clip.id = if shot == 1 { INNER } else { MAIN };
    }
    document.tracks[0].clips[0].timeline_start = TimeCode(60);
    document.duration = TimeCode(120);
    document.validate().expect("the fixture is a legal project");
    document
}

fn range(result: ReviewRowResult, what: &str, reason: &str) -> ReviewedRange {
    ReviewedRange {
        start_micros: 2_000_000,
        end_micros: 3_500_000,
        result,
        what: what.into(),
        clips: vec![MAIN, INNER, NAME],
        reason: reason.into(),
    }
}

fn texts(output: &egui::FullOutput) -> Vec<(String, egui::Pos2)> {
    fn collect(shape: &egui::Shape, texts: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(text) => texts.push((
                text.galley.job.text.clone(),
                text.pos + text.galley.rect.center().to_vec2(),
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut found);
    }
    found
}

/// Draw, then click the label `name`. Returns what was drawn first and the
/// place the click asked for.
fn click<R>(
    ctx: &egui::Context,
    name: &str,
    mut draw: impl FnMut(&mut egui::Ui) -> Option<R>,
) -> (Vec<String>, Option<R>) {
    let mut frame = |events: Vec<egui::Event>| {
        let mut wanted = None;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| wanted = draw(ui).or(wanted.take()));
        (texts(&output), wanted)
    };
    let (drawn, _) = frame(Vec::new());
    let at = (drawn.iter())
        .find(|(text, _)| text == name)
        .unwrap_or_else(|| panic!("{name} is drawn: {drawn:?}"))
        .1;
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(vec![egui::Event::PointerMoved(at), button(true)]);
    let (_, wanted) = frame(vec![button(false)]);
    (drawn.into_iter().map(|(text, _)| text).collect(), wanted)
}

#[test]
fn the_ranges_are_counted_worst_first_and_lead_to_their_layer() {
    let ctx = egui::Context::default();
    let ranges = [
        range(ReviewRowResult::Pass, "Title “A” in “Card”", ""),
        range(
            ReviewRowResult::Failed,
            "Title “B” in “Card”",
            "it is missing",
        ),
        range(ReviewRowResult::Pass, "Title “C” in “Card”", ""),
    ];
    let row = RequiredReviewRow::OverlayVerification;
    let ranges: Vec<_> = ranges.iter().map(|range| (row, range)).collect();
    let heading = "All checked and skipped parts";
    let (drawn, _) = click(&ctx, heading, |ui| show_ranges(ui, &ranges));
    assert!(drawn.contains(&"Looked at in the export, 0:00.0 to 0:03.5".into()));
    assert!(drawn.contains(&"Graphics".into()), "{drawn:?}");
    let at = |text: &str| drawn.iter().position(|drawn| drawn == text);
    assert!(
        at("1 wrong").unwrap() < at("2 checked").unwrap(),
        "{drawn:?}"
    );
    // Let the list finish opening.
    for _ in 0..30 {
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            show_ranges(ui, &ranges);
        });
    }
    let (drawn, wanted) = click(&ctx, "Show", |ui| show_ranges(ui, &ranges));
    let line = |text: &str| drawn.iter().position(|drawn| drawn == text);
    assert!(
        line("Title “B” in “Card”: it is missing").unwrap() < line("Title “A” in “Card”").unwrap(),
        "{drawn:?}"
    );
    assert!(drawn.contains(&"0:02.0 to 0:03.5".into()), "{drawn:?}");
    let place = ReviewPlace {
        start_micros: 2_000_000,
        clips: vec![MAIN, INNER, NAME],
    };
    assert_eq!(wanted, Some(place));
}

#[test]
fn nothing_is_drawn_for_a_record_without_ranges() {
    let ctx = egui::Context::default();
    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert_eq!(show_ranges(ui, &[]), None);
    });
    assert!(texts(&output).is_empty());
}

#[test]
fn showing_a_problem_opens_the_shot_and_selects_the_layer() {
    let (mut app, _engine) = in1_harness(project());
    in1_silence_media_events(&mut app);
    let ctx = egui::Context::default();
    let place = ReviewPlace {
        start_micros: 2_500_000,
        clips: vec![MAIN, INNER, NAME],
    };
    app.show_review_place(&place).unwrap();
    app.take_timeline_step(&ctx);
    // Frame 75 of the export is frame 15 of shot 2 and so of shot 1.
    assert_eq!(app.focused().open_timeline(), CompositeId(1));
    assert_eq!(app.focused().selection.main(), Some(NAME));
    assert_eq!(app.focused().position, TimeCode(15));
    assert!(app.show_material_strip, "the timeline is on screen");

    // A track matte that hides the layer makes no difference.
    let mut matted = (*app.focused().document).clone();
    let hidden = track(
        90,
        vec![Clip::showing(
            ClipId(91),
            ClipContent::Title(Title::default()),
            TimeCode::ZERO..TimeCode(5),
            TimeCode::ZERO,
        )],
    );
    matted.composites[0].tracks.push(hidden);
    matted.composites[0].tracks[0].clips[0].track_matte = Some(kinewright_core::TrackMatte {
        track: TrackId(90),
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    });
    matted.validate().expect("the fixture is a legal project");
    assert_eq!(
        shots_to(&matted, &place.clips),
        Some(vec![CompositeId(2), CompositeId(1)])
    );
    assert_eq!(
        shots_to(&matted, &[MAIN, INNER, ClipId(91)]),
        Some(vec![CompositeId(2), CompositeId(1)])
    );

    // From inside a shot too, and to a clip on the main timeline.
    let main = ReviewPlace {
        clips: vec![MAIN],
        ..place.clone()
    };
    app.show_review_place(&main).unwrap();
    app.take_timeline_step(&ctx);
    assert_eq!(app.focused().open_timeline(), MAIN_TIMELINE);
    assert_eq!(app.focused().selection.main(), Some(MAIN));
    assert_eq!(app.focused().position, TimeCode(75));

    // A layer that has gone since: stay, and say so.
    let gone = ReviewPlace {
        clips: vec![MAIN, ClipId(99)],
        ..place
    };
    let note = app.show_review_place(&gone).unwrap_err();
    app.take_timeline_step(&ctx);
    assert_eq!(
        note,
        "The working edit no longer has that layer. It was at 0:02.5."
    );
    assert_eq!(app.focused().selection.main(), Some(MAIN));
    in1_shutdown(&mut app);
}

#[test]
fn review_follows_a_model_screen_at_its_trimmed_shot_frame() {
    use kinewright_core::{ModelScreen, Operation};
    let mut doc = project();
    let mut phone = crate::inspector_ui::model_tests::model_project();
    let part = format!("Display#{}", "1".repeat(32));
    phone.model_assets[0].parts = Some(vec![part.clone()]);
    doc.model_assets = phone.model_assets;
    doc.fps = Rational::new(24, 1).unwrap();
    let mut model = phone.tracks[1].clips.remove(0);
    model.id = MAIN;
    model.timeline_start = TimeCode(60);
    model.source_range = TimeCode(3)..TimeCode(63);
    doc.tracks[0].clips[0] = model;
    Operation::SetModelScreen {
        clip: MAIN,
        screen: Some(ModelScreen {
            part,
            shot: CompositeId(2),
        }),
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    let (mut app, _engine) = in1_harness(doc);
    in1_silence_media_events(&mut app);
    app.show_review_place(&ReviewPlace {
        start_micros: 3_125_000,
        clips: vec![MAIN, INNER, NAME],
    })
    .unwrap();
    app.take_timeline_step(&egui::Context::default());
    // Main frame 75 shows source frame 18. At 30 fps that is shot frame 22.
    assert_eq!(app.focused().open_timeline(), CompositeId(1));
    assert_eq!(app.focused().selection.main(), Some(NAME));
    assert_eq!(app.focused().position, TimeCode(22));
    in1_shutdown(&mut app);
}
