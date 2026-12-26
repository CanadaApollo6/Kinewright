use kinewright_core::{
    undo::{History, RetentionPolicy, RoleBounds, document_capacity_bytes},
    *,
};

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle;

const TITLE: ClipId = ClipId(1);
const SOLID: ClipId = ClipId(2);

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn curve(keys: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: keys.iter().map(|(at, value)| key(*at, *value)).collect(),
    }
}

fn reveal(clip: ClipId, keys: &[(i64, i64)]) -> Operation {
    Operation::SetTitleRevealCurve {
        clip,
        curve: Some(curve(keys)),
    }
}

/// A 40-frame title at frame 0 and a solid clip after it.
fn fixture(text: &str) -> Document {
    let mut document = Document::default();
    for operation in [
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
            duration: TimeCode(40),
            title: Title {
                text: text.into(),
                ..Title::default()
            },
        },
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(50),
            duration: TimeCode(10),
            color: SolidColor {
                r: 10,
                g: 20,
                b: 30,
            },
        },
    ] {
        operation.apply_with_history_oracle(&mut document).unwrap();
    }
    document
}

fn title(document: &Document, clip: ClipId) -> &Title {
    let clip = document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|candidate| candidate.id == clip)
        .unwrap();
    let ClipContent::Title(title) = &clip.content else {
        panic!("expected a title clip");
    };
    title
}

/// Words shown at each project frame, `None` where no title is.
fn words_by_frame(document: &Document, frames: i64) -> Vec<Option<usize>> {
    (0..frames)
        .map(|frame| {
            document.tracks[0].clips.iter().find_map(|clip| {
                let local = frame - clip.timeline_start.0;
                let ClipContent::Title(title) = &clip.content else {
                    return None;
                };
                (0..clip.source_range.end.0 - clip.source_range.start.0)
                    .contains(&local)
                    .then(|| {
                        let shown = title.evaluated_at(TimeCode(local), TimeCode(40));
                        assert_eq!(shown.words_revealed_curve, None);
                        usize::from(shown.words_revealed).min(title.word_count())
                    })
            })
        })
        .collect()
}

#[test]
fn words_appear_whole_and_in_order() {
    let mut document = fixture("One  two\nthree four");
    reveal(TITLE, &[(0, 0), (8, 4)])
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(
        words_by_frame(&document, 10),
        [0, 1, 1, 2, 2, 3, 3, 4, 4, 4].map(Some)
    );

    let title = title(&document, TITLE);
    let characters = |at| {
        title
            .evaluated_at(TimeCode(at), TimeCode(40))
            .revealed_characters()
    };
    assert_eq!(characters(0), Some(0));
    assert_eq!(characters(1), Some(3));
    assert_eq!(characters(3), Some(6));
    assert_eq!(characters(5), Some(11));
    assert_eq!(
        characters(8),
        None,
        "a finished reveal is an ordinary title"
    );
    assert_eq!(
        title.evaluated_at(TimeCode(1), TimeCode(40)),
        title.evaluated_at(TimeCode(2), TimeCode(40)),
        "equal counts share one raster"
    );
    let finished = title.evaluated_at(TimeCode(39), TimeCode(40));
    assert_eq!(
        (finished.words_revealed, &finished.text),
        (TITLE_MAX_WORDS, &title.text)
    );
}

