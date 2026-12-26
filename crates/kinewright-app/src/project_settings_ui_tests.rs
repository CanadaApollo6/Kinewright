use std::collections::BTreeMap;

use kinewright_core::{
    AssetId, ClipContent, ClipId, Effect, EffectId, MediaAsset, MediaKind, ParamValue, TimeCode,
};

use super::*;
use crate::graphic_copy_ui::tests::{Bench, Draw, clip, project, track};

const SETTINGS: Draw = |app, ui| app.show_project_settings(ui.ctx());
const MENU: Draw = |app, ui| app.project_menu(ui);

/// The lower-third project with one more track: wide footage, and a colour a
/// quarter of the frame off the centre.
fn with_footage() -> Document {
    let mut document = project();
    let mut footage = clip(ClipId(40), ClipContent::Media, 0, 60);
    footage.asset = AssetId(1);
    let mut moved = clip(
        ClipId(41),
        ClipContent::Solid(kinewright_core::SolidColor { r: 9, g: 9, b: 9 }),
        100,
        60,
    );
    moved.effects = vec![Effect {
        id: EffectId(1),
        name: "transform".to_owned(),
        parameters: BTreeMap::from([("x_percent".to_owned(), ParamValue::Integer(25))]),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }];
    document.tracks.push(track(3, vec![footage, moved]));
    document.media_pool = vec![MediaAsset {
        remote_locator: None,
        id: AssetId(1),
        path: "interview.mov".into(),
        name: "interview.mov".to_owned(),
        duration: TimeCode(600),
        fps: Rational::new(30, 1).unwrap(),
        kind: MediaKind::Video,
        resolution: Some((1_920, 1_080)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }];
    document.validate().expect("the fixture is a legal project");
    document
}

fn open(document: Document) -> Bench {
    let mut bench = Bench::on(document);
    bench.press("menu_project_settings", MENU);
    assert!(bench.app.project_settings.is_some());
    for _ in 0..3 {
        bench.frame(Vec::new(), SETTINGS);
    }
    bench
}

fn apply(bench: &mut Bench) {
    bench.press("project_settings_apply", SETTINGS);
    bench.settle();
    bench.frame(Vec::new(), SETTINGS);
}

fn crops(document: &Document) -> Vec<ClipId> {
    let cropped = |clip: &&kinewright_core::Clip| {
        (clip.effects.iter()).any(|effect| effect.name == "reframe")
    };
    (document.every_clip().filter(cropped))
        .map(|clip| clip.id)
        .collect()
}

#[test]
fn a_portrait_preset_says_what_it_does_and_is_one_undo() {
    let mut bench = open(with_footage());
    let before = bench.document();
    assert!(bench.shows("Locked by clips on the timeline"));

    bench.press("project_portrait", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    for said in [
        "1920 \u{d7} 1080 \u{2192} 1080 \u{d7} 1920",
        "Clips cropped or fitted",
        "Titles laid out again",
        "Composite shots resized",
        "Layers that move",
        "Colour 41",
        "480, 0 \u{2192} 270, 0 px",
        "1920 \u{d7} 1080 \u{2192} 1080 \u{d7} 1920",
    ] {
        assert!(bench.shows(said), "{said}");
    }
    assert_eq!(bench.document(), before, "a draft changes nothing");

    apply(&mut bench);
    assert!(bench.app.project_settings.is_none(), "{}", bench.app.status);
    assert_eq!(bench.app.status, "The project is now 1080 \u{d7} 1920");
    let after = bench.document();
    assert_eq!(after.resolution, (1_080, 1_920));
    assert!((after.composites.iter()).all(|shot| shot.resolution == (1_080, 1_920)));
    assert_eq!(crops(&after), [ClipId(40)]);

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn footage_is_stretched_only_when_the_person_says_so() {
    let mut bench = open(with_footage());
    bench.press("project_square", SETTINGS);
    bench.press("project_keep_shapes", SETTINGS);
    apply(&mut bench);
    let after = bench.document();
    assert_eq!(after.resolution, (1_080, 1_080));
    assert_eq!(crops(&after), []);
    assert_eq!(after.tracks, with_footage().tracks);
}

#[test]
fn a_custom_size_is_typed_and_an_odd_one_is_refused() {
    let mut bench = open(with_footage());
    let before = bench.document();
    bench.write_in("project_width", "1441", SETTINGS);
    apply(&mut bench);
    assert!(bench.shows("1441x1080 is not supported"));
    assert_eq!(bench.document(), before);

    bench.write_in("project_width", "1440", SETTINGS);
    apply(&mut bench);
    assert_eq!(
        bench.document().resolution,
        (1_440, 1_080),
        "{}",
        bench.app.status
    );
}

fn checked(bench: &Bench) -> &Checked {
    let dialog = bench.app.project_settings.as_ref().unwrap();
    dialog.checked.as_ref().unwrap()
}

/// Nothing is worked out for a size the project cannot have, or has.
#[test]
fn only_a_size_that_can_be_applied_is_worked_out() {
    let mut bench = open(with_footage());
    assert_eq!(checked(&bench).change, SizeChange::default());
    bench.press("project_portrait", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    assert_eq!(checked(&bench).change.stretched.len(), 1);
    assert_eq!(checked(&bench).refused, None);

    bench.write_in("project_width", "1441", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    let (document, checked) = (bench.document(), checked(&bench));
    assert_eq!(checked.change, SizeChange::default());
    let refusal = (checked.draft.operation()).apply(&mut Document::clone(&document));
    assert_eq!(
        checked.refused,
        refusal.err().map(|error| error.to_string())
    );
}

/// Pulling a side goes over the sizes the project can have.
#[test]
fn a_dragged_side_is_even() {
    let mut bench = open(with_footage());
    for step in 7..40_u8 {
        for _ in 0..3 {
            bench.frame(Vec::new(), SETTINGS);
        }
        let at = bench.rect("project_width").unwrap().center();
        let before = checked(&bench).draft.resolution.0;
        bench.drag(at, at + egui::vec2(step.into(), 0.0), SETTINGS);
        bench.frame(Vec::new(), SETTINGS);
        let after = checked(&bench).draft.resolution.0;
        assert!(after > before, "{before} to {after}");
        assert!(after.is_multiple_of(2), "{after}");
        assert_eq!(checked(&bench).refused, None);
    }
}

/// The width after pulling its field this far.
fn pulled(bench: &mut Bench, right: f32, down: f32) -> u32 {
    let at = bench.rect("project_width").unwrap().center();
    bench.drag(at, at + egui::vec2(right, down), SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    let dialog = bench.app.project_settings.as_ref().unwrap();
    dialog.draft.resolution.0
}

#[test]
fn a_typed_side_stays_while_its_text_is_selected() {
    let mut bench = open(with_footage());
    bench.write_in("project_width", "1441", SETTINGS);
    assert_eq!(pulled(&mut bench, -14.0, 0.0), 1_441);
}

#[test]
fn a_typed_side_stays_until_a_pull_changes_it() {
    let mut bench = open(with_footage());
    bench.write_in("project_width", "1441", SETTINGS);
    bench.press("project_height", SETTINGS);
    for _ in 0..3 {
        bench.frame(Vec::new(), SETTINGS);
    }
    let still = pulled(&mut bench, 20.0, 20.0);
    assert_eq!(still, 1_441, "right is up and down is down");
    let wider = pulled(&mut bench, 20.0, 0.0);
    assert!(wider > 1_441 && wider.is_multiple_of(2), "{wider}");
}

/// What only the answer can tell, such as a project that grows too large.
#[test]
fn a_refusal_that_comes_back_keeps_the_draft_and_allows_another_attempt() {
    use kinewright_core::undo::Error::DocumentCapacity;
    use kinewright_core::{BatchError, Event, OpError};
    use kinewright_project::operation_actor::{Error, Refusal};
    use kinewright_project::operation_history::Error as HistoryError;

    let mut bench = open(with_footage());
    bench.press("project_portrait", SETTINGS);
    let session = bench.app.focused().id;
    let dialog = bench.app.project_settings.as_mut().unwrap();
    let operations = vec![dialog.draft.operation()];
    let error = BatchError::OperationFailed {
        op_number: 1,
        error: OpError::TimeOverflow,
    };
    for reply in [
        Ok(Event::BatchRejected { operations, error }),
        Err(Refusal {
            error: Error::History(HistoryError::History(DocumentCapacity)),
            token: None,
        }),
    ] {
        dialog.sent = Some(TimelineRevision(0));
        dialog.observe_reply(session, &reply);
        assert_eq!(dialog.sent, None);
    }
    apply(&mut bench);
    assert_eq!(bench.document().resolution, (1_080, 1_920));
}

#[test]
fn a_size_chosen_inside_a_shot_is_the_projects() {
    let mut bench = Bench::on(with_footage());
    bench.app.open_shot(kinewright_core::CompositeId(1));
    bench.settle();
    bench.app.open_project_settings();
    bench.press("project_portrait", SETTINGS);
    apply(&mut bench);
    let after = bench.document();
    assert_eq!(after.resolution, (1_080, 1_920), "{}", bench.app.status);
    assert_eq!(bench.app.focused().view().resolution, (1_080, 1_920));
    assert_eq!(
        bench.app.focused().open_timeline().0,
        1,
        "the shot stays open"
    );
}

#[test]
fn the_frame_rate_is_free_on_an_empty_timeline() {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        ..Document::default()
    };
    document.tracks = vec![track(1, Vec::new())];
    let mut bench = open(document);
    assert!(!bench.shows("Locked"));
    assert!(bench.shows("30 frames per second"));
    bench.press("project_frame_rate", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    bench.press("project_rate_23_976", SETTINGS);
    apply(&mut bench);
    let film = Rational::new(24_000, 1_001).unwrap();
    assert_eq!(bench.document().fps, film, "{}", bench.app.status);
    assert_eq!(
        bench.app.status,
        "The project is now 1920 \u{d7} 1080, 23.976 frames per second"
    );
}

/// More layers than are listed: the rest are counted, and nothing is worded
/// again while the dialog only repaints.
#[test]
fn a_long_list_ends_with_how_many_more_there_are() {
    let mut document = with_footage();
    let moved = document.tracks.last().unwrap().clips[1].clone();
    let mask = Effect {
        name: "mask".to_owned(),
        parameters: BTreeMap::new(),
        id: EffectId(2),
        ..moved.effects[0].clone()
    };
    document.tracks.last_mut().unwrap().clips.pop();
    let clips = (0..250).map(|index| {
        let mut clip = moved.clone();
        clip.id = ClipId(1_000 + index);
        clip.timeline_start = TimeCode(200 + 60 * i64::try_from(index).unwrap());
        clip.effects.push(mask.clone());
        clip
    });
    document.tracks.last_mut().unwrap().clips.extend(clips);
    document.duration = TimeCode(200 + 60 * 250);
    let mut bench = open(document);
    bench.screen.y = 9_000.0;
    bench.press("project_portrait", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    let dialog = bench.app.project_settings.as_ref().unwrap();
    let checked = dialog.checked.as_ref().unwrap();
    assert_eq!(
        (checked.to_check.listed.len(), checked.to_check.more),
        (100, 150)
    );
    let placed = checked.change.placed.len();
    assert!(placed >= 250, "{placed}");
    assert_eq!(
        (checked.placed.listed.len(), checked.placed.more),
        (100, placed - 100)
    );
    let words = checked.placed.listed.as_ptr();
    // The list scrolls, so only its first rows are painted.
    assert!(bench.shows("Colour 1000"));
    bench.frame(Vec::new(), SETTINGS);
    let dialog = bench.app.project_settings.as_ref().unwrap();
    let again = dialog.checked.as_ref().unwrap();
    assert_eq!(again.placed.listed.as_ptr(), words, "worded once");
    let checks: Draw = |app, ui| {
        let dialog = app.project_settings.as_ref().unwrap();
        let checked = dialog.checked.as_ref().unwrap();
        table(ui, "test", None, &checked.to_check);
    };
    bench.frame(Vec::new(), checks);
    bench.frame(Vec::new(), checks);
    assert!(bench.shows("Colour 1099") && !bench.shows("Colour 1100"));
    assert!(bench.shows("and 150 more"));
}

#[test]
fn a_title_that_cannot_be_drawn_is_named() {
    let mut document = with_footage();
    let title = &mut document.composites[0].tracks[1].clips[0];
    title.content = crate::graphic_copy_ui::tests::title("Jane Doe of the Featherstonehaugh trust");
    let mut bench = open(document);
    for (field, side) in [("project_width", "64"), ("project_height", "36")] {
        bench.write_in(field, side, SETTINGS);
    }
    bench.frame(Vec::new(), SETTINGS);
    assert!(bench.shows("To check"));
    assert!(bench.shows("Text does not fit"));
}

#[test]
fn an_edit_that_comes_first_is_not_overwritten() {
    let mut bench = open(with_footage());
    bench.press("project_portrait", SETTINGS);
    bench
        .app
        .send_operation(Operation::DeleteClip { clip: ClipId(41) });
    // The edit is on its way, but the dialog still shows the project before it.
    bench.press("project_settings_apply", SETTINGS);
    bench.settle();
    bench.frame(Vec::new(), SETTINGS);
    assert_eq!(bench.document().resolution, (1_920, 1_080));
    assert!(bench.app.project_settings.is_some(), "the draft is kept");
    apply(&mut bench);
    assert_eq!(bench.document().resolution, (1_080, 1_920));
}

/// A mask on footage that is cropped is named, and one on footage that is
/// stretched with its mask is not.
#[test]
fn a_mask_that_slips_is_named() {
    let mut document = with_footage();
    let footage = &mut document.tracks.last_mut().unwrap().clips[0];
    footage.effects = vec![Effect {
        id: EffectId(1),
        name: "mask".to_owned(),
        parameters: BTreeMap::new(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }];
    let mut bench = open(document);
    bench.press("project_portrait", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    assert!(bench.shows("To check"));
    assert!(bench.shows("interview 40"));
    assert!(bench.shows("Mask"));
    bench.press("project_keep_shapes", SETTINGS);
    bench.frame(Vec::new(), SETTINGS);
    assert!(bench.shows("Clips stretched"));
    assert!(!bench.shows("To check"));
}

const EXPORT: Draw = |app, ui| app.show_export_dialog(ui.ctx());

/// Open the dialog and scroll to where the delivery is chosen.
fn open_export(bench: &mut Bench) {
    bench.app.open_export_dialog();
    for _ in 0..4 {
        bench.frame(Vec::new(), EXPORT);
    }
    let delivery = bench.rect("export_delivery").unwrap().center();
    let view = egui::pos2(delivery.x, 250.0);
    bench.frame(vec![egui::Event::PointerMoved(view)], EXPORT);
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, view.y - delivery.y),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![wheel], EXPORT);
    for _ in 0..30 {
        bench.frame(Vec::new(), EXPORT);
    }
    assert!(bench.shows("Delivery"), "the choice is in view");
}

fn send(bench: &mut Bench, resolution: (u32, u32), fps: Rational) {
    bench.app.send_operation(Operation::SetProjectFormat {
        resolution,
        fps,
        keep_shapes: true,
    });
    bench.settle();
    bench.frame(Vec::new(), EXPORT);
}

/// What the export dialog would write: its size and its rate.
fn master(bench: &Bench) -> ((u32, u32), (u32, u32)) {
    let dialog = &bench.app.export_dialog;
    (
        (dialog.width, dialog.height),
        (dialog.fps_numerator, dialog.fps_denominator),
    )
}

#[test]
fn an_open_export_dialog_follows_the_projects_format() {
    let mut bench = Bench::on(with_footage());
    bench.app.open_export_dialog();
    bench.frame(Vec::new(), EXPORT);
    let rate = Rational::new(30, 1).unwrap();
    assert_eq!(master(&bench), ((1_920, 1_080), (30, 1)));
    // What is typed stays while the project keeps its format.
    bench.app.export_dialog.width = 1_280;
    bench.app.export_dialog.fps_numerator = 15;
    bench.frame(Vec::new(), EXPORT);
    assert_eq!(master(&bench), ((1_280, 1_080), (15, 1)));
    send(&mut bench, (1_080, 1_920), rate);
    assert_eq!(master(&bench), ((1_080, 1_920), (15, 1)));
    bench.app.undo();
    bench.settle();
    bench.frame(Vec::new(), EXPORT);
    assert_eq!(master(&bench), ((1_920, 1_080), (15, 1)));

    let mut bench = Bench::on(Document {
        fps: rate,
        ..Document::default()
    });
    bench.app.open_export_dialog();
    let film = Rational::new(24_000, 1_001).unwrap();
    let size = bench.document().resolution;
    send(&mut bench, size, film);
    assert_eq!(master(&bench), (size, (24_000, 1_001)));
}

/// Nothing is cropped for a delivery of the project's own shape.
#[test]
fn a_focal_point_is_offered_only_where_something_is_cropped() {
    use kinewright_core::DeliveryAspect::{Square, Vertical, Widescreen};
    let mut bench = Bench::on(with_footage());
    open_export(&mut bench);
    let rate = Rational::new(30, 1).unwrap();
    for (size, own) in [
        ((1_920, 1_080), Widescreen),
        ((1_080, 1_920), Vertical),
        ((720, 720), Square),
    ] {
        send(&mut bench, size, rate);
        for aspect in [None, Some(Widescreen), Some(Vertical), Some(Square)] {
            bench.app.export_dialog.delivery_aspect = aspect;
            for _ in 0..3 {
                bench.frame(Vec::new(), EXPORT);
            }
            assert!(bench.shows("Delivery"));
            let offered = aspect.is_some_and(|aspect| aspect != own);
            assert_eq!(bench.shows("Focal point"), offered, "{size:?} {aspect:?}");
        }
        bench.app.export_dialog.delivery_aspect = None;
    }
}

/// Going back to Master writes the project's size again, not the delivery's.
#[test]
fn master_takes_the_projects_size_back_from_a_delivery() {
    let mut bench = Bench::on(with_footage());
    open_export(&mut bench);
    bench.app.export_dialog.delivery_aspect = Some(kinewright_core::DeliveryAspect::Vertical);
    bench.frame(Vec::new(), EXPORT);
    assert_eq!(master(&bench).0, (1_080, 1_920));
    bench.press("export_delivery", EXPORT);
    bench.press("export_delivery_master", EXPORT);
    assert_eq!(bench.app.export_dialog.delivery_aspect, None);
    assert_eq!(master(&bench).0, (1_920, 1_080));
}
