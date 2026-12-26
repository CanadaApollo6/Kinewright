use kinewright_core::undo::{History, Record, RetentionPolicy, RoleBounds};
use kinewright_core::*;
use std::mem::size_of;

fn project() -> Document {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let mut doc: Document = serde_json::from_value(cases["AddClip"]["document"].clone()).unwrap();
    doc.tracks[0].kind = TrackKind::Audio;
    doc.media_pool[0].kind = MediaKind::Audio;
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 3203,
        source: 100..200,
        decoded_frames: 1_500_000,
    }
    .apply(&mut doc)
    .unwrap();
    doc
}

fn sample(doc: &Document) -> &SampleAudio {
    doc.tracks[0].clips[0].sample_audio().unwrap()
}

#[test]
fn ordinary_sample_layout_and_settings_json_are_stable() {
    assert_eq!(size_of::<SampleAudio>(), 40);
    let plain = r#"{"at":3203,"source":{"start":100,"end":200},"decoded_frames":1500000}"#;
    assert_eq!(serde_json::to_string(sample(&project())).unwrap(), plain);
    for settings in [
        "",
        r#","settings":{}"#,
        r#","settings":{"envelope":{"offset":0,"length":100,"fade_in":1,"fade_out":2,"gain":[]}}"#,
    ] {
        let bytes = format!("{}{settings}}}", &plain[..plain.len() - 1]);
        let audio: SampleAudio = serde_json::from_str(&bytes).unwrap();
        assert!(audio.spectral_repair().is_none());
        assert_eq!(serde_json::to_string(&audio).unwrap(), bytes);
    }
}

#[test]
fn repair_operation_retains_the_source_rectangle_in_project_json() {
    let mut doc = project();
    let before = serde_json::to_vec(&doc).unwrap();
    let repair = serde_json::json!({
        "frames": {"start": 98, "end": 101},
        "band_hz": {"start": 2930, "end": 3070},
        "attenuation_tenth_db": 300,
        "enabled": true
    });
    let apply = |doc: &mut Document, value: serde_json::Value| {
        let op: Operation = serde_json::from_value(serde_json::json!({
            "EditSampleAudio": {"clip": 1, "edit": {"spectral_repair": {"repair": value}}}
        }))
        .unwrap();
        op.apply(doc).unwrap();
    };
    apply(&mut doc, repair.clone());
    let reopened: Document = serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(reopened, doc);
    assert_eq!(
        serde_json::to_value(sample(&doc)).unwrap()["settings"]["repair"],
        repair
    );
    apply(&mut doc, serde_json::Value::Null);
    assert!(sample(&doc).settings.is_none());
    assert_eq!(serde_json::to_vec(&doc).unwrap(), before);
}

fn correction() -> SpectralCorrection {
    SpectralCorrection {
        frames: 125..175,
        band_hz: 2930..3070,
        attenuation_tenth_db: 300,
        enabled: true,
    }
}

fn edit(id: u64, edit: AudioEdit) -> Operation {
    Operation::EditSampleAudio {
        clip: ClipId(id),
        edit,
    }
}

fn repair(value: Option<SpectralCorrection>) -> Operation {
    edit(1, AudioEdit::SpectralRepair { repair: value })
}

