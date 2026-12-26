use kinewright_core::*;

#[test]
fn hdr_profiles_accept_explicit_d65_assumption_without_changing_the_probe() {
    let mut description = ColorContext::default().delivery;
    description.primaries = ColorPrimaries::Bt2020;
    description.matrix = ColorMatrix::Bt2020Ncl;
    description.white_point = ColorWhitePoint::Unknown;
    description.bit_depth = ColorBitDepth::Ten;
    for (transfer, profile) in [
        (ColorTransfer::Smpte2084, "pq_rec2020"),
        (ColorTransfer::AribStdB67, "hlg_rec2020"),
    ] {
        description.transfer = transfer;
        assert_eq!(
            classify_source_with_assumption(&description, Some(ColorSourceProfileAssumption::D65))
                .unwrap()
                .id(),
            profile
        );
        assert_eq!(description.white_point, ColorWhitePoint::Unknown);
    }
}

#[test]
fn missing_pq_and_hlg_primaries_identify_the_supported_recovery() {
    for transfer in [ColorTransfer::Smpte2084, ColorTransfer::AribStdB67] {
        let source = ColorDescription {
            primaries: ColorPrimaries::Unknown,
            transfer,
            matrix: ColorMatrix::Bt2020Ncl,
            bit_depth: ColorBitDepth::Ten,
            ..ColorContext::default().delivery
        };
        let error = classify_source(&source).unwrap_err();
        assert_eq!(error.code(), "unknown_source_primaries");
        assert_eq!(error.field(), "primaries");
        assert_eq!(error.observed(), "unknown");
        assert!(error.allowed_values().contains("bt2020"));
        assert!(!error.allowed_values().contains("bt709"));
        let recovered = ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            ..source
        };
        classify_source(&recovered).unwrap();
    }
    let absent = classify_source(&ColorDescription::unknown()).unwrap_err();
    assert_eq!(
        absent.allowed_values(),
        "bt709 or srgb in a supported CC1 profile"
    );
}

#[test]
fn context_refuses_contradictory_working_description() {
    let mut doc = Document::default();
    doc.color_context.working.primaries = ColorPrimaries::Bt2020;
    assert!(doc.validate().is_err());
}

#[test]
fn hdr_input_matrix_depth_range_and_white_are_closed_sets() {
    for transfer in [ColorTransfer::Smpte2084, ColorTransfer::AribStdB67] {
        let hdr = ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer,
            matrix: ColorMatrix::Bt2020Ncl,
            bit_depth: ColorBitDepth::Ten,
            ..ColorContext::default().delivery
        };
        for matrix in [ColorMatrix::Rgb, ColorMatrix::Bt2020Ncl] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                for bits in 8..=17 {
                    let description = ColorDescription {
                        matrix: matrix.clone(),
                        range: range.clone(),
                        bit_depth: ColorBitDepth::integer(bits),
                        ..hdr.clone()
                    };
                    if (10..=16).contains(&bits) {
                        assert!(classify_source(&description).is_ok());
                    } else {
                        assert_eq!(
                            classify_source(&description),
                            Err(ColorSourceError::UnsupportedBitDepth(description.bit_depth))
                        );
                    }
                }
            }
        }
        for invalid in [
            ColorDescription {
                matrix: ColorMatrix::Bt2020Cl,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Ictcp,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Identity,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Bt709,
                ..hdr.clone()
            },
            ColorDescription {
                range: ColorRange::Unknown,
                ..hdr.clone()
            },
            ColorDescription {
                white_point: ColorWhitePoint::D60,
                ..hdr.clone()
            },
            ColorDescription {
                primaries: ColorPrimaries::DisplayP3,
                ..hdr.clone()
            },
            ColorDescription {
                primaries: ColorPrimaries::Bt709,
                ..hdr.clone()
            },
            ColorDescription {
                transfer: ColorTransfer::Bt709,
                ..hdr.clone()
            },
        ] {
            let error =
                classify_source_with_assumption(&invalid, Some(ColorSourceProfileAssumption::D65))
                    .unwrap_err();
            for text in [
                error.field(),
                &error.observed(),
                error.allowed_values(),
                error.recovery_action(),
            ] {
                assert!(!text.is_empty());
            }
        }
    }
}

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle;
use kinewright_core::undo::{
    History, Record, RetentionPolicy, RoleBounds, document_capacity_bytes,
};
use serde_json::json;

fn hdr_asset() -> MediaAsset {
    let Operation::AddAsset { mut asset } = history_oracle::operation_cases()
        .remove("AddAsset")
        .unwrap()
        .operation
    else {
        unreachable!()
    };
    asset.color_description = ColorDescription {
        primaries: ColorPrimaries::Bt2020,
        transfer: ColorTransfer::AribStdB67,
        matrix: ColorMatrix::Bt2020Ncl,
        bit_depth: ColorBitDepth::Ten,
        white_point: ColorWhitePoint::Unknown,
        ..ColorContext::default().delivery
    };
    asset.hdr_source_metadata.push(HdrMetadataRecord {
        scope: HdrMetadataScope::Frame(7),
        kind: HdrMetadataKind::ContentLight,
        fields: [("max_content".into(), "malformed".into())].into(),
    });
    asset
}

