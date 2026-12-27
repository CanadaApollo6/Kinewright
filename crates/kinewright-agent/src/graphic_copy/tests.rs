use kinewright_core::{
    AssetId, AudioMix, AutomationCurve, BlendMode, Command, Effect, EffectId, Event, FreezeFrame,
    Keyframe, KeyframeInterpolation, LinkId, Marker, MarkerId, MotionFollower, MotionSample,
    MotionTarget, MotionTrack, Query, QueryResult, Rational, Title, TitleAlignment, TrackMix,
    TrackMotion, Transition, apply_batch,
};
use kinewright_project::operation_actor::Core;

use super::*;

mod built_in;
mod mattes;
mod overlap;
mod parents;
mod shapes;
mod timing;

const CARD: CompositeId = CompositeId(1);
const BAR: ClipId = ClipId(1);
const PERSON: ClipId = ClipId(2);
const ROLE: ClipId = ClipId(3);
const LOOK: ClipId = ClipId(4);
const TEAL: SolidColor = SolidColor {
    r: 0,
    g: 128,
    b: 128,
};
const RED: SolidColor = SolidColor { r: 200, g: 0, b: 0 };

fn lane(id: u64, kind: TrackKind, name: &str) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind,
            name: Some(name.to_owned()),
            sync_lock: id != 3,
            clips: Vec::new(),
        },
    }
}

fn curve(keys: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: keys
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

fn effect(id: u64, name: &str, parameter: &str, keys: &[(i64, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.to_owned(),
        parameters: BTreeMap::from([(parameter.to_owned(), ParamValue::Integer(keys[0].1))]),
        keyframes: BTreeMap::from([(parameter.to_owned(), curve(keys))]),
        enabled: true,
        enabled_curve: None,
    }
}

fn solid(track: u64, at: i64, duration: i64, color: SolidColor) -> Operation {
    Operation::AddSolidClip {
        track: TrackId(track),
        timeline_start: TimeCode(at),
        duration: TimeCode(duration),
        color,
    }
}

fn words(track: u64, at: i64, duration: i64, title: Title) -> Operation {
    Operation::AddTitle {
        track: TrackId(track),
        at: TimeCode(at),
        duration: TimeCode(duration),
        title,
    }
}

/// An empty main video track, and a 60-frame lower third that uses every kind
/// of layer and every setting a copy keeps.
fn project() -> Document {
    let mut document = Document::default();
    let mut switched = effect(9, "opacity", "percent", &[(0, 40), (10, 90)]);
    switched.enabled = false;
    switched.enabled_curve = Some(curve(&[(0, 0), (4, 1)]));
    let inside = [
        lane(2, TrackKind::Video, "Bar"),
        lane(3, TrackKind::Video, "Words"),
        lane(4, TrackKind::Video, "Look"),
        lane(5, TrackKind::Audio, "Empty"),
        solid(2, 0, 60, TEAL),
        words(
            3,
            5,
            25,
            Title {
                text: "Ada Lovelace".into(),
                alignment: TitleAlignment::Left,
                background_scrim: false,
                fade_out_frames: TimeCode(4),
                words_revealed_curve: Some(Box::new(curve(&[(0, 0), (10, 2)]))),
                ..Title::default()
            },
        ),
        words(
            3,
            30,
            30,
            Title {
                text: "Analyst".into(),
                ..Title::default()
            },
        ),
        Operation::AddAdjustmentClip {
            track: TrackId(4),
            timeline_start: TimeCode(10),
            duration: TimeCode(20),
            effects: vec![effect(1, "opacity", "percent", &[(0, 10), (5, 100)])],
        },
        Operation::AddEffect {
            clip: BAR,
            effect: effect(7, "transform", "x_percent", &[(0, -100), (12, 0)]),
        },
        Operation::AddEffect {
            clip: BAR,
            effect: switched,
        },
        Operation::SetClipBlendMode {
            clip: BAR,
            blend_mode: BlendMode::Screen,
        },
        Operation::SetClipEnabledCurve {
            clip: BAR,
            curve: Some(curve(&[(0, 1), (50, 0)])),
        },
        Operation::AddTransition {
            clip: PERSON,
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(6),
            },
        },
        Operation::SetClipEnabled {
            clip: ROLE,
            enabled: false,
        },
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(3),
                position: TimeCode(12),
                label: "Name is in".to_owned(),
                color_token: 1,
            },
        },
    ];
    let mut operations = vec![
        lane(1, TrackKind::Video, "Main"),
        Operation::AddComposite {
            composite: CARD,
            name: "Lower third".to_owned(),
        },
    ];
    operations.extend(inside.map(|step| step.inside(CARD)));
    apply_batch(&mut document, &operations).unwrap();
    document
}

