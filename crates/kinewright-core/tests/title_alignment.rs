use kinewright_core::*;

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle;

const TITLE: ClipId = ClipId(1);
const FRAME: (u32, u32) = (1_920, 1_080);

fn fixture(title: Title) -> Document {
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
            title,
        },
    ] {
        operation.apply_with_history_oracle(&mut document).unwrap();
    }
    document
}

fn set(name: &str, value: &str) -> Operation {
    Operation::SetTitleParam {
        clip: TITLE,
        name: name.into(),
        value: ParamValue::Text(value.into()),
    }
}

fn title(document: &Document) -> &Title {
    let ClipContent::Title(title) = &document.tracks[0].clips[0].content else {
        panic!("expected a title clip");
    };
    title
}

fn lower_third(alignment: TitleAlignment, background_scrim: bool) -> Title {
    Title {
        text: "Al\n3 goals".into(),
        position: TitlePosition::LowerThird,
        alignment,
        background_scrim,
        ..Title::default()
    }
}

#[test]
fn a_lower_third_keeps_its_edge_as_the_text_changes() {
    for scrim in [false, true] {
        for resolution in [FRAME, (1_080, 1_920)] {
            let mut document = fixture(lower_third(TitleAlignment::Center, scrim));
            for text in [
                "Al\n3 goals",
                "Alexandria Morgan\n27 goals",
                "Al\n127 goals in 61 games",
            ] {
                set("text", text)
                    .apply_with_history_oracle(&mut document)
                    .unwrap();
                let layout = |alignment: &str| {
                    let mut document = document.clone();
                    set("alignment", alignment).apply(&mut document).unwrap();
                    title_layout(title(&document), resolution).unwrap()
                };
                let [left, center, right] = ["left", "center", "right"].map(layout);
                let safe = center.safe_bounds;
                assert_eq!(left.visual_bounds.left, safe.left, "{text:?}");
                assert_eq!(right.visual_bounds.right, safe.right, "{text:?}");
                assert_eq!(center, title_layout(title(&document), resolution).unwrap());
                for moved in [left, right] {
                    assert!(safe.contains(moved.visual_bounds));
                    // Only the horizontal place differs from the old layout.
                    let shift = center.text_bounds.left - moved.text_bounds.left;
                    let back = |bounds: TitlePixelBounds| TitlePixelBounds {
                        left: bounds.left + shift,
                        right: bounds.right + shift,
                        ..bounds
                    };
                    assert_ne!(shift, 0);
                    assert_eq!(
                        TitleLayout {
                            text_bounds: back(moved.text_bounds),
                            visual_bounds: back(moved.visual_bounds),
                            ..moved
                        },
                        center
                    );
                }
            }
        }
    }
}

#[test]
fn alignment_is_set_read_saved_and_kept_through_a_split() {
    let original = fixture(lower_third(TitleAlignment::Center, true));
    for (name, alignment) in [
        ("left", TitleAlignment::Left),
        ("right", TitleAlignment::Right),
        ("center", TitleAlignment::Center),
    ] {
        let mut document = original.clone();
        set("alignment", name)
            .apply_with_history_oracle(&mut document)
            .unwrap();
        assert_eq!(title(&document).alignment, alignment);
        assert_eq!(
            title_parameter_value(title(&document), "alignment"),
            Some(ParamValue::Text(name.into()))
        );
        assert_eq!(
            title(&document).evaluated_at(TimeCode(3), TimeCode(40)),
            *title(&document)
        );

        let saved = serde_json::to_value(&document).unwrap();
        let field = &saved["tracks"][0]["clips"][0]["content"];
        let expected =
            (alignment != TitleAlignment::Center).then(|| format!("\"alignment\":\"{name}\""));
        match &expected {
            Some(expected) => assert!(field.to_string().contains(expected)),
            None => assert!(!field.to_string().contains("alignment")),
        }
        assert_eq!(serde_json::from_value::<Document>(saved).unwrap(), document);

        Operation::SplitClip {
            clip: TITLE,
            at: TimeCode(9),
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        for clip in &document.tracks[0].clips {
            assert!(
                matches!(&clip.content, ClipContent::Title(title) if title.alignment == alignment)
            );
        }
    }
}

#[test]
fn a_bad_alignment_is_refused_without_an_edit() {
    let document = fixture(lower_third(TitleAlignment::Right, true));
    let integer = Operation::SetTitleParam {
        clip: TITLE,
        name: "alignment".into(),
        value: ParamValue::Integer(0),
    };
    for operation in [
        set("alignment", "Left"),
        set("alignment", "justify"),
        integer,
    ] {
        let mut after = document.clone();
        assert!(matches!(
            operation.apply(&mut after),
            Err(OpError::InvalidTitleParamType { .. })
        ));
        assert_eq!(after, document);
    }
}

#[test]
fn a_caption_preset_is_centered_and_a_new_alignment_leaves_it() {
    let mut document = fixture(lower_third(TitleAlignment::Left, true));
    set("caption_preset", "clean")
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(*title(&document), CaptionPreset::Clean.title("Al\n3 goals"));
    assert_eq!(title(&document).alignment, TitleAlignment::Center);

    set("alignment", "left")
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(title(&document).caption_preset, None);

    let mismatched = Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(50),
        duration: TimeCode(10),
        title: Title {
            alignment: TitleAlignment::Left,
            ..CaptionPreset::Clean.title("Caption")
        },
    };
    assert!(matches!(
        mismatched.apply(&mut document.clone()),
        Err(OpError::CaptionPresetMismatch { .. })
    ));
}

/// Undo history charges every clip at this size.
#[test]
fn alignment_does_not_grow_a_clip() {
    assert!(size_of::<Clip>() <= 240, "{}", size_of::<Clip>());
}

#[test]
fn dense_captions_and_transitions_fit_the_original_history_budget() {
    use kinewright_core::undo::{History, RetentionPolicy, RoleBounds};
    const COUNT: i64 = 16_384;
    // Both tracks approach the same limit. Longer captions straddle
    // a power of two when the document is decoded.
    for (long, fade) in [(14_336, false), (10_752, true)] {
        let mut document = fixture(Title::default());
        let sample = document.tracks[0].clips[0].clone();
        document.tracks[0].clips = (0..COUNT)
            .map(|at| {
                let mut clip = sample.clone();
                clip.id = ClipId(u64::try_from(at + 1).unwrap());
                clip.timeline_start = TimeCode(at * 40);
                let ClipContent::Title(title) = &mut clip.content else {
                    unreachable!()
                };
                title.set_text("x".repeat(if at < long { 129 } else { 65 }));
                clip.transition_in = fade.then(|| Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(8),
                });
                clip
            })
            .collect();
        document.duration = TimeCode(COUNT * 40);
        document.validate().unwrap();
        let saved = serde_json::to_vec(&document).unwrap();
        let reopened: Document = serde_json::from_slice(&saved).unwrap();
        assert_eq!(reopened, document);
        let mut history =
            History::new(reopened, RetentionPolicy::NeverFold, RoleBounds::ORDINARY).unwrap();
        history
            .execute(Command::Do(set("text", "Interview")))
            .unwrap();
        assert_eq!(title(history.document()).text.as_ref(), "Interview");
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &document);
    }
}