fn locked(asset: AssetId) -> ColorContext {
    let mut context = ColorContext::hdr_rec2020();
    context.management.sources.insert(
        asset,
        SourceInterpretation::Explicit {
            transfer: ColorTransfer::Smpte2084,
            primaries: ColorPrimaries::Bt2020,
            white: ColorWhitePoint::D65,
            ref_white_nits: 203,
            ref_peak_nits: 1000,
            gamma_rule_version: 1,
            insertion: Insertion::AppearancePreserving,
            input_intent: VersionedIntent::new(IntentId::DisplayToScene),
        },
    );
    let mut hlg = OutputTarget::new(DeliveryLane::YoutubeHlg);
    hlg.target_peak_nits = Some(4000);
    context.management.outputs.insert(hlg.lane, hlg);
    context.management.preview.target_peak_nits = Some(90);
    context
}

#[test]
fn lock_follows_add_and_undo_without_rewriting_probe_or_metadata() {
    let mut asset = hdr_asset();
    asset.hdr_source_metadata.reserve(500);
    let context = locked(asset.id);
    let mut history = History::new(
        Document::default(),
        RetentionPolicy::NeverFold,
        RoleBounds::TASK,
    )
    .unwrap();
    history
        .execute(Command::DoBatch(vec![
            Operation::AddAsset {
                asset: asset.clone(),
            },
            Operation::SetColorContext {
                color_context: context.clone(),
            },
        ]))
        .unwrap();
    let mut changed = context.clone();
    changed.management.working_reference.peak_nits = 4000;
    changed.management.working_reference.reference_white_nits = 400;
    let mut expected = history.document().as_ref().clone();
    let change = Operation::SetColorContext {
        color_context: changed.clone(),
    };
    change.apply_with_history_oracle(&mut expected).unwrap();
    history.execute(Command::Do(change)).unwrap();
    assert_eq!(history.document().as_ref(), &expected);
    let resolved = changed.management.resolve_source(&asset).unwrap();
    assert!(resolved.locked && resolved.reference_mismatch);
    assert_eq!(resolved.profile, ColorSourceProfile::PqRec2020);
    assert_eq!(resolved.reference, context.management.working_reference);
    assert!((resolved.gamma - 1.2).abs() < 1e-6);
    assert_eq!(expected.media_pool[0], asset);
    let mut automatic = changed.management.clone();
    automatic.sources.clear();
    let source = automatic.resolve_source(&asset).unwrap();
    assert_eq!(source.profile, ColorSourceProfile::HlgRec2020);
    assert!(!source.locked && !source.reference_mismatch);
    assert_eq!(source.reference, automatic.working_reference);
    assert_eq!(
        source.profile_assumption,
        Some(ColorSourceProfileAssumption::D65)
    );
    assert!(
        history.document_bound().decoded >= document_capacity_bytes(history.document()).unwrap()
    );
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().color_context, context);
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().as_ref(), &Document::default());
    let mut reopened = Record::decode(&history.record().encode().unwrap(), RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    reopened.execute(Command::Redo).unwrap();
    reopened.execute(Command::Redo).unwrap();
    assert_eq!(reopened.document().as_ref(), &expected);
}