fn applied(document: &Document, plan: &Plan) -> Document {
    let mut after = document.clone();
    apply_batch(&mut after, &plan.operations).unwrap();
    after
}

/// A shot's video tracks with the ids that every copy has to change removed.
fn look(document: &Document, shot: CompositeId) -> Vec<Track> {
    let mut tracks = document.composite(shot).unwrap().tracks.clone();
    tracks.retain(|track| track.kind == TrackKind::Video);
    for track in &mut tracks {
        track.id = TrackId(0);
        for clip in &mut track.clips {
            clip.id = ClipId(0);
        }
    }
    tracks
}

fn title_text(clip: ClipId, value: &str) -> Field {
    Field::Text {
        clip,
        value: value.to_owned(),
    }
}

fn copy(document: &Document, name: &str, changes: &[Field]) -> Result<Plan, String> {
    plan(document, CARD, name, TimeCode(100), None, changes, None)
}

/// Edit the stored template and check that every entry point refuses it.
fn refusal(edit: impl FnOnce(&mut Document)) -> String {
    let mut document = project();
    edit(&mut document);
    let refused = copy(&document, "Copy", &[]).unwrap_err();
    assert_eq!(fields(&document, CARD).unwrap_err(), refused);
    assert_eq!(all_fields(&document, CARD).unwrap_err(), refused);
    refused
}

fn choose(document: &mut Document, chosen: &[(ClipId, &str)]) {
    Operation::SetTemplateFields {
        composite: CARD,
        fields: selected(chosen),
    }
    .apply(document)
    .unwrap();
}

fn selected(chosen: &[(ClipId, &str)]) -> TemplateFields {
    TemplateFields::Selected(
        chosen
            .iter()
            .map(|(clip, name)| TemplateField {
                clip: *clip,
                name: (*name).to_owned(),
                outline: false,
            })
            .collect(),
    )
}

#[test]
fn two_columns_fill_named_fields_without_resetting_other_edits() {
    let mut doc = project();
    choose(
        &mut doc,
        &[(PERSON, "Player"), (BAR, "Accent"), (ROLE, "Yards")],
    );
    let mut draft = fields(&doc, CARD).unwrap();
    draft[0] = title_text(PERSON, "Brock Bowers");
    let rows = "yards\t1,194\r\nACCENT\t#c80000\r\n";
    assert_eq!(
        fill_from_table(&doc.composites[0], &mut draft, rows).unwrap(),
        2
    );
    assert_eq!(
        draft,
        [
            title_text(PERSON, "Brock Bowers"),
            Field::Color {
                clip: BAR,
                value: RED
            },
            title_text(ROLE, "1,194"),
        ]
    );
    let placed = copy(&doc, "First", &draft).unwrap();
    let next = applied(&doc, &placed);
    let mut second = fields(&next, placed.composite).unwrap();
    let shot = next.composite(placed.composite).unwrap();
    fill_from_table(shot, &mut second, "Player\tGeorge Kittle\nYards\t1,106").unwrap();
    assert_ne!(second[0].part().clip, PERSON);
    assert_eq!(
        second[0],
        title_text(second[0].part().clip, "George Kittle")
    );
}

#[test]
fn a_bad_row_leaves_the_whole_draft_untouched() {
    let mut doc = project();
    let mut draft = fields(&doc, CARD).unwrap();
    assert!(fill_from_table(&doc.composites[0], &mut draft, "Layer 2\tAda").is_err());
    choose(&mut doc, &[(PERSON, "Player"), (BAR, "Accent")]);
    let before = fields(&doc, CARD).unwrap();
    for bad in [
        "player\tDuplicate",
        "\t",
        "Role\tFixed",
        "Accent\t#000",
        "Accent\t#+12345",
        "Accent\t#12é45",
        "Missing tab",
        "Accent\t#ff0000\textra",
        "Accent\t",
    ] {
        let mut draft = before.clone();
        let rows = format!("Player\tNew name\n{bad}");
        let err = fill_from_table(&doc.composites[0], &mut draft, &rows).unwrap_err();
        assert!(err.starts_with("Row 2"), "{err}");
        assert_eq!(draft, before, "{bad:?}");
    }
    let mut draft = before.clone();
    let rows = format!("Accent\t#123456\nPlayer\t{}", "a".repeat(513));
    assert!(fill_from_table(&doc.composites[0], &mut draft, &rows).is_err());
    assert_eq!(draft, before);
    assert!(fill_from_table(&doc.composites[0], &mut draft, "").is_err());
}

