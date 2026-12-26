use crate::{
    editing_session::Ja1EditingSession, media_sandbox::observe_confined_probes,
    operation_actor::Core, storage_budget::StorageLimits,
};
use kinewright_core::{
    ColorContext, ColorPrimaries, ColorTransfer, ColorWhitePoint, Command, Document,
    HdrMetadataKind::{ContentLight, MasteringDisplay},
    HdrMetadataScope::{Frame, Stream},
    HdrMetadataStatus::{Malformed, Valid},
    Insertion, IntentId, Operation, SourceInterpretation, VersionedIntent,
};
use kinewright_media::{
    owned_io::observe_stream_info_probes,
    probe_fixture_observed,
    test_support::{GeneratedMedia, TempDirectory, workspace_target_dir},
};

const MASTER: &str = "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)";

fn clip(stream: &[&str], output: &[&str]) -> GeneratedMedia {
    let mut args = vec!["-f", "lavfi"];
    args.extend_from_slice(stream);
    args.extend([
        "-i",
        "color=black:s=64x64:r=24:d=0.1,format=yuv420p10le",
        "-an",
        "-c:v",
        "libx264",
        "-threads",
        "1",
    ]);
    args.extend_from_slice(output);
    GeneratedMedia::ffmpeg("studio-hdr", &args, "mp4")
}

#[test]
fn studio_keeps_stream_and_frame_claims_across_a_source_lock_and_reopen() {
    let root = TempDirectory::new_in(&workspace_target_dir(), "studio-hdr-lock");
    let video = clip(
        &["-mastering_display", MASTER, "-content_light", "800,300"],
        &[
            "-color_primaries",
            "bt2020",
            "-colorspace",
            "bt2020nc",
            "-color_trc",
            "smpte2084",
            "-color_range",
            "tv",
            "-x264-params",
            &format!("mastering-display={MASTER}:cll=1000,400"),
        ],
    );
    let direct = probe_fixture_observed(video.path(), &()).unwrap();
    let records = &direct.hdr_source_metadata;
    assert_eq!(records.len(), 4);
    assert_eq!(records[0].kind, MasteringDisplay);
    assert_eq!(records[0].fields["min_luminance"], "50/10000");
    assert_eq!(records[1].scope, Stream);
    assert_eq!(records[1].fields["max_content"], "800");
    assert_eq!(records[3].scope, Frame(0));
    assert_eq!(records[3].fields["max_content"], "1000");
    assert_eq!(records[3].fields["max_average"], "400");

    let core = Core::for_test(Document::default()).unwrap();
    let mut owner = Ja1EditingSession::new(root.root(), &core, StorageLimits::default()).unwrap();
    let ((result, confined), local) = observe_stream_info_probes(|| {
        observe_confined_probes(|| owner.import_owned_media(video.path()))
    });
    let (asset, _) = result.unwrap();
    assert_eq!(local, 0);
    assert!(confined > 0);
    assert_eq!(asset.hdr_source_metadata, direct.hdr_source_metadata);
    assert_eq!(asset.color_description, direct.color_description);
    assert_eq!(
        asset.color_description.white_point,
        ColorWhitePoint::Unknown
    );
    let light = asset.hdr_metadata_report(ContentLight);
    assert_eq!(light.records, [(1, Valid), (3, Valid)]);
    assert_eq!(light.selected, Some(1));
    assert_eq!(light.conflicts, [3]);

    let mut color_context = ColorContext::hdr_rec2020();
    color_context.management.sources.insert(
        asset.id,
        SourceInterpretation::Explicit {
            transfer: ColorTransfer::Smpte2084,
            primaries: ColorPrimaries::Bt2020,
            white: ColorWhitePoint::D65,
            ref_white_nits: 203,
            ref_peak_nits: 1500,
            gamma_rule_version: 1,
            insertion: Insertion::AppearancePreserving,
            input_intent: VersionedIntent::new(IntentId::DisplayToScene),
        },
    );
    core.request(Command::Do(Operation::SetColorContext {
        color_context: color_context.clone(),
    }))
    .unwrap();
    let path = root.path("locked.kinewright");
    owner.first_save(&path, StorageLimits::default()).unwrap();
    let pool = core.history_pool().clone();
    drop(owner);
    drop(core);
    drop(video);

    let reopened = Ja1EditingSession::open(&path, &pool).unwrap();
    let saved = reopened.core().export_history().unwrap();
    let document = &saved.history().document;
    assert_eq!(document.asset(asset.id), Some(&asset));
    assert_eq!(document.color_context, color_context);
    let resolved = document
        .color_context
        .management
        .resolve_source(&asset)
        .unwrap();
    assert!(resolved.locked);
    assert_eq!(resolved.reference.peak_nits, 1500);
}