#[test]
fn context_wire_defaults_and_closed_fields_survive_json_maps() {
    let context = locked(AssetId(4));
    let wire = serde_json::to_string(&context).unwrap();
    assert_eq!(
        serde_json::from_str::<ColorContext>(&wire).unwrap(),
        context
    );
    let mut partial = serde_json::to_value(&context).unwrap();
    let source = partial["management"]["sources"]["4"]["explicit"]
        .as_object_mut()
        .unwrap();
    source.remove("gamma_rule_version");
    source.remove("insertion");
    source
        .get_mut("input_intent")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("version");
    assert_eq!(
        serde_json::from_value::<ColorContext>(partial.clone()).unwrap(),
        context
    );
    let mut default = serde_json::to_value(ColorContext::default()).unwrap();
    assert!(default.get("management").is_none());
    default["management"] = json!({"working_reference":{}});
    assert_eq!(
        serde_json::from_value::<ColorContext>(default).unwrap(),
        ColorContext::default()
    );
    for (path, value) in [
        (
            "/management/sources/4/explicit/gamma_rule_version",
            json!(2),
        ),
        ("/management/sources/4/explicit/ref_white_nits", json!(401)),
        ("/management/sources/4/explicit/ref_peak_nits", json!(399)),
        (
            "/management/sources/4/explicit/input_intent/id",
            json!("none"),
        ),
        (
            "/management/sources/4/explicit/input_intent/version",
            json!(0),
        ),
        (
            "/management/sources/4/explicit/primaries",
            json!("display_p3"),
        ),
        ("/management/outputs/youtube_hlg/lane", json!("preview_sdr")),
        ("/management/preview/tone_intent/id", json!("unknown")),
        ("/management/preview/target_peak_nits", json!(49)),
        ("/management/working_reference/space", json!("sdr709")),
        ("/working/bit_depth", json!(10)),
    ] {
        let mut bad = serde_json::to_value(&context).unwrap();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(
            serde_json::from_value::<ColorContext>(bad).is_err(),
            "{path}"
        );
    }
    for (needle, extra) in [
        (r#""sources":{"#, r#""4":"auto","#),
        (r#""outputs":{"#, r#""youtube_hlg":{"lane":"youtube_hlg"},"#),
        (r#""management":{"#, r#""future":true,"#),
    ] {
        let bad = wire.replace(needle, &format!("{needle}{extra}"));
        assert!(serde_json::from_str::<ColorContext>(&bad).is_err(), "{bad}");
    }
}

#[test]
fn output_peaks_intents_and_inheritance_are_checked_before_publication() {
    let mut doc = Document::default();
    let mut context = ColorContext::hdr_rec2020();
    context.management.working_reference.peak_nits = 2000;
    for (lane, peak, min) in [
        (DeliveryLane::PreviewSdr, 100, 50),
        (DeliveryLane::SdrFromHdr, 100, 50),
        (DeliveryLane::YoutubeHlg, 2000, 400),
    ] {
        let resolved = context.management.resolve_output(lane).unwrap();
        assert_eq!(resolved.target_peak_nits, Some(peak));
        assert_eq!(
            resolved.tone_intent.params,
            IntentParams::Eetf {
                source_ceiling_nits: Some(2000)
            }
        );
        for (explicit, valid) in [
            (min - 1, false),
            (min, true),
            (10_000, true),
            (10_001, false),
        ] {
            let mut changed = context.clone();
            let mut target = OutputTarget::new(lane);
            target.target_peak_nits = Some(explicit);
            if lane == DeliveryLane::PreviewSdr {
                changed.management.preview = target;
            } else {
                changed.management.outputs.insert(lane, target);
            }
            assert_eq!(changed.management.resolve_output(lane).is_ok(), valid);
        }
    }
    for (id, params, version) in [
        (IntentId::EetfToTarget, IntentParams::Empty, 1),
        (
            IntentId::EetfToTarget,
            IntentParams::Eetf {
                source_ceiling_nits: Some(1999),
            },
            1,
        ),
        (
            IntentId::EetfToTarget,
            IntentParams::Eetf {
                source_ceiling_nits: Some(10001),
            },
            1,
        ),
        (
            IntentId::EetfToTarget,
            IntentParams::Eetf {
                source_ceiling_nits: None,
            },
            2,
        ),
        (IntentId::GamutCompress, IntentParams::Empty, 1),
        (IntentId::HardClipInspect, IntentParams::Empty, 1),
    ] {
        let mut bad = context.clone();
        let mut target = OutputTarget::new(DeliveryLane::YoutubeHlg);
        target.tone_intent = VersionedIntent {
            id,
            params,
            version,
        };
        bad.management.outputs.insert(target.lane, target);
        assert!(matches!(
            Operation::SetColorContext { color_context: bad }.apply(&mut doc),
            Err(OpError::InvalidColorManagement { .. })
        ));
        assert_eq!(doc, Document::default());
    }
    assert!(
        Operation::SetColorContext {
            color_context: locked(AssetId(9))
        }
        .apply(&mut doc)
        .is_err()
    );
    let mut asset = hdr_asset();
    asset.color_description.matrix = ColorMatrix::Bt2020Cl;
    let before = Document {
        media_pool: vec![asset.clone()],
        ..Document::default()
    };
    let mut doc = before.clone();
    assert!(matches!(
        Operation::SetColorContext {
            color_context: locked(asset.id)
        }
        .apply(&mut doc),
        Err(OpError::InvalidColorManagement {
            field: "matrix",
            asset: Some(_),
            ..
        })
    ));
    assert_eq!(doc, before);
}

#[test]
fn actual_capacity_charges_metadata_spare_storage_and_maps() {
    let mut doc = Document {
        media_pool: vec![hdr_asset()],
        ..Document::default()
    };
    let before = document_capacity_bytes(&doc).unwrap();
    doc.color_context = locked(doc.media_pool[0].id);
    let locked_size = document_capacity_bytes(&doc).unwrap();
    assert!(locked_size > before);
    let records = &mut doc.media_pool[0].hdr_source_metadata;
    let previous = records.capacity();
    records.reserve(500);
    let added = records.capacity() - previous;
    let field = records[0].fields.values_mut().next().unwrap();
    let old = field.capacity();
    field.reserve(4096);
    let extra = field.capacity() - old;
    assert!(
        document_capacity_bytes(&doc).unwrap()
            >= locked_size + (added * size_of::<HdrMetadataRecord>() + extra) as u64
    );
}

fn skin_preset() -> (Document, ClipId, EffectId) {
    let case = history_oracle::operation_cases()
        .remove("AddEffect")
        .unwrap();
    let mut doc = case.document;
    let Operation::AddEffect { clip, mut effect } = case.operation else {
        unreachable!()
    };
    for name in [
        "matte_enabled",
        "matte_qualifier_enabled",
        "matte_domain_token",
    ] {
        effect
            .parameters
            .insert(name.into(), ParamValue::Integer(1));
    }
    let id = effect.id;
    Operation::AddEffect { clip, effect }
        .apply(&mut doc)
        .unwrap();
    (doc, clip, id)
}

fn key_qualifier(clip: ClipId, effect: EffectId) -> Operation {
    Operation::SetEffectKeyframes {
        clip,
        effect,
        name: "matte_qualifier_enabled".into(),
        curve: serde_json::from_value(json!({"keyframes":[
            {"at":0,"value":1,"interpolation":"hold"}
        ]}))
        .unwrap(),
    }
}

#[test]
fn open_skin_incident_tracks_whether_disable_can_unblock_hdr() {
    let (mut doc, clip, effect) = skin_preset();
    let choose = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    let reject = |doc: &mut Document, revision| {
        IncidentObservation::from_op_error(
            &choose.apply(doc).unwrap_err(),
            IncidentSubject::Project,
            TimelineRevision(revision),
        )
    };
    let mut log = IncidentLog::default();
    let Observed::Opened(id) = log.observe(reject(&mut doc, 0)) else {
        panic!("expected an open qualifier incident");
    };
    let opened_at = log.get(id).unwrap().opened_at;
    key_qualifier(clip, effect).apply(&mut doc).unwrap();
    assert_eq!(log.observe(reject(&mut doc, 1)), Observed::Deduped(id));
    let keyed = log.get(id).unwrap();
    assert_eq!(keyed.recoveries.len(), 1, "{:?}", keyed.recoveries);
    assert!(matches!(keyed.recoveries[0].kind, RecoveryKind::Explain(_)));
    assert!(matches!(
        keyed.evidence,
        IncidentEvidence::ColorManagement {
            reason: ColorFailureKind::AnimatedQualifier,
            ..
        }
    ));

    Operation::ClearEffectKeyframes {
        clip,
        effect,
        name: "matte_qualifier_enabled".into(),
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(log.observe(reject(&mut doc, 2)), Observed::Deduped(id));
    assert_eq!(log.open_count(), 1);
    assert_eq!(log.len(), 1);
    let current = log.get(id).unwrap();
    assert_eq!(current.opened_at, opened_at);
    assert_eq!(current.count, 3);
    assert_eq!(current.revision, TimelineRevision(2));
    assert!(matches!(
        current.evidence,
        IncidentEvidence::ColorManagement {
            reason: ColorFailureKind::Qualifier,
            ..
        }
    ));
    let RecoveryKind::Operation(disable) = &current.recoveries[0].kind else {
        panic!("expected a static disable action");
    };
    disable.apply(&mut doc).unwrap();
    choose.apply(&mut doc).unwrap();
}

#[test]
fn skin_batch_recovery_disables_the_next_existing_qualifier_after_rollback() {
    for owner in [MAIN_TIMELINE, CompositeId(7)] {
        let (mut doc, clip, first) = skin_preset();
        let mut second = doc.tracks[0].clips[0].effects[0].clone();
        second.id = EffectId(88);
        let next = second.id;
        Operation::AddEffect {
            clip,
            effect: second,
        }
        .apply(&mut doc)
        .unwrap();
        if owner != MAIN_TIMELINE {
            for composite in [owner, CompositeId(8)] {
                Operation::MakeComposite {
                    composite,
                    name: format!("Shot {composite}"),
                    clips: vec![doc.tracks[0].clips[0].id],
                }
                .apply(&mut doc)
                .unwrap();
            }
        }
        let disable = |effect| {
            Operation::SetEffectParam {
                clip,
                effect,
                name: "matte_qualifier_enabled".into(),
                value: ParamValue::Integer(0),
            }
            .inside(owner)
        };
        let hdr = Operation::SetColorContext {
            color_context: ColorContext::hdr_rec2020(),
        };
        let mut history =
            History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
        let plan = vec![disable(first), hdr.clone()];
        let error = apply_batch(&mut doc, &plan).unwrap_err();
        assert_eq!(
            history.execute(Command::DoBatch(plan)),
            Err(undo::Error::Batch(error.clone()))
        );
        assert_eq!(history.document().as_ref(), &doc);
        let event = IncidentObservation::from_batch_error(
            &error,
            IncidentSubject::Project,
            TimelineRevision(0),
        );
        assert!(matches!(event.evidence,
            IncidentEvidence::ColorManagement { op_number: Some(2), effect: Some(id), .. } if id == next));
        let actions = policy_recovery(event.code, event.subject, &event.evidence);
        let RecoveryKind::Operation(recovery) = &actions[0].kind else {
            panic!("expected a disable for {next} in {owner}, got {actions:?}");
        };
        assert_eq!(recovery, &disable(next));
        history
            .execute(Command::DoBatch(vec![
                recovery.clone(),
                disable(first),
                hdr,
            ]))
            .unwrap();
        assert_eq!(
            history.document().color_context,
            ColorContext::hdr_rec2020()
        );
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &doc);
    }
}

#[test]
fn skin_batch_recovery_rejects_a_changed_or_recreated_target() {
    let (mut doc, clip, effect) = skin_preset();
    let original = doc.tracks[0].clips[0].effects[0].clone();
    let hdr = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    let mut keyed = doc.clone();
    key_qualifier(clip, effect).apply(&mut keyed).unwrap();
    let clear = Operation::ClearEffectKeyframes {
        clip,
        effect,
        name: "matte_qualifier_enabled".into(),
    };
    let replace = vec![
        Operation::RemoveEffect { clip, effect },
        Operation::AddEffect {
            clip,
            effect: original,
        },
        hdr.clone(),
    ];
    for (target, plan) in [(&mut keyed, vec![clear, hdr]), (&mut doc, replace)] {
        let error = apply_batch(target, &plan).unwrap_err();
        let event = IncidentObservation::from_batch_error(
            &error,
            IncidentSubject::Project,
            TimelineRevision(0),
        );
        assert_eq!(event.code, IncidentCode::ColorNodeDomainUnsupported);
        assert!(
            matches!(event.evidence, IncidentEvidence::ColorManagement { op_number: Some(n), .. } if n == plan.len())
        );
        let actions = policy_recovery(event.code, event.subject, &event.evidence);
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(matches!(actions[0].kind, RecoveryKind::Explain(_)));
    }
}

#[test]
fn open_skin_incident_never_targets_an_effect_lost_to_rollback() {
    let (mut doc, clip, effect) = skin_preset();
    let add = Operation::AddEffect {
        clip,
        effect: doc.tracks[0].clips[0].effects.remove(0),
    };
    let hdr = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    let before = doc.clone();
    for edits in [[add.clone(), hdr.clone()], [hdr, add]] {
        let error = apply_batch(&mut doc, &edits).unwrap_err();
        assert_eq!(doc, before);
        let event = IncidentObservation::from_batch_error(
            &error,
            IncidentSubject::Project,
            TimelineRevision(0),
        );
        assert_eq!(event.code, IncidentCode::ColorNodeDomainUnsupported);
        assert!(matches!(event.evidence,
            IncidentEvidence::ColorManagement { clip: Some(c), effect: Some(e), op_number: Some(2), .. }
                if c == clip && e == effect
        ));
        let actions = policy_recovery(event.code, event.subject, &event.evidence);
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(matches!(actions[0].kind, RecoveryKind::Explain(_)));
    }
}

#[test]
fn skin_recovery_cannot_address_the_main_timeline_from_an_open_shot() {
    let (mut doc, _, _) = skin_preset();
    let shot = CompositeId(7);
    Operation::AddComposite {
        composite: shot,
        name: "Empty shot".into(),
    }
    .apply(&mut doc)
    .unwrap();
    let mut opened = doc.opened_at(shot).unwrap();
    let hdr = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    let event = IncidentObservation::from_op_error(
        &hdr.apply(&mut opened).unwrap_err(),
        IncidentSubject::Project,
        TimelineRevision(0),
    );
    assert_eq!(event.code, IncidentCode::ColorNodeDomainUnsupported);
    let actions = policy_recovery(event.code, event.subject, &event.evidence);
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert!(matches!(actions[0].kind, RecoveryKind::Explain(_)));
}

#[test]
fn skin_recovery_cannot_assume_old_evidence_refers_to_the_main_timeline() {
    let old = json!({"color_management": {
        "field": "matte_domain_token", "observed": "matte_qualifier in Hdr2020",
        "allowed": "Sdr709", "reason": "qualifier", "asset": null, "frame": null,
        "clip": 7, "effect": 8, "op_number": 1
    }});
    let evidence = serde_json::from_value(old.clone()).unwrap();
    let actions = policy_recovery(
        IncidentCode::ColorNodeDomainUnsupported,
        IncidentSubject::Clip(ClipId(7)),
        &evidence,
    );
    assert_eq!(serde_json::to_value(evidence).unwrap(), old);
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert!(matches!(actions[0].kind, RecoveryKind::Explain(_)));
}

#[test]
fn skin_domain_recovery_allows_hdr_retry_without_discarding_automation() {
    let choose = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    for animated in [false, true] {
        let (mut doc, clip, effect) = skin_preset();
        if animated {
            key_qualifier(clip, effect).apply(&mut doc).unwrap();
        }
        let before = doc.clone();
        let err = choose.apply(&mut doc).unwrap_err();
        let event =
            IncidentObservation::from_op_error(&err, IncidentSubject::Project, TimelineRevision(0));
        assert_eq!(event.code, IncidentCode::ColorNodeDomainUnsupported);
        assert_eq!(event.subject, IncidentSubject::Clip(clip));
        let actions = policy_recovery(event.code, event.subject, &event.evidence);
        for action in &actions {
            if let RecoveryKind::Operation(operation) = &action.kind {
                operation.apply(&mut doc).unwrap();
                choose
                    .apply(&mut doc)
                    .expect("offered recovery must unblock HDR");
            }
        }
        if animated {
            assert_eq!(actions.len(), 1);
            assert!(matches!(actions[0].kind, RecoveryKind::Explain(_)));
            assert_eq!(doc, before);
        } else {
            assert_eq!(actions[0].label, "Disable qualifier");
            assert_eq!(doc.color_context, ColorContext::hdr_rec2020());
        }
    }
}

#[test]
fn skin_domain_refuses_only_coincident_active_frames_in_hdr() {
    let (mut doc, clip, id) = skin_preset();
    let before = doc.clone();
    let choose = Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    };
    let err = choose.apply(&mut doc).unwrap_err();
    assert!(
        matches!(err,OpError::UnsupportedColorNodeDomain{clip:c,effect:e,..} if c==clip && e==id)
    );
    assert_eq!(doc, before);
    for control in [
        "matte_domain_token",
        "matte_enabled",
        "matte_qualifier_enabled",
        "matte_mix_basis_points",
    ] {
        let mut muted = before.clone();
        Operation::SetEffectParam {
            clip,
            effect: id,
            name: control.into(),
            value: ParamValue::Integer(0),
        }
        .apply(&mut muted)
        .unwrap();
        choose.apply(&mut muted).unwrap();
    }
    let step = |at, from, to| {
        serde_json::from_value(json!({"keyframes":[
            {"at":0,"value":from,"interpolation":"hold"},{"at":at,"value":to,"interpolation":"hold"}
        ]}))
        .unwrap()
    };
    let mut partial = before.clone();
    let node = &mut partial.tracks[0].clips[0].effects[0];
    node.keyframes
        .insert("matte_domain_token".into(), step(10, 1, 0));
    node.keyframes
        .insert("matte_enabled".into(), step(10, 0, 1));
    choose.apply(&mut partial).unwrap();
    partial.tracks[0].clips[0].effects[0]
        .keyframes
        .insert("matte_enabled".into(), step(9, 0, 1));
    assert!(matches!(
        partial.validate(),
        Err(OpError::UnsupportedColorNodeDomain { .. })
    ));
    partial.tracks[0].clips[0].enabled = false;
    partial.validate().unwrap();
    let mut animated = before;
    let node = &mut animated.tracks[0].clips[0].effects[0];
    node.enabled_curve = Some(
        serde_json::from_value(json!({"keyframes":[
            {"at":0,"value":0,"interpolation":"linear"},{"at":20,"value":1,"interpolation":"linear"}
        ]}))
        .unwrap(),
    );
    node.keyframes
        .insert("matte_domain_token".into(), step(12, 1, 0));
    assert!(matches!(
        choose.apply(&mut animated),
        Err(OpError::UnsupportedColorNodeDomain { .. })
    ));
}

#[test]
fn colour_incidents_only_offer_operations_with_typed_recovery_evidence() {
    let subject = IncidentSubject::Project;
    let revision = TimelineRevision(3);
    let node = OpError::UnsupportedColorNodeDomain {
        node: "matte_qualifier",
        qualifier_animated: false,
        disable_in: Some(MAIN_TIMELINE),
        clip: ClipId(7),
        effect: EffectId(8),
        space: WorkingSpace::Hdr2020,
        supported: WorkingSpace::Sdr709,
    };
    let settings = OpError::InvalidColorManagement {
        field: "peak_nits",
        observed: "0".into(),
        allowed: "400..=10000",
        asset: Some(AssetId(3)),
    };
    for (error, code, expected, operation, label) in [
        (
            node,
            IncidentCode::ColorNodeDomainUnsupported,
            IncidentSubject::Clip(ClipId(7)),
            Operation::SetEffectParam {
                clip: ClipId(7),
                effect: EffectId(8),
                name: "matte_qualifier_enabled".into(),
                value: ParamValue::Integer(0),
            },
            "Disable qualifier",
        ),
        (
            settings,
            IncidentCode::ColorContextInvalid,
            IncidentSubject::Asset(AssetId(3)),
            Operation::SetColorContext {
                color_context: ColorContext::sdr_rec709(),
            },
            "Reset colour settings to SDR",
        ),
    ] {
        assert_eq!(error.incident_family(), IncidentFamily::ColorPolicy);
        assert_eq!(from_code(code.code()), Some(code));
        assert!(!INVESTIGATOR_ALLOWLIST.contains(&code));
        let event = IncidentObservation::from_op_error(&error, subject, revision);
        assert_eq!(event.code, code);
        assert_eq!(event.subject, expected);
        let wrapped = IncidentObservation::from_media_error(
            &MediaError::InvalidDocument(Box::new(error.clone())),
            subject,
            revision,
        );
        assert_eq!(event.evidence, wrapped.evidence);
        let batch = IncidentObservation::from_batch_error(
            &BatchError::OperationFailed {
                op_number: 2,
                error,
            },
            subject,
            revision,
        );
        assert!(matches!(
            batch.evidence,
            IncidentEvidence::ColorManagement {
                op_number: Some(2),
                ..
            }
        ));
        assert_eq!(policy_class(code, &event.evidence), PolicyClass::Explain);
        let actions = policy_recovery(code, expected, &event.evidence);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].label, label);
        assert_eq!(actions[0].kind, RecoveryKind::Operation(operation));
        assert!(matches!(actions[1].kind, RecoveryKind::Explain(_)));
        assert_eq!(
            policy_recovery(code, expected, &IncidentEvidence::Plain).len(),
            1
        );
    }
}