fn field_edits(plan: &Plan) -> usize {
    plan.operations
        .iter()
        .filter(|step| matches!(step.edit(), Operation::SetTemplateFields { .. }))
        .count()
}

fn layer(document: &mut Document, id: ClipId) -> &mut Clip {
    document.composites[0]
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == id)
        .unwrap()
}

#[test]
fn the_form_lists_each_title_and_solid() {
    assert_eq!(
        fields(&project(), CARD).unwrap(),
        [
            Field::Color {
                clip: BAR,
                value: TEAL
            },
            title_text(PERSON, "Ada Lovelace"),
            title_text(ROLE, "Analyst"),
        ]
    );
}

#[test]
fn an_unchanged_copy_looks_exactly_like_the_original() {
    let document = project();
    let all = fields(&document, CARD).unwrap();
    for changes in [&[][..], &all[..]] {
        let plan = copy(&document, "  Copy  ", changes).unwrap();
        assert_eq!(document, project(), "planning changes nothing");
        assert!(
            !plan
                .operations
                .iter()
                .any(|step| matches!(step.edit(), Operation::SetTitleParam { .. }))
        );

        let after = applied(&document, &plan);
        after.validate().unwrap();
        assert_eq!(look(&after, plan.composite), look(&document, CARD));
        assert_eq!(after.composite(CARD), document.composite(CARD));
        let made = after.composite(plan.composite).unwrap();
        let original = document.composite(CARD).unwrap();
        assert_eq!(made.name, "Copy");
        assert_eq!(field_edits(&plan), 0);
        assert_eq!(made.template_fields, TemplateFields::All);
        assert_eq!(made.markers, original.markers);
        assert_eq!(
            (made.fps, made.resolution, made.duration),
            (original.fps, original.resolution, original.duration)
        );

        let shown = after.clip(plan.clip).unwrap();
        assert_eq!(
            *shown,
            Clip::showing(
                plan.clip,
                ClipContent::Composite(plan.composite),
                TimeCode(0)..TimeCode(60),
                TimeCode(100),
            )
        );
        assert_eq!(plan.duration, TimeCode(60));
        assert_eq!(after.duration, TimeCode(160));
    }
}

#[test]
fn new_words_and_colours_change_only_the_copy() {
    let document = project();
    let plan = copy(
        &document,
        "Grace",
        &[
            title_text(PERSON, "Rear Admiral Grace Hopper"),
            Field::Color {
                clip: BAR,
                value: RED,
            },
        ],
    )
    .unwrap();
    let after = applied(&document, &plan);
    assert_eq!(after.composite(CARD), document.composite(CARD));

    let mut expected = look(&document, CARD);
    expected[0].clips[0].content = ClipContent::Solid(RED);
    let ClipContent::Title(title) = &mut expected[1].clips[0].content else {
        panic!("the name is a title");
    };
    title.text = "Rear Admiral Grace Hopper".into();
    title.words_revealed_curve = Some(Box::new(curve(&[(0, 0), (10, 4)])));
    assert_eq!(look(&after, plan.composite), expected);
}

#[test]
fn the_author_chooses_which_fields_a_copy_offers() {
    let mut document = project();
    let every = fields(&document, CARD).unwrap();
    choose(&mut document, &[(ROLE, "Job"), (BAR, "Accent")]);
    let offered = [
        title_text(ROLE, "Analyst"),
        Field::Color {
            clip: BAR,
            value: TEAL,
        },
    ];
    assert_eq!(fields(&document, CARD).unwrap(), offered);
    assert_eq!(all_fields(&document, CARD).unwrap(), every);

    copy(&document, "Copy", &offered).unwrap();
    // Even the value it already has is refused for a fixed layer.
    let fixed = title_text(PERSON, "Ada Lovelace");
    let refused = copy(&document, "Copy", &[fixed]).unwrap_err();
    assert!(refused.contains("Layer 2 is fixed"), "{refused}");

    Operation::SetTemplateFields {
        composite: CARD,
        fields: TemplateFields::All,
    }
    .apply(&mut document)
    .unwrap();
    assert_eq!(fields(&document, CARD).unwrap(), every);
}