#[test]
fn studio_reports_malformed_first_frame_light_without_selecting_it() {
    let root = TempDirectory::new_in(&workspace_target_dir(), "studio-hdr-malformed");
    let video = clip(&[], &["-x264-params", "cll=400,600"]);
    let core = Core::for_test(Document::default()).unwrap();
    let mut owner = Ja1EditingSession::new(root.root(), &core, StorageLimits::default()).unwrap();
    let (asset, _) = owner.import_owned_media(video.path()).unwrap();
    let light = asset.hdr_metadata_report(ContentLight);
    assert_eq!(light.status, Malformed);
    assert_eq!(light.selected, None);
    assert_eq!(asset.hdr_source_metadata[0].scope, Frame(0));
    assert_eq!(asset.hdr_source_metadata[0].fields["max_content"], "400");
    assert_eq!(asset.hdr_source_metadata[0].fields["max_average"], "600");
}

#[test]
fn studio_attributes_hdr_only_to_the_selected_video() {
    use crate::{bundle_copy::SessionStore, media_sandbox};
    use kinewright_core::AssetId;
    use std::sync::{Arc, atomic::AtomicBool};

    let plain = clip(&[], &[]);
    let tagged = clip(
        &["-content_light", "800,300"],
        &["-x264-params", "cll=1000,400"],
    );
    let pair = GeneratedMedia::ffmpeg(
        "studio-two-video-tracks",
        &[
            "-i",
            plain.path().to_str().unwrap(),
            "-i",
            tagged.path().to_str().unwrap(),
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-c",
            "copy",
            "-disposition:v:0",
            "default",
            "-disposition:v:1",
            "0",
        ],
        "mp4",
    );
    let root = TempDirectory::new_in(&workspace_target_dir(), "studio-hdr-selection");
    let mut owner = SessionStore::create(root.root(), StorageLimits::default()).unwrap();
    let mut input = std::fs::File::open(pair.path()).unwrap();
    let size = input.metadata().unwrap().len();
    let (asset, entry, _pins) = owner
        .store_mut()
        .import_media(&mut input, size, AssetId(7), pair.path(), None)
        .unwrap();
    assert_eq!(
        entry.media_interpretation().unwrap().video.unwrap().index,
        0
    );
    assert!(asset.hdr_source_metadata.is_empty());
    assert!(
        serde_json::to_value(&asset)
            .unwrap()
            .get("hdr_source_metadata")
            .is_none()
    );

    let selected = owner
        .store()
        .certify_media_parts(
            &entry.object,
            entry.chunk_table_ref().unwrap(),
            None,
            None,
            None,
        )
        .unwrap()
        .with_selected_streams(Some(1), None)
        .unwrap();
    let direct = selected
        .probe_asset(asset.id, pair.path(), Arc::new(AtomicBool::new(false)))
        .unwrap();
    let confined = media_sandbox::probe(pair.path(), &selected, None).unwrap();
    assert_eq!(confined.video_stream, Some(1));
    assert_eq!(confined.hdr_source_metadata, direct.hdr_source_metadata);
    let records = confined.hdr_source_metadata;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].scope, Stream);
    assert_eq!(records[0].fields["max_content"], "800");
    assert_eq!(records[1].scope, Frame(0));
    assert_eq!(records[1].fields["max_content"], "1000");
}