#[test]
fn render_failures_record_location_and_only_settings_offer_reset() {
    let subject = IncidentSubject::ExportJob;
    let revision = TimelineRevision(3);
    for reason in [
        ColorFailureKind::NonFiniteSample,
        ColorFailureKind::Unavailable,
        ColorFailureKind::Settings,
    ] {
        let error = MediaError::ColorContextInvalid {
            field: "sample",
            observed: "nan".into(),
            allowed: "finite",
            location: Some(Box::new(ColorRenderLocation {
                asset: Some(AssetId(9)),
                frame: Some(TimeCode(42)),
            })),
            reason,
        };
        let event = IncidentObservation::from_media_error(&error, subject, revision);
        assert_eq!(event.code, IncidentCode::ColorContextInvalid);
        assert_eq!(error.recovery_code(), Some(event.code.code()));
        assert!(event.observed.contains("42") && event.observed.contains('9'));
        assert_eq!(event.subject, IncidentSubject::Asset(AssetId(9)));
        assert_eq!(
            policy_recovery(event.code, event.subject, &event.evidence).len(),
            if reason == ColorFailureKind::Settings {
                2
            } else {
                1
            }
        );
    }
}

#[test]
fn metadata_conflicts_compare_shared_claims_without_a_selected_record() {
    use HdrMetadataKind::{ContentLight, MasteringDisplay};
    let mut asset = hdr_asset();
    let claim = |kind, field: &str, value: &str| HdrMetadataRecord {
        scope: HdrMetadataScope::Stream,
        kind,
        fields: [(field.into(), value.into())].into(),
    };
    asset.hdr_source_metadata = vec![
        claim(ContentLight, "max_content", "800"),
        claim(MasteringDisplay, "red_x", "35400/50000"),
        claim(ContentLight, "max_average", "50"),
        claim(MasteringDisplay, "red_x", "0.708"),
        claim(ContentLight, "max_content", "0800"),
    ];
    for kind in [ContentLight, MasteringDisplay] {
        let report = asset.hdr_metadata_report(kind);
        assert_eq!(report.status, HdrMetadataStatus::Partial);
        assert_eq!(report.selected, None);
        assert!(report.conflicts.is_empty());
    }
    asset
        .hdr_source_metadata
        .push(claim(ContentLight, "max_content", "1000"));
    let report = asset.hdr_metadata_report(ContentLight);
    assert_eq!(report.status, HdrMetadataStatus::Partial);
    assert_eq!(report.selected, None);
    assert_eq!(report.conflicts, [0, 4, 5]);
}