#[test]
fn copies_and_their_copies_keep_the_chosen_fields() {
    let mut document = project();
    choose(&mut document, &[(ROLE, "Job"), (BAR, "Accent")]);
    let mut source = CARD;
    for (name, job, at) in [("First", "One", 100), ("Second", "Two", 200)] {
        let Field::Text { clip: role, .. } = fields(&document, source).unwrap()[0] else {
            panic!("the job is a title");
        };
        let change = title_text(role, job);
        let plan = plan(&document, source, name, TimeCode(at), None, &[change], None).unwrap();
        assert_eq!(field_edits(&plan), 1);
        let after = applied(&document, &plan);
        after.validate().unwrap();
        assert_eq!(after.composite(source), document.composite(source));

        let made = after.composite(plan.composite).unwrap();
        let (bar, role) = (made.tracks[0].clips[0].id, made.tracks[1].clips[1].id);
        assert_eq!(
            made.template_fields,
            selected(&[(role, "Job"), (bar, "Accent")])
        );
        assert_eq!(
            fields(&after, plan.composite).unwrap(),
            [
                title_text(role, job),
                Field::Color {
                    clip: bar,
                    value: TEAL
                },
            ]
        );
        document = after;
        source = plan.composite;
    }
}

#[test]
fn a_template_with_no_fields_allows_only_identical_copies() {
    let mut document = project();
    choose(&mut document, &[]);
    let mut source = CARD;
    for (name, at) in [("First", 100), ("Second", 200)] {
        assert!(fields(&document, source).unwrap().is_empty());
        for change in all_fields(&document, source).unwrap() {
            let refused =
                plan(&document, source, name, TimeCode(at), None, &[change], None).unwrap_err();
            assert!(refused.contains("is fixed"), "{refused}");
        }
        let plan = plan(&document, source, name, TimeCode(at), None, &[], None).unwrap();
        document = applied(&document, &plan);
        assert_eq!(look(&document, plan.composite), look(&document, CARD));
        source = plan.composite;
        assert_eq!(
            document.composite(source).unwrap().template_fields,
            selected(&[])
        );
    }
}

#[test]
fn copies_are_edited_separately() {
    let mut document = project();
    let first = copy(&document, "First", &[title_text(ROLE, "One")]).unwrap();
    document = applied(&document, &first);
    let second = plan(&document, CARD, "Second", TimeCode(160), None, &[], None).unwrap();
    document = applied(&document, &second);
    assert_eq!(first.track, second.track);
    let before = document.clone();

    let Field::Text { clip, .. } = fields(&document, first.composite).unwrap()[2].clone() else {
        panic!("the role is a title");
    };
    Operation::SetTitleParam {
        clip,
        name: "text".to_owned(),
        value: ParamValue::Text("Edited".to_owned()),
    }
    .inside(first.composite)
    .apply(&mut document)
    .unwrap();
    assert_ne!(
        document.composite(first.composite),
        before.composite(first.composite)
    );
    for untouched in [CARD, second.composite] {
        assert_eq!(document.composite(untouched), before.composite(untouched));
    }
    // A copy can be copied again.
    let third = plan(
        &document,
        first.composite,
        "Third",
        TimeCode(300),
        None,
        &[],
        None,
    )
    .unwrap();
    assert_eq!(
        look(&applied(&document, &third), third.composite),
        look(&document, first.composite)
    );
}

#[test]
fn one_undo_removes_the_copy_and_redo_and_reopening_keep_it() {
    let mut document = project();
    solid(1, 90, 20, TEAL).apply(&mut document).unwrap();
    let plan = copy(&document, "Copy", &[title_text(PERSON, "Grace M Hopper")]).unwrap();
    assert!(plan.creates_track);

    let core = Core::for_test(document.clone()).unwrap();
    let read = || match core.request(Command::Query(Query::Document)).unwrap() {
        Event::QueryResult(QueryResult::Document(document)) => document,
        event => panic!("unexpected event: {event:?}"),
    };
    let after = applied(&document, &plan);
    core.request(Command::DoBatch(plan.operations)).unwrap();
    assert_eq!(*read(), after);
    core.request(Command::Undo).unwrap();
    assert_eq!(*read(), document);
    core.request(Command::Redo).unwrap();
    assert_eq!(*read(), after);

    let saved = serde_json::to_string(&*read()).unwrap();
    let reopened: Document = serde_json::from_str(&saved).unwrap();
    reopened.validate().unwrap();
    assert_eq!(reopened, after);
}