fn history(doc: Document) -> History {
    History::new(doc, RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap()
}

#[test]
fn invalid_repairs_fail_in_edits_batches_and_decoded_documents() {
    let mut doc = project();
    let original = doc.clone();
    let mut journal = history(doc.clone());
    let before = journal.record().encode().unwrap();
    let mut encoded = serde_json::to_value(&doc).unwrap();
    let frames = |start, end| SpectralCorrection {
        frames: start..end,
        ..correction()
    };
    let band = |start, end| SpectralCorrection {
        band_hz: start..end,
        ..correction()
    };
    for invalid in [
        frames(150, 150),
        frames(180, 120),
        frames(0, 1_440_001),
        frames(100, u64::MAX),
        SpectralCorrection {
            enabled: false,
            ..frames(1_499_999, 1_500_001)
        },
        band(80, 80),
        band(81, 80),
        band(24_000, 24_001),
        SpectralCorrection {
            attenuation_tenth_db: 1_201,
            enabled: false,
            ..correction()
        },
    ] {
        let op = repair(Some(invalid.clone()));
        let error = op.apply(&mut doc).unwrap_err();
        assert!(matches!(
            error,
            OpError::InvalidSampleAudio {
                clip: ClipId(1),
                ..
            }
        ));
        assert_eq!(doc, original);
        let batch = Command::DoBatch(vec![repair(Some(correction())), op]);
        assert_eq!(
            journal.execute(batch).unwrap_err(),
            undo::Error::Batch(BatchError::OperationFailed {
                op_number: 2,
                error: error.clone()
            })
        );
        assert_eq!(journal.record().encode().unwrap(), before);

        encoded["tracks"][0]["clips"][0]["content"]["sample_audio"]["settings"] =
            serde_json::json!({"repair": invalid});
        let decoded: Document = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(decoded.validate().unwrap_err(), error);
        let mut record = journal.record();
        record.document = decoded.into();
        assert_eq!(
            Record::decode(&record.encode().unwrap(), RoleBounds::TASK).unwrap_err(),
            undo::Error::InvalidDocument(error)
        );
    }
}

#[test]
fn only_new_active_repairs_require_audible_overlap() {
    let mut doc = project();
    let max = SpectralCorrection {
        frames: 0..1_440_000,
        band_hz: 0..24_000,
        attenuation_tenth_db: 1_200,
        enabled: true,
    };
    for value in [
        max,
        SpectralCorrection {
            frames: 199..201,
            band_hz: 23_999..24_000,
            ..correction()
        },
        SpectralCorrection {
            frames: 200..201,
            attenuation_tenth_db: 0,
            ..correction()
        },
        SpectralCorrection {
            frames: 1_499_999..1_500_000,
            enabled: false,
            ..correction()
        },
    ] {
        repair(Some(value.clone())).apply(&mut doc).unwrap();
        assert_eq!(sample(&doc).spectral_repair(), Some(&value));
    }
    let before = doc.clone();
    for frames in [99..100, 200..201, 1_499_999..1_500_000] {
        let op = repair(Some(SpectralCorrection {
            frames,
            ..correction()
        }));
        assert!(matches!(
            op.apply(&mut doc),
            Err(OpError::InvalidSampleAudio { .. })
        ));
        assert_eq!(doc, before);
    }
}

fn shape() -> Operation {
    edit(
        1,
        AudioEdit::Shape {
            fade_in: 5,
            fade_out: 3,
            gain: vec![SampleGain {
                at: 50,
                tenth_db: -60,
            }],
        },
    )
}

#[test]
fn repair_and_envelope_share_one_charged_box_until_both_are_cleared() {
    let mut doc = project();
    let capacity = |doc: &Document| undo::clip_capacity_bytes(&doc.tracks[0].clips[0]).unwrap();
    let plain = capacity(&doc);
    let clear_shape = edit(
        1,
        AudioEdit::Shape {
            fade_in: 0,
            fade_out: 0,
            gain: vec![],
        },
    );
    repair(Some(correction())).apply(&mut doc).unwrap();
    let repaired = capacity(&doc);
    assert_eq!(
        repaired - plain,
        size_of::<SourceAudioSettings>() as u64 + 16
    );
    shape().apply(&mut doc).unwrap();
    let both = capacity(&doc);
    assert!(both > repaired);
    repair(None).apply(&mut doc).unwrap();
    assert_eq!(capacity(&doc), both);
    assert_eq!(sample(&doc).envelope().unwrap().gain[0].tenth_db, -60);
    repair(Some(correction())).apply(&mut doc).unwrap();
    clear_shape.apply(&mut doc).unwrap();
    assert_eq!(sample(&doc).spectral_repair(), Some(&correction()));
    assert_eq!(capacity(&doc), repaired);
    repair(None).apply(&mut doc).unwrap();
    assert!(sample(&doc).settings.is_none());
    assert_eq!(capacity(&doc), plain);
}

fn right(doc: &Document) -> &SampleAudio {
    doc.tracks[0].clips[1].sample_audio().unwrap()
}

#[test]
fn split_and_paste_are_independent_and_join_requires_the_same_repair() {
    let mut doc = project();
    shape().apply(&mut doc).unwrap();
    repair(Some(correction())).apply(&mut doc).unwrap();
    let whole = doc.clone();
    edit(1, AudioEdit::Split { at: 3253 })
        .apply(&mut doc)
        .unwrap();
    assert_eq!(sample(&doc).source, 100..150);
    assert_eq!(right(&doc).source, 150..200);
    assert_eq!(right(&doc).envelope().unwrap().offset, 50);
    assert_eq!(right(&doc).spectral_repair(), Some(&correction()));
    repair(None).apply(&mut doc).unwrap();
    assert_eq!(right(&doc).spectral_repair(), Some(&correction()));
    let separate = doc.clone();
    let join = edit(1, AudioEdit::Join { right: ClipId(2) });
    assert!(matches!(
        join.apply(&mut doc),
        Err(OpError::InvalidSampleAudio { .. })
    ));
    assert_eq!(doc, separate);
    repair(Some(correction())).apply(&mut doc).unwrap();
    join.apply(&mut doc).unwrap();
    assert_eq!(doc, whole);
    let copy = CopiedClips::copy(&doc, &[ClipId(1)].into()).unwrap();
    let plan = copy
        .paste(&doc, TimeCode(5), ThreePointMode::Overwrite)
        .unwrap();
    for operation in plan.operations {
        operation.apply(&mut doc).unwrap();
    }
    repair(None).apply(&mut doc).unwrap();
    assert!(sample(&doc).spectral_repair().is_none());
    assert_eq!(right(&doc).settings, sample(&whole).settings);
}

fn reopen(history: &History) -> History {
    let bytes = history.record().encode().unwrap();
    let reopened = Record::decode(&bytes, RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.record().encode().unwrap(), bytes);
    assert_eq!(reopened.document(), history.document());
    reopened
}

#[test]
fn trim_move_and_slip_keep_hidden_source_edges_and_envelope_time_through_redo() {
    let mut journal = history(project());
    journal
        .execute(Command::DoBatch(vec![shape(), repair(Some(correction()))]))
        .unwrap();
    let whole = journal.document().clone();
    journal
        .execute(Command::Do(edit(1, AudioEdit::Trim { source: 140..160 })))
        .unwrap();
    let trimmed = sample(journal.document());
    assert_eq!(trimmed.spectral_repair(), Some(&correction()));
    assert_eq!(trimmed.envelope().unwrap().offset, 40);
    assert_eq!(trimmed.at, 3243);
    journal
        .execute(Command::DoBatch(vec![
            edit(
                1,
                AudioEdit::Move {
                    track: TrackId(1),
                    at: 5000,
                },
            ),
            edit(1, AudioEdit::Slip { source_start: 175 }),
        ]))
        .unwrap();
    let mut journal = reopen(&journal);
    let hidden = sample(journal.document());
    assert_eq!(hidden.source, 175..195);
    assert_eq!(hidden.project().unwrap(), 5000..5020);
    assert_eq!(hidden.envelope().unwrap().offset, 40);
    assert_eq!(hidden.spectral_repair(), Some(&correction()));
    let bypass = SpectralCorrection {
        enabled: false,
        ..correction()
    };
    journal
        .execute(Command::Do(repair(Some(bypass.clone()))))
        .unwrap();
    assert_eq!(sample(journal.document()).spectral_repair(), Some(&bypass));
    assert!(
        journal
            .execute(Command::Do(repair(Some(correction()))))
            .is_err()
    );
    journal.execute(Command::Do(repair(None))).unwrap();
    assert!(sample(journal.document()).spectral_repair().is_none());
    for _ in 0..4 {
        journal.execute(Command::Undo).unwrap();
    }
    assert_eq!(journal.document(), &whole);
    let mut journal = reopen(&journal);
    for _ in 0..4 {
        journal.execute(Command::Redo).unwrap();
    }
    let cleared = sample(journal.document());
    assert!(cleared.spectral_repair().is_none());
    assert_eq!(cleared.source, 175..195);
    assert_eq!(cleared.envelope().unwrap().offset, 40);
}

#[test]
fn nested_repair_and_split_replay_with_a_fully_hidden_piece() {
    let mut doc = project();
    let shot = CompositeId(1);
    Operation::MakeComposite {
        composite: shot,
        name: "Voice".into(),
        clips: vec![ClipId(1)],
    }
    .apply(&mut doc)
    .unwrap();
    let inner = &doc.composite_timeline(shot).unwrap().tracks[0].clips[0];
    let cut = inner.sample_audio().unwrap().at + 25;
    let id = inner.id.0;
    let mut journal = history(doc.clone());
    journal
        .execute(Command::DoBatch(vec![
            edit(
                id,
                AudioEdit::SpectralRepair {
                    repair: Some(correction()),
                },
            )
            .inside(shot),
            edit(id, AudioEdit::Split { at: cut }).inside(shot),
        ]))
        .unwrap();
    let mut reopened = reopen(&journal);
    let clips = &reopened.document().composite_timeline(shot).unwrap().tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].sample_audio().unwrap().source, 100..125);
    for clip in clips {
        assert_eq!(
            clip.sample_audio().unwrap().spectral_repair(),
            Some(&correction())
        );
    }
    reopened.execute(Command::Undo).unwrap();
    assert_eq!(reopened.document().as_ref(), &doc);
    reopened.execute(Command::Redo).unwrap();
    assert_eq!(reopened.document(), journal.document());
}

