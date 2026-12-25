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
    assert!(bench.shows("23.976 frames per second"));
    let film = Rational::new(24_000, 1_001).unwrap();
    bench.app.project_settings.as_mut().unwrap().draft.fps = film;
    bench.frame(vec![escape()], SETTINGS);
    apply(&mut bench);
    assert_eq!(bench.document().fps, film, "{}", bench.app.status);
}

fn escape() -> egui::Event {
    egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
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