#[test]
fn the_copy_uses_the_top_track_when_it_is_free_or_goes_above_it() {
    let mut document = project();
    apply_batch(
        &mut document,
        &[
            lane(20, TrackKind::Video, "Top"),
            lane(21, TrackKind::Audio, "Sound"),
            solid(20, 90, 10, TEAL),
            solid(20, 160, 10, TEAL),
        ],
    )
    .unwrap();
    let at = |frame, track: Option<u64>| {
        plan(
            &document,
            CARD,
            "Copy",
            TimeCode(frame),
            track.map(TrackId),
            &[],
            None,
        )
    };

    // Frames 100 to 160 fit exactly between the two clips.
    let fits = at(100, None).unwrap();
    assert_eq!((fits.track, fits.creates_track), (TrackId(20), false));
    for frame in [99, 101] {
        // A lower track is free, but the copy would be hidden behind the top one.
        let above = at(frame, None).unwrap();
        assert!(above.creates_track);
        let after = applied(&document, &above);
        let top = after.tracks.last().unwrap();
        assert_eq!((top.id, top.kind), (above.track, TrackKind::Video));
        assert_eq!(top.clips[0].id, above.clip);
    }

    let chosen = at(101, Some(1)).unwrap();
    assert_eq!((chosen.track, chosen.creates_track), (TrackId(1), false));
    for (frame, track, reason) in [
        (101, 20, "already has a clip"),
        (100, 21, "not a video track"),
        (100, 2, "not on the main timeline"),
        (100, 99, "not on the main timeline"),
    ] {
        let refused = at(frame, Some(track)).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }
    assert!(at(0, None).is_ok());
    assert!(at(-1, None).unwrap_err().contains("before frame 0"));
    assert!(at(i64::MAX, None).unwrap_err().contains("last timeline"));
}

#[test]
fn ids_are_unused_by_every_timeline() {
    let mut document = project();
    apply_batch(
        &mut document,
        &[
            Operation::AddComposite {
                composite: CompositeId(8),
                name: "Other".to_owned(),
            },
            lane(70, TrackKind::Video, "Far").inside(CompositeId(8)),
            solid(70, 0, 5, TEAL).inside(CompositeId(8)),
        ],
    )
    .unwrap();
    document.composites[1].tracks[0].clips[0].id = ClipId(40);
    solid(1, 100, 5, TEAL).apply(&mut document).unwrap();

    let plan = copy(&document, "Copy", &[]).unwrap();
    // Clip 41 is on the main timeline, and the copy has four layers.
    assert_eq!(plan.composite, CompositeId(9));
    assert_eq!(plan.clip, ClipId(46));
    assert_eq!(plan.track, TrackId(74));
    applied(&document, &plan).validate().unwrap();
}

#[test]
fn a_trimmed_layer_keeps_its_place_length_and_keys() {
    let mut document = project();
    Operation::TrimClip {
        clip: PERSON,
        new_source: TimeCode(6)..TimeCode(20),
    }
    .inside(CARD)
    .apply(&mut document)
    .unwrap();
    let plan = copy(&document, "Copy", &[]).unwrap();
    let mut expected = look(&document, CARD);
    let person = &mut expected[1].clips[0];
    assert_eq!(person.timeline_start, TimeCode(11));
    person.source_range = TimeCode(0)..TimeCode(14);
    assert_eq!(look(&applied(&document, &plan), plan.composite), expected);
}

#[test]
fn particles_keep_their_age_keys_and_blend_in_a_graphic_copy() {
    let mut document = project();
    let clip = document.next_clip_id().unwrap();
    let inside = [
        lane(6, TrackKind::Video, "Light"),
        Operation::AddParticleClip {
            track: TrackId(6),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(70),
            preset: kinewright_core::ParticlePreset::Sparks,
            effects: vec![effect(1, "particles", "amount", &[(0, 50), (40, 200)])],
        },
        Operation::TrimClip {
            clip,
            new_source: TimeCode(10)..TimeCode(70),
        },
        Operation::MoveClip {
            clip,
            to_track: TrackId(6),
            to: TimeCode::ZERO,
        },
        Operation::SetClipBlendMode {
            clip,
            blend_mode: BlendMode::Normal,
        },
    ];
    apply_batch(&mut document, &inside.map(|op| op.inside(CARD))).unwrap();
    assert!(hold(document.composite(CARD).unwrap()).is_err());
    let plan = copy(&document, "Copy", &[]).unwrap();
    assert_eq!(
        look(&applied(&document, &plan), plan.composite),
        look(&document, CARD)
    );
}