#[test]
fn a_fixed_count_shows_until_a_curve_replaces_it() {
    let mut document = fixture("One two three");
    let set = |value| Operation::SetTitleParam {
        clip: TITLE,
        name: "words_revealed".into(),
        value: ParamValue::Integer(value),
    };
    set(1).apply_with_history_oracle(&mut document).unwrap();
    assert_eq!(words_by_frame(&document, 2), [Some(1), Some(1)]);
    reveal(TITLE, &[(0, 2)])
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(words_by_frame(&document, 2), [Some(2), Some(2)]);
    Operation::SetTitleRevealCurve {
        clip: TITLE,
        curve: None,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(words_by_frame(&document, 2), [Some(1), Some(1)]);

    set(i64::from(TITLE_MAX_WORDS))
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(document, fixture("One two three"), "256 is the default");
}

#[test]
fn an_old_title_loads_draws_and_saves_unchanged() {
    let document = fixture("Lower third");
    let saved = serde_json::to_string(&document).unwrap();
    assert!(!saved.contains("words_revealed"));
    let reopened: Document = serde_json::from_str(&saved).unwrap();
    assert_eq!(serde_json::to_string(&reopened).unwrap(), saved);
    let title = title(&reopened, TITLE);
    assert_eq!(&title.evaluated_at(TimeCode(5), TimeCode(40)), title);
    assert_eq!(title.revealed_characters(), None);
    assert_eq!(
        title_parameter_value(title, "words_revealed"),
        Some(ParamValue::Integer(256))
    );
}

#[test]
fn only_the_default_count_is_left_out_of_a_saved_title() {
    let mut saved = serde_json::to_value(Title::default()).unwrap();
    assert!(saved.get("words_revealed").is_none());
    for words in [0, 1, TITLE_MAX_WORDS - 1, TITLE_MAX_WORDS] {
        saved["words_revealed"] = words.into();
        let title: Title = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(title.words_revealed, words);
        let encoded = serde_json::to_value(&title).unwrap();
        if words == TITLE_MAX_WORDS {
            assert!(encoded.get("words_revealed").is_none());
        } else {
            assert_eq!(encoded["words_revealed"], words);
        }
    }

    let schema = serde_json::to_value(schemars::schema_for!(Title)).unwrap();
    let field = &schema["properties"]["words_revealed"];
    assert_eq!(
        (&field["default"], &field["minimum"], &field["maximum"]),
        (&256.into(), &0.into(), &256.into())
    );
    let required = schema["required"].as_array().unwrap();
    assert!(!required.contains(&"words_revealed".into()));
}

#[test]
fn bad_reveals_are_refused_without_an_edit() {
    let document = fixture("One two");
    let refuse = |operation: &Operation| {
        let mut after = document.clone();
        let error = operation.apply(&mut after).unwrap_err();
        assert_eq!(after, document);
        error
    };
    assert_eq!(
        refuse(&reveal(SOLID, &[(0, 0)])),
        OpError::NotTitleClip(SOLID)
    );
    for value in [-1, 257] {
        assert!(matches!(
            refuse(&reveal(TITLE, &[(0, value)])),
            OpError::TitleParamOutOfRange { .. }
        ));
        assert!(matches!(
            refuse(&Operation::SetTitleParam {
                clip: TITLE,
                name: "words_revealed".into(),
                value: ParamValue::Integer(value),
            }),
            OpError::TitleParamOutOfRange { .. }
        ));
    }
    assert!(matches!(
        refuse(&Operation::AddTitle {
            track: TrackId(1),
            at: TimeCode(60),
            duration: TimeCode(10),
            title: Title {
                text: "One two".into(),
                words_revealed: TITLE_MAX_WORDS + 1,
                ..Title::default()
            },
        }),
        OpError::TitleParamOutOfRange { .. }
    ));
    for keys in [&[][..], &[(5, 0), (5, 1)], &[(5, 0), (4, 1)]] {
        assert!(matches!(
            refuse(&reveal(TITLE, keys)),
            OpError::InvalidEffectAutomation { .. }
        ));
    }

    let omitted = serde_json::json!({ "SetTitleRevealCurve": { "clip": 1 } });
    assert!(serde_json::from_value::<Operation>(omitted).is_err());
    let cleared = serde_json::json!({ "SetTitleRevealCurve": { "clip": 1, "curve": null } });
    assert_eq!(
        serde_json::from_value::<Operation>(cleared).unwrap(),
        Operation::SetTitleRevealCurve {
            clip: TITLE,
            curve: None
        }
    );
}

#[test]
fn a_reveal_is_one_undo_and_its_storage_is_charged() {
    // A clone has no spare capacity, as after an edit.
    let before = fixture("One two").clone();
    let operation = reveal(TITLE, &[(0, 0), (12, 2)]);
    let mut after = before.clone();
    operation.apply(&mut after).unwrap();
    assert!(
        document_capacity_bytes(&after).unwrap()
            >= document_capacity_bytes(&before).unwrap()
                + (size_of::<AutomationCurve>() + 2 * size_of::<Keyframe>()) as u64
    );

    let mut history =
        History::new(before.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    history.execute(Command::Do(operation)).unwrap();
    assert_eq!(*history.document().as_ref(), after);
    history.execute(Command::Undo).unwrap();
    assert_eq!(*history.document().as_ref(), before);
    history.execute(Command::Redo).unwrap();
    assert_eq!(*history.document().as_ref(), after);
}

#[test]
fn split_and_trim_keep_each_word_on_its_frame() {
    let mut document = fixture("One two three four five");
    reveal(TITLE, &[(0, 0), (20, 5)])
        .apply_with_history_oracle(&mut document)
        .unwrap();
    let whole = words_by_frame(&document, 40);

    let mut split = document.clone();
    Operation::SplitClip {
        clip: TITLE,
        at: TimeCode(9),
    }
    .apply_with_history_oracle(&mut split)
    .unwrap();
    assert_eq!(split.tracks[0].clips.len(), 3);
    assert_eq!(words_by_frame(&split, 40), whole);

    let trim = |document: &mut Document, start| {
        Operation::TrimClip {
            clip: TITLE,
            new_source: TimeCode(start)..TimeCode(40),
        }
        .apply_with_history_oracle(document)
        .unwrap();
    };
    trim(&mut document, 7);
    let clip = &document.tracks[0].clips[0];
    let start = usize::try_from(clip.timeline_start.0).unwrap();
    assert_eq!(
        words_by_frame(&document, 40)[start..start + 33],
        whole[7..],
        "a trim cuts words off the front and keeps the rest in time"
    );
}

#[test]
fn longer_text_still_finishes_revealing() {
    let cases: [(&[_], &str, &[i64]); 4] = [
        // Finished on the last word, so it finishes on the new one.
        (&[(0, 0), (10, 2)], "One two three four", &[0, 4]),
        // In and out again: every key at the top rises.
        (&[(0, 0), (10, 2), (20, 2), (30, 0)], "a b c", &[0, 3, 3, 0]),
        // Stopped at the first word on purpose.
        (&[(0, 0), (10, 1)], "One two three four", &[0, 1]),
        // Shorter text needs no change.
        (&[(0, 0), (10, 2)], "One", &[0, 2]),
    ];
    for (keys, text, expected) in cases {
        let mut document = fixture("One two");
        reveal(TITLE, keys)
            .apply_with_history_oracle(&mut document)
            .unwrap();
        Operation::SetTitleParam {
            clip: TITLE,
            name: "text".into(),
            value: ParamValue::Text(text.into()),
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        let values: Vec<i64> = title(&document, TITLE)
            .words_revealed_curve
            .as_ref()
            .unwrap()
            .keyframes
            .iter()
            .map(|key| key.value)
            .collect();
        assert_eq!(values, expected, "{text}");
    }
}
