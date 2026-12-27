use kinewright_core::Document;
use kinewright_project::serialize_project_document;

#[test]
fn legacy_sdr_saves_match_the_pre_cc8_writer() {
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    let mut bytes = Vec::new();
    // Freeze the case names from 44435cd5 so new operations cannot change
    // the inputs to the pre-CC8 byte comparison.
    for name in include_str!("fixtures/pre_cc8_sdr_cases.txt").lines() {
        let case = cases
            .get(name)
            .unwrap_or_else(|| panic!("missing legacy case {name}"));
        let mut doc: Document = serde_json::from_value(case["document"].clone()).unwrap();
        // The old reset fixture deliberately wrote an incompatible working depth.
        // Keep its exact pre-change bytes in this writer control.
        if name == "SetColorContext" {
            doc.color_context.working.bit_depth = kinewright_core::ColorBitDepth::Eight;
            assert!(doc.validate().is_err());
        }
        bytes.extend(serialize_project_document(&doc).unwrap().bytes());
    }
    assert_eq!(bytes.len(), 244_139);
    assert_eq!(kinewright_project::digest_bytes(&bytes), "4dc92bd903f446e3");
}

#[test]
fn project_and_journal_keep_source_locks_and_lut_authorship() {
    use kinewright_core::{
        ColorContext, ColorMatrix, ColorPrimaries, ColorTransfer, ColorWhitePoint, HdrMetadataKind,
        HdrMetadataRecord, HdrMetadataScope, Insertion, IntentId, JournalCommand, Operation,
        SourceInterpretation, VersionedIntent, WorkingSpace,
        undo::{History, RetentionPolicy, RoleBounds},
    };
    use kinewright_project::{ProjectFile, load_document};
    let mut cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    let Operation::AddAsset { mut asset } =
        serde_json::from_value(cases["AddAsset"]["operation"].take()).unwrap()
    else {
        unreachable!()
    };
    asset.color_description = ColorContext::default().delivery;
    asset.color_description.matrix = ColorMatrix::Bt709;
    asset.hdr_source_metadata = vec![HdrMetadataRecord {
        scope: HdrMetadataScope::Stream,
        kind: HdrMetadataKind::MasteringDisplay,
        fields: [("min_luminance".into(), "0/0".into())].into(),
    }];
    let Operation::AddLutAsset { asset: mut lut } =
        serde_json::from_value(cases["AddLutAsset"]["operation"].take()).unwrap()
    else {
        unreachable!()
    };
    lut.authored_space = WorkingSpace::Hdr2020;
    let mut color_context = ColorContext::hdr_rec2020();
    let lane = kinewright_core::DeliveryLane::YoutubeHlg;
    color_context
        .management
        .outputs
        .insert(lane, kinewright_core::OutputTarget::new(lane));
    color_context.management.sources.insert(
        asset.id,
        SourceInterpretation::Explicit {
            transfer: ColorTransfer::Bt709,
            primaries: ColorPrimaries::Bt709,
            white: ColorWhitePoint::D65,
            ref_white_nits: 200,
            ref_peak_nits: 800,
            gamma_rule_version: 1,
            insertion: Insertion::SceneMatching,
            input_intent: VersionedIntent::new(IntentId::SceneMatching),
        },
    );
    let journal = JournalCommand::DoBatch(vec![
        Operation::AddAsset { asset },
        Operation::AddLutAsset { asset: lut },
        Operation::SetColorContext { color_context },
    ]);
    let decoded: JournalCommand =
        serde_json::from_slice(&serde_json::to_vec(&journal).unwrap()).unwrap();
    assert_eq!(journal, decoded);
    let mut history = History::new(
        Document::default(),
        RetentionPolicy::NeverFold,
        RoleBounds::TASK,
    )
    .unwrap();
    history.execute(decoded.into()).unwrap();
    let doc = history.document();
    let bytes = serialize_project_document(doc).unwrap();
    let file: ProjectFile = serde_json::from_str(&bytes).unwrap();
    assert_eq!(file.document, *doc.as_ref());
    assert_eq!(file.format_version, 4);
    let dir = kinewright_media::test_support::TempDirectory::new("cc8-project");
    let path = dir.path("edit.kinewright");
    std::fs::write(&path, &bytes).unwrap();
    let (loaded, version, _) = load_document(&path).unwrap();
    assert_eq!(version, 4);
    assert_eq!(loaded, *doc.as_ref());
    assert_eq!(serialize_project_document(&loaded).unwrap(), bytes);
    for (needle, replacement) in [
        (r#""sources": {"#, r#""sources": {"1": "auto","#),
        (r#""management": {"#, r#""management": {"future": 1,"#),
        (r#""1": {"#, r#""404": {"#),
        (r#""space": "hdr2020""#, r#""space": "sdr709""#),
        (r#""ref_peak_nits": 800"#, r#""ref_peak_nits": 399"#),
        (
            r#""authored_space": "hdr2020""#,
            r#""authored_space": "future""#,
        ),
    ] {
        let invalid = bytes.replace(needle, replacement);
        assert_ne!(invalid, bytes);
        std::fs::write(&path, invalid).unwrap();
        assert!(load_document(&path).is_err(), "{replacement}");
    }
}

#[cfg(feature = "test-util")]
#[test]
fn retained_studio_root_keeps_hdr_history_in_v3() {
    use kinewright_core::{ColorContext, Command, Operation};
    use kinewright_project::{
        bundle::{BundleWriteAdmission, LoadedBundle, ProjectBundle},
        operation_actor::Core,
        operation_history::{HistoryPool, PoolLimits},
    };
    let temp = kinewright_media::test_support::TempDirectory::new("cc8-studio");
    let path = temp.path("studio.kinewright");
    let core = Core::for_test(Document::default()).unwrap();
    let mut color_context = ColorContext::hdr_rec2020();
    color_context.management.working_reference.peak_nits = 4000;
    core.send(Command::Do(Operation::SetColorContext { color_context }))
        .unwrap();
    let mut bundle = ProjectBundle::activate(
        &path,
        BundleWriteAdmission::new_document(),
        core.history_pool(),
    )
    .unwrap();
    let inputs = bundle.empty_inputs().unwrap();
    bundle.save(&core, &inputs.reference).unwrap();
    drop(inputs);
    drop(bundle);
    let root: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(root["format_version"], 3);
    let mut loaded = LoadedBundle::read(&path, &HistoryPool::new(PoolLimits::default())).unwrap();
    let restored = loaded.open_manual().unwrap();
    assert_eq!(
        restored.export_history().unwrap(),
        core.export_history().unwrap()
    );
}