const DISPLAY_PART: &str = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
const FILE_CAMERA: &str = "Orbit@0123456789abcdef0123456789abcdef";

fn trimmed_model() -> (Document, ClipId) {
    let mut document = project();
    let clip = document.next_clip_id().unwrap();
    let model_asset = kinewright_core::ModelAssetId(7);
    document.model_assets.push(kinewright_core::ModelAsset {
        id: model_asset,
        title: "Triangle".into(),
        sha256: "a".repeat(64),
        byte_len: 24,
        source_path: "Triangle.glb".into(),
        triangles: 1,
        animation: Some("Turn".into()),
        ignored_extensions: vec![],
        parts: Some(vec![DISPLAY_PART.into()]),
        cameras: Some(vec![FILE_CAMERA.into()]),
    });
    let inside = [
        lane(6, TrackKind::Video, "Triangle"),
        Operation::AddModelClip {
            model_asset,
            track: TrackId(6),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(70),
            effects: vec![effect(7, "model", "lens_mm", &[(0, 50), (40, 80)])],
        },
        Operation::TrimClip {
            clip,
            new_source: TimeCode(10)..TimeCode(70),
        },
        Operation::MoveClip {
            clip,
            to_track: TrackId(6),
            to: TimeCode::ZERO,
        },
    ];
    apply_batch(&mut document, &inside.map(|op| op.inside(CARD))).unwrap();
    assert!(hold(document.composite(CARD).unwrap()).is_err());
    (document, clip)
}

#[test]
fn a_trimmed_model_keeps_its_animation_clock_lens_screen_and_keyed_floor_in_a_copy() {
    let (mut document, clip) = trimmed_model();
    let plan = copy(&document, "Copy", &[]).unwrap();
    let after = applied(&document, &plan);
    assert_eq!(after.model_assets, document.model_assets);
    assert_eq!(look(&after, plan.composite), look(&document, CARD));

    let shot = CompositeId(2);
    let mut floor = effect(
        8,
        kinewright_core::MODEL_FLOOR_EFFECT,
        "opacity_basis_points",
        &[(0, 500), (35, 5000)],
    );
    floor.enabled_curve = Some(curve(&[(0, 0), (12, 1)]));
    apply_batch(
        &mut document,
        &[
            Operation::AddComposite {
                composite: shot,
                name: "Display".into(),
            },
            lane(7, TrackKind::Video, "Screen").inside(shot),
            solid(7, 0, 60, RED).inside(shot),
            Operation::AddEffect {
                clip,
                effect: floor,
            }
            .inside(CARD),
            Operation::SetModelScreen {
                clip,
                screen: Some(kinewright_core::ModelScreen {
                    part: DISPLAY_PART.into(),
                    shot,
                }),
            }
            .inside(CARD),
        ],
    )
    .unwrap();
    let plan = copy(&document, "Copy with screen", &[]).unwrap();
    let after = applied(&document, &plan);
    assert_eq!(after.composite(shot), document.composite(shot));
    assert_eq!(look(&after, plan.composite), look(&document, CARD));
}

