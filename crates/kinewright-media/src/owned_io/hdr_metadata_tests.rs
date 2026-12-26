use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use kinewright_core::{
    AssetId, ColorWhitePoint,
    HdrMetadataKind::{ContentLight, MasteringDisplay},
    HdrMetadataScope::Frame,
    HdrMetadataStatus::{Malformed, Missing, Valid},
    MediaAsset,
};

use crate::{decode::probe_path, test_support::GeneratedMedia};

const MASTER: &str = "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)";

fn probes(options: &[&str]) -> [MediaAsset; 2] {
    crate::initialize_ffmpeg().unwrap();
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "color=black:s=64x64:r=24:d=0.1,format=yuv420p10le",
        "-an",
        "-c:v",
        "libx264",
        "-threads",
        "1",
    ];
    args.extend_from_slice(options);
    let clip = GeneratedMedia::ffmpeg("probe-hdr", &args, "mp4");
    let legacy = probe_path(clip.path(), AssetId(1)).unwrap();
    let (_dir, _path, source) = super::tests::bytes_fixture(&fs::read(clip.path()).unwrap());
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