#[test]
fn metadata_preserves_malformed_fields_and_reports_stream_and_frame_conflicts() {
    use HdrMetadataKind::{ContentLight, MasteringDisplay};
    use HdrMetadataScope::{Frame, Stream};
    use HdrMetadataStatus::{Malformed, Missing, Partial, Valid};
    let mut asset = hdr_asset();
    assert_eq!(asset.hdr_metadata_report(MasteringDisplay).status, Missing);
    assert_eq!(asset.hdr_metadata_report(ContentLight).status, Malformed);
    let content = |scope, value: &str| HdrMetadataRecord {
        scope,
        kind: ContentLight,
        fields: [
            ("max_content".into(), value.to_owned()),
            ("max_average".into(), "50".into()),
        ]
        .into(),
    };
    let mut partial = content(Stream, "80");
    partial.fields.remove("max_average");
    asset.hdr_source_metadata.extend([
        partial,
        content(Frame(7), "1000"),
        content(Frame(2), "800"),
        content(Stream, "10"),
    ]);
    let frames = asset.hdr_metadata_report(ContentLight);
    assert_eq!(frames.selected, Some(3));
    assert_eq!(
        frames.records,
        [
            (0, Malformed),
            (1, Partial),
            (2, Valid),
            (3, Valid),
            (4, Malformed)
        ]
    );
    assert_eq!(frames.conflicts, [0, 1, 2, 4]);
    asset.hdr_source_metadata.push(content(Stream, "1000"));
    let report = asset.hdr_metadata_report(ContentLight);
    assert_eq!(report.status, Valid);
    assert_eq!(report.selected, Some(5));
    assert_eq!(report.conflicts, [0, 1, 3, 4]);
    let mut mastering = HdrMetadataRecord {
        scope: Stream,
        kind: MasteringDisplay,
        fields: [
            ("red_x", "35400/50000"),
            ("red_y", "14600/50000"),
            ("green_x", "8500/50000"),
            ("green_y", "39850/50000"),
            ("blue_x", "6550/50000"),
            ("blue_y", "2300/50000"),
            ("white_point_x", "15635/50000"),
            ("white_point_y", "16450/50000"),
            ("min_luminance", "1/10000"),
            ("max_luminance", "10000000/10000"),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .into(),
    };
    assert_eq!(mastering.status(), Valid);
    for value in ["0/0", "-1", "NaN", "1.1", "1/0"] {
        mastering.fields.insert("red_x".into(), value.to_owned());
        assert_eq!(mastering.status(), Malformed);
    }
    assert_eq!(
        asset.hdr_source_metadata[0].fields["max_content"],
        "malformed"
    );
    assert!(
        serde_json::from_str::<HdrMetadataRecord>(
            r#"{"kind":"content_light","scope":"stream","fields":{"x":"0","x":"1"}}"#
        )
        .is_err()
    );
}

#[test]
fn preview_and_output_intents_round_trip_without_crossing_lanes() {
    let mut context = ColorContext::hdr_rec2020();
    let management = &mut context.management;
    management.preview.gamut_intent = VersionedIntent::new(IntentId::HardClipInspect);
    let mut target = OutputTarget::new(DeliveryLane::SdrFromHdr);
    target.target_peak_nits = Some(150);
    target.tone_intent.params = IntentParams::Eetf {
        source_ceiling_nits: Some(5000),
    };
    management.outputs.insert(target.lane, target);
    let from_wire = |value: &ColorContext| {
        serde_json::from_slice::<ColorContext>(&serde_json::to_vec(value).unwrap())
    };
    assert_eq!(from_wire(&context).unwrap(), context);
    assert_eq!(
        context.management.resolve_output(target.lane).unwrap(),
        target
    );
    let mut invalid = ColorContext::default();
    invalid.management.outputs.insert(target.lane, target);
    assert!(from_wire(&invalid).is_err());
    context
        .management
        .outputs
        .insert(DeliveryLane::PreviewSdr, context.management.preview);
    assert!(from_wire(&context).is_err());
}

#[test]
fn auto_and_locked_hdr_inputs_use_their_own_reference_as_the_eetf_ceiling() {
    let asset = hdr_asset();
    let mut management = ColorManagement::default();
    for (white, peak, valid) in [
        (99, 400, false),
        (100, 400, true),
        (400, 400, true),
        (401, 400, false),
        (203, 399, false),
        (203, 10_001, false),
        (203, 10_000, true),
    ] {
        management.working_reference.reference_white_nits = white;
        management.working_reference.peak_nits = peak;
        let result = management.resolve_source(&asset);
        assert_eq!(result.is_ok(), valid);
        if let Ok(source) = result {
            assert_eq!(source.input_intent.id, IntentId::EetfToTarget);
            assert_eq!(
                source.input_intent.params,
                IntentParams::Eetf {
                    source_ceiling_nits: Some(peak)
                }
            );
        }
    }
    management.sources.insert(
        asset.id,
        SourceInterpretation::Explicit {
            transfer: ColorTransfer::AribStdB67,
            primaries: ColorPrimaries::Bt2020,
            white: ColorWhitePoint::D65,
            ref_white_nits: 203,
            ref_peak_nits: 1500,
            gamma_rule_version: 1,
            insertion: Insertion::AppearancePreserving,
            input_intent: VersionedIntent::new(IntentId::EetfToTarget),
        },
    );
    let locked = management.resolve_source(&asset).unwrap();
    assert!(locked.locked && locked.reference_mismatch);
    assert_eq!(
        locked.input_intent.params,
        IntentParams::Eetf {
            source_ceiling_nits: Some(1500)
        }
    );
    assert_eq!(
        asset.color_description.white_point,
        ColorWhitePoint::Unknown
    );
}