#[test]
fn copied_cameras_keep_the_trimmed_shutter_keys_and_screen_when_the_shot_is_opened() {
    use kinewright_core::{MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera, ModelScreen};

    let (mut document, clip) = trimmed_model();
    let shot = CompositeId(2);
    let screen = ModelScreen {
        shot,
        part: DISPLAY_PART.into(),
    };
    let mut shutter = effect(
        9,
        MODEL_SHUTTER_EFFECT,
        "shutter_degrees",
        &[(0, 60), (32, 300)],
    );
    shutter.enabled_curve = Some(curve(&[(0, 0), (7, 0), (8, 1)]));
    apply_batch(
        &mut document,
        &[
            Operation::AddComposite {
                composite: shot,
                name: "Screen".into(),
            },
            lane(7, TrackKind::Video, "Picture").inside(shot),
            solid(7, 0, 60, RED).inside(shot),
            Operation::SetModelScreen {
                clip,
                screen: Some(screen.clone()),
            }
            .inside(CARD),
            Operation::AddEffect {
                clip,
                effect: shutter,
            }
            .inside(CARD),
        ],
    )
    .unwrap();
    for camera in [
        ModelCamera::File {
            key: FILE_CAMERA.into(),
        },
        ModelCamera::Matched(MatchedCamera {
            lens_um: 35_125,
            tilt_mdeg: -12_000,
            yaw_mdeg: -3_000,
            roll_mdeg: 250,
            center_x_ppm: 1_100_000,
            center_y_ppm: 500_000,
        }),
    ] {
        Operation::SetModelCamera {
            clip,
            camera: Some(camera.clone()),
        }
        .inside(CARD)
        .apply(&mut document)
        .unwrap();
        let plan = copy(&document, "Camera copy", &[]).unwrap();
        let after = applied(&document, &plan);
        let opened = after.opened_at(plan.composite).unwrap();
        let model = opened
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.content.model_asset().is_some())
            .unwrap();
        assert_ne!(model.id, clip);
        assert_eq!(model.content.model_camera(), Some(&camera));
        assert_eq!(model.content.model_screen(), Some(&screen));
        assert_eq!(model.source_range, TimeCode(10)..TimeCode(70));
        let saved = model
            .effects
            .iter()
            .find(|effect| effect.name == MODEL_SHUTTER_EFFECT)
            .unwrap();
        assert!(!saved.is_enabled_at(TimeCode(7)));
        assert!(saved.is_enabled_at(TimeCode(8)));
        assert_eq!(
            saved.integer_parameter_at("shutter_degrees", TimeCode(16)),
            Some(180)
        );
        assert_eq!(look(&after, plan.composite), look(&document, CARD));
    }
}

#[test]
fn silent_tracks_and_their_mix_do_not_stop_a_copy() {
    let mut document = project();
    document.composites[0].audio_mix = AudioMix {
        tracks: vec![TrackMix {
            gain_tenth_db: -60,
            ..TrackMix::neutral(TrackId(5))
        }],
        ..AudioMix::default()
    };
    let plan = copy(&document, "Copy", &[]).unwrap();
    let after = applied(&document, &plan);
    let made = after.composite(plan.composite).unwrap();
    assert!(made.audio_mix.is_empty());
    assert!(
        made.tracks
            .iter()
            .all(|track| track.kind == TrackKind::Video)
    );
}

#[test]
fn shots_a_copy_would_not_match_are_refused() {
    let media = refusal(|document| layer(document, BAR).content = ClipContent::Media);
    assert!(media.contains("media file"), "{media}");
    let freeze = refusal(|document| {
        layer(document, BAR).content = ClipContent::Freeze(FreezeFrame {
            source_frame: TimeCode(0),
        });
    });
    assert!(freeze.contains("media file"), "{freeze}");
    let nested = refusal(|document| {
        layer(document, BAR).content = ClipContent::Composite(CompositeId(7));
    });
    assert!(nested.contains("another shot"), "{nested}");
    let linked = refusal(|document| layer(document, PERSON).link = Some(LinkId(1)));
    assert!(linked.contains("Unlink"), "{linked}");
    let odd = refusal(|document| layer(document, PERSON).audio_gain_tenth_db = -10);
    assert!(odd.contains("cannot keep"), "{odd}");
    let sound = refusal(|document| {
        let mut clip = layer(document, BAR).clone();
        clip.content = ClipContent::Media;
        clip.asset = AssetId(1);
        document.composites[0].tracks[3].clips.push(clip);
    });
    assert!(sound.contains("has sound"), "{sound}");
    let size = refusal(|document| document.composites[0].resolution = (1_080, 1_920));
    assert!(size.contains("frame size"), "{size}");
    let rate = refusal(|document| {
        document.composites[0].fps = Rational::new(25, 1).unwrap();
        document.fps = Rational::new(24, 1).unwrap();
    });
    assert!(rate.contains("frame rate"), "{rate}");
    let wordless = refusal(|document| document.composites[0].tracks[1].clips.clear());
    assert!(wordless.contains("no title"), "{wordless}");
    let missing = refusal(|document| document.composites.clear());
    assert!(missing.contains("no longer"), "{missing}");
    let open = refusal(|document| *document = document.opened_at(CARD).unwrap());
    assert!(open.contains("main timeline"), "{open}");
}