#[test]
fn clearing_requires_explicit_null_in_edits_and_the_schema() {
    assert!(serde_json::from_str::<AudioEdit>(r#"{"spectral_repair":{}}"#).is_err());
    let clear: AudioEdit = serde_json::from_str(r#"{"spectral_repair":{"repair":null}}"#).unwrap();
    assert_eq!(clear, AudioEdit::SpectralRepair { repair: None });
    let schema = serde_json::to_value(schemars::schema_for!(AudioEdit)).unwrap();
    let region = schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|variant| variant["properties"].get("spectral_repair"))
        .unwrap();
    assert_eq!(region["required"], serde_json::json!(["repair"]));
    assert!(
        region["properties"]["repair"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["type"] == "null")
    );
}

#[test]
fn repair_command_is_inline_and_only_the_composite_wrapper_adds_a_box() {
    let command = repair(Some(correction()));
    let inline = undo::batch_charge(&[Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    }])
    .unwrap()
    .decoded;
    assert_eq!(
        undo::batch_charge(std::slice::from_ref(&command))
            .unwrap()
            .decoded,
        inline
    );
    assert_eq!(
        undo::batch_charge(&[command.inside(CompositeId(1))])
            .unwrap()
            .decoded,
        inline + size_of::<Operation>() as u64 + 16
    );
}

#[test]
fn replay_checks_overlap_at_the_original_edit_even_if_the_document_is_valid() {
    let mut journal = history(project());
    let op = repair(Some(correction()));
    journal.execute(Command::Do(op.clone())).unwrap();
    let mut slipped = project();
    edit(1, AudioEdit::Slip { source_start: 175 })
        .apply(&mut slipped)
        .unwrap();
    let rejected = BatchError::OperationFailed {
        op_number: 1,
        error: op.apply(&mut slipped).unwrap_err(),
    };
    let mut record = journal.record();
    record.baseline = slipped.into();
    let baseline = record.baseline.clone();
    assert_eq!(
        record.validate(RoleBounds::TASK).unwrap_err(),
        undo::Error::InvalidUndo(rejected.clone())
    );
    journal.execute(Command::Undo).unwrap();
    let mut redo = journal.record();
    redo.baseline = baseline.clone();
    redo.document = baseline;
    assert_eq!(
        redo.validate(RoleBounds::TASK).unwrap_err(),
        undo::Error::InvalidRedo(rejected)
    );
}
