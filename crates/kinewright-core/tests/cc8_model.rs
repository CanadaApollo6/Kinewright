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
    records.reserve(500);
    records[0].fields.values_mut().next().unwrap().reserve(4096);
    assert!(
        document_capacity_bytes(&doc).unwrap()
            >= locked_size + 499 * size_of::<HdrMetadataRecord>() as u64 + 4096
    );
}