#[test]
fn a_shot_with_too_many_parts_cannot_be_used_as_a_template() {
    let set_markers = |document: &mut Document, markers: u64| {
        document.composites[0].markers = (0..markers)
            .map(|id| Marker {
                id: MarkerId(id),
                position: TimeCode(0),
                label: String::new(),
                color_token: 0,
            })
            .collect();
    };
    // The template has 4 tracks, 4 layers and 3 effects.
    let mut full = project();
    set_markers(&mut full, 117);
    copy(&full, "Copy", &[]).unwrap();
    let refused = refusal(|document| set_markers(document, 118));
    assert!(refused.contains("129") && refused.contains("128"));
}

#[test]
fn motion_track_links_are_refused_but_a_loose_track_is_not() {
    let sample = |frame| MotionSample {
        frame: TimeCode(frame),
        center: [5_000, 5_000],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 9_000,
        held: false,
        pose_carried: false,
        recovered: false,
    };
    let track = |source_clip, followers| MotionTrack {
        timeline: CARD,
        source_clip,
        source_signature: "a".repeat(64),
        center: [5_000, 5_000],
        box_size: [1_000, 1_000],
        step_frames: 10,
        corrections: Vec::new(),
        motion: TrackMotion::Position,
        samples: vec![sample(0), sample(10)],
        followers,
    };
    let follower = MotionFollower {
        clip: BAR,
        effect: EffectId(7),
        target: MotionTarget::Graphic {
            motion: TrackMotion::Position,
        },
        signature: "b".repeat(64),
    };
    let save = |document: &mut Document, track| {
        document.motion_tracks.insert("Hand".to_owned(), track);
        document.validate().unwrap();
    };
    for bound in [track(None, vec![follower]), track(Some(BAR), Vec::new())] {
        let refused = refusal(|document| save(document, bound));
        assert!(refused.contains("motion track"), "{refused}");
    }
    let mut document = project();
    save(&mut document, track(None, Vec::new()));
    copy(&document, "Copy", &[]).unwrap();
}

#[test]
fn names_and_changes_are_checked() {
    let document = project();
    let long = "n".repeat(COMPOSITE_NAME_MAX_BYTES);
    copy(&document, &long, &[]).unwrap();
    for (name, reason) in [
        ("", "Name the new shot"),
        (" \t", "Name the new shot"),
        (" Lower third ", "already a shot"),
        (format!("{long}n").as_str(), "at most"),
    ] {
        let refused = copy(&document, name, &[]).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }

    let colour = |clip| Field::Color { clip, value: RED };
    for (changes, reason) in [
        (vec![title_text(ClipId(99), "x")], "not in this shot"),
        (vec![title_text(BAR, "x")], "not a title"),
        (vec![title_text(LOOK, "x")], "not a title"),
        (vec![colour(PERSON)], "not a solid"),
        (
            vec![title_text(ROLE, "x"), title_text(ROLE, "x")],
            "more than once",
        ),
        (vec![title_text(ROLE, &"x".repeat(513))], "512"),
    ] {
        let refused = copy(&document, "Copy", &changes).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }
    // The main timeline's own clips are not part of the shot.
    let mut document = document;
    solid(1, 0, 5, TEAL).apply(&mut document).unwrap();
    assert!(
        copy(&document, "Copy", &[colour(ClipId(5))])
            .unwrap_err()
            .contains("not in this shot")
    );
    // An emptied line is a one-line lower third.
    copy(&document, "Copy", &[title_text(ROLE, "")]).unwrap();
}

/// A window's values on a mask that shows no window were never seen. A copy
/// leaves them out instead of being refused for them.
#[test]
fn a_copy_leaves_out_window_values_that_never_show() {
    let mut document = project();
    let mask = |id, name: &str| Effect {
        keyframes: BTreeMap::new(),
        ..effect(id, "mask", name, &[(0, 1)])
    };
    let mut hidden = mask(20, "invert");
    let feather = ParamValue::Integer(400);
    (hidden.parameters).insert("window0_feather_basis_points".to_owned(), feather);
    let shown = mask(21, "window_count");
    layer(&mut document, BAR).effects = vec![hidden, shown.clone()];
    layer(&mut document, LOOK).effects = vec![mask(22, "combine_token")];
    document.validate().unwrap();

    let plan = copy(&document, "Copy", &[]).unwrap();
    let after = applied(&document, &plan);
    let made = look(&after, plan.composite);
    let masks: Vec<Vec<&str>> = (made.iter().flat_map(|track| &track.clips))
        .flat_map(|clip| &clip.effects)
        .map(|effect| effect.parameters.keys().map(String::as_str).collect())
        .collect();
    assert_eq!(masks, [vec!["invert"], vec!["window_count"], vec![]]);
}
