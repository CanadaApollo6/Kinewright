use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use kinewright_core::{
    AssetId, ColorWhitePoint,
    HdrMetadataKind::{ContentLight, MasteringDisplay},
    HdrMetadataScope::{Frame, Stream},
    HdrMetadataStatus::{Malformed, Missing, Valid},
    MediaAsset,
};

use crate::{
    decode::probe_path,
    test_support::{GeneratedMedia, TempDirectory, run_ffmpeg},
};

const MASTER: &str = "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)";

fn clip(input_options: &[&str], options: &[&str]) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let mut args = vec!["-f", "lavfi"];
    args.extend_from_slice(input_options);
    args.extend([
        "-i",
        "color=black:s=64x64:r=24:d=0.1,format=yuv420p10le",
        "-an",
        "-c:v",
        "libx264",
        "-threads",
        "1",
    ]);
    args.extend_from_slice(options);
    GeneratedMedia::ffmpeg("probe-hdr", &args, "mp4")
}

fn probes(options: &[&str]) -> [MediaAsset; 2] {
    probe_both(clip(&[], options).path())
}

fn probe_both(path: &Path) -> [MediaAsset; 2] {
    let legacy = probe_path(path, AssetId(1)).unwrap();
    let (_dir, _path, source) = super::tests::bytes_fixture(&fs::read(path).unwrap());
    let certified = source
        .probe_asset(
            AssetId(1),
            Path::new("missing/provenance.mp4"),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    [legacy, certified]
}

#[test]
fn first_frame_preserves_mastering_rationals_and_light() {
    let assets = probes(&[
        "-color_primaries",
        "bt2020",
        "-colorspace",
        "bt2020nc",
        "-color_trc",
        "smpte2084",
        "-x264-params",
        &format!("mastering-display={MASTER}:cll=1000,400"),
    ]);
    assert_eq!(
        assets
            .each_ref()
            .map(|asset| asset.hdr_metadata_report(MasteringDisplay).status),
        [Valid; 2]
    );
    for asset in assets {
        assert_eq!(
            asset.color_description.white_point,
            ColorWhitePoint::Unknown
        );
        assert_eq!(asset.assumed_from, None);
        let mastering = asset.hdr_metadata_report(MasteringDisplay);
        let display = &asset.hdr_source_metadata[mastering.selected.unwrap()];
        assert_eq!(display.scope, Frame(0));
        assert_eq!(
            display.fields,
            [
                ("red_x", "34000/50000"),
                ("red_y", "16000/50000"),
                ("green_x", "13250/50000"),
                ("green_y", "34500/50000"),
                ("blue_x", "7500/50000"),
                ("blue_y", "3000/50000"),
                ("white_point_x", "15635/50000"),
                ("white_point_y", "16450/50000"),
                ("min_luminance", "50/10000"),
                ("max_luminance", "10000000/10000"),
            ]
            .map(|(k, v)| (k.into(), v.into()))
            .into()
        );
        let light = asset.hdr_metadata_report(ContentLight);
        assert_eq!(light.status, Valid);
        let record = &asset.hdr_source_metadata[light.selected.unwrap()];
        assert_eq!(record.scope, Frame(0));
        assert_eq!(record.fields["max_content"], "1000");
        assert_eq!(record.fields["max_average"], "400");
        assert_eq!(asset.hdr_source_metadata.len(), 2);
    }
}

#[test]
fn malformed_light_keeps_both_values_and_no_selection() {
    let assets = probes(&["-x264-params", "cll=400,600"]);
    assert_eq!(
        assets
            .each_ref()
            .map(|asset| asset.hdr_metadata_report(ContentLight).status),
        [Malformed; 2]
    );
    for asset in assets {
        assert_eq!(asset.hdr_metadata_report(MasteringDisplay).status, Missing);
        let light = asset.hdr_metadata_report(ContentLight);
        assert_eq!(light.selected, None);
        assert_eq!(asset.hdr_source_metadata[0].fields["max_content"], "400");
        assert_eq!(asset.hdr_source_metadata[0].fields["max_average"], "600");
    }
}

#[test]
fn ordinary_sdr_omits_hdr_evidence() {
    for asset in probes(&[
        "-color_primaries",
        "bt709",
        "-colorspace",
        "bt709",
        "-color_trc",
        "bt709",
    ]) {
        for kind in [MasteringDisplay, ContentLight] {
            assert_eq!(asset.hdr_metadata_report(kind).status, Missing);
        }
        assert!(
            serde_json::to_value(asset)
                .unwrap()
                .get("hdr_source_metadata")
                .is_none()
        );
    }
}

#[test]
fn stream_precedes_the_conflicting_frame_without_hiding_either() {
    let video = clip(
        &["-mastering_display", MASTER, "-content_light", "800,300"],
        &[
            "-x264-params",
            &format!("mastering-display={MASTER}:cll=1000,400"),
        ],
    );
    for asset in probe_both(video.path()) {
        let records = &asset.hdr_source_metadata;
        assert_eq!(
            records
                .iter()
                .map(|r| (r.scope, r.kind))
                .collect::<Vec<_>>(),
            [
                (Stream, MasteringDisplay),
                (Stream, ContentLight),
                (Frame(0), MasteringDisplay),
                (Frame(0), ContentLight)
            ]
        );
        assert_eq!(records[0].fields["green_x"], "13250/50000");
        assert_eq!(records[0].fields["min_luminance"], "50/10000");
        let mastering = asset.hdr_metadata_report(MasteringDisplay);
        assert_eq!(mastering.selected, Some(0));
        assert!(mastering.conflicts.is_empty());
        assert_eq!(records[1].fields["max_content"], "800");
        assert_eq!(records[1].fields["max_average"], "300");
        assert_eq!(records[3].fields["max_content"], "1000");
        assert_eq!(records[3].fields["max_average"], "400");
        let light = asset.hdr_metadata_report(ContentLight);
        assert_eq!(light.records, [(1, Valid), (3, Valid)]);
        assert_eq!(light.selected, Some(1));
        assert_eq!(light.conflicts, [3]);
    }
}

#[test]
fn import_stops_before_metadata_that_first_appears_in_the_second_gop() {
    let dir = TempDirectory::new("late-hdr");
    let first = clip(&[], &[]);
    let second = clip(&[], &["-x264-params", "cll=1000,400"]);
    fs::copy(first.path(), dir.path("first.mp4")).unwrap();
    fs::copy(second.path(), dir.path("second.mp4")).unwrap();
    let list = dir.path("list.txt");
    fs::write(&list, "file 'first.mp4'\nfile 'second.mp4'\n").unwrap();
    let path = dir.path("both.mp4");
    run_ffmpeg(
        &["-f", "concat", "-i", list.to_str().unwrap(), "-c", "copy"],
        &path,
    );

    for asset in probe_both(&path) {
        assert_eq!(asset.duration, kinewright_core::TimeCode(6));
        assert_eq!(asset.hdr_metadata_report(ContentLight).status, Missing);
    }
    let (_dir, _path, source) = super::tests::bytes_fixture(&fs::read(path).unwrap());
    let mut video = source
        .open_video(0, Arc::new(AtomicBool::new(false)))
        .unwrap();
    for i in 0..=3 {
        let frame = video.next_frame().unwrap().unwrap();
        let light = frame.side_data(ffmpeg_next::frame::side_data::Type::ContentLightLevel);
        assert_eq!(light.is_some(), i == 3);
    }
}

#[test]
fn certified_evidence_respects_cancellation_and_selected_video() {
    let plain = clip(&[], &[]);
    let tagged = clip(
        &["-content_light", "800,300"],
        &["-x264-params", "cll=1000,400"],
    );
    let pair = GeneratedMedia::ffmpeg(
        "two-video-tracks",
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
        ],
        "mp4",
    );
    let (_dir, _path, source) = super::tests::bytes_fixture(&fs::read(pair.path()).unwrap());
    let probe = |track, cancelled| {
        source
            .clone()
            .with_selected_streams(Some(track), None)
            .unwrap()
            .probe_asset(
                AssetId(1),
                plain.path(),
                Arc::new(AtomicBool::new(cancelled)),
            )
    };
    assert!(matches!(
        probe(1, true),
        Err(super::OwnedIoError::Cancelled)
    ));
    assert_eq!(source.accepted_output_bytes(), 0);
    assert!(probe(0, false).unwrap().hdr_source_metadata.is_empty());
    let selected = probe(1, false).unwrap();
    let records = &selected.hdr_source_metadata;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].scope, Stream);
    assert_eq!(records[0].fields["max_content"], "800");
    assert_eq!(records[1].scope, Frame(0));
    assert_eq!(records[1].fields["max_content"], "1000");
}
