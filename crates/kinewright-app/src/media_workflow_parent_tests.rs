//! A Source overwrite over a clip that a layer follows.

use kinewright_core::{
    Clip, ClipContent, ColorDescription, Document, MediaKind, ParentLink, SolidColor, Track,
    TrackKind,
};

use super::*;
use crate::graphic_copy_ui::tests::Bench;

const TAKE: AssetId = AssetId(1);

fn document() -> Document {
    let mut document = Document::default();
    let lane = |id: u64| {
        let black = SolidColor { r: 0, g: 0, b: 0 };
        let mut clip = Clip::showing(
            kinewright_core::ClipId(id),
            ClipContent::Solid(black),
            TimeCode(0)..TimeCode(30),
            TimeCode(0),
        );
        clip.parent = (id == 2).then(|| {
            Box::new(ParentLink {
                clip: Some(kinewright_core::ClipId(1)),
                ..ParentLink::default()
            })
        });
        Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }
    };
    document.tracks = vec![lane(1), lane(2)];
    document.duration = TimeCode(30);
    let asset = MediaAsset {
        id: TAKE,
        path: "take.mov".into(),
        remote_locator: None,
        name: "take".to_owned(),
        duration: TimeCode(400),
        fps: document.fps,
        kind: MediaKind::Video,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint {
            content_sha256: Some("a".repeat(64)),
            byte_len: Some(4),
        },
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    (Operation::AddAsset { asset })
        .apply(&mut document)
        .unwrap();
    document
}

#[test]
fn a_source_overwrite_lets_go_of_the_layers_of_what_it_covers() {
    let document = document();
    let mut bench = Bench::on(document.clone());
    let session = bench.app.focused_mut();
    session.position = TimeCode(0);
    session.selected_asset = Some(TAKE);
    session.source_position = TimeCode(0);
    session.source_in = TimeCode(0);
    session.source_out = TimeCode(30);
    session.source_video_target = Some(TrackId(1));
    session.source_audio_target = None;
    let asset = document.asset(TAKE).unwrap();
    let pending = PendingSourceEdit {
        session_id: session.id,
        timeline: session.open_timeline(),
        request_id: 5,
        asset_id: TAKE,
        path: asset.path.clone(),
        fingerprint: asset.source_fingerprint.clone(),
        expected_revision: session.revision,
        selected_asset: Some(TAKE),
        source_position: TimeCode(0),
        timeline_in: TimeCode(0),
        source_in: TimeCode(0),
        source_out: TimeCode(30),
        video_target: Some(TrackId(1)),
        audio_target: None,
        mode: ThreePointMode::Overwrite,
    };
    let response = MediaStatusResponse {
        session_id: pending.session_id,
        asset_id: TAKE,
        request_id: 5,
        path: pending.path.clone(),
        fingerprint: pending.fingerprint.clone(),
        status: MediaAvailabilityStatus {
            kind: MediaAvailabilityKind::OnlineVerified,
            observed_fingerprint: None,
            reason: None,
        },
    };
    bench.app.pending_source_edit = Some(pending);
    bench
        .app
        .complete_pending_source_edit_revalidation(&response);
    bench.settle();
    let after = bench.document();
    assert_eq!(after.tracks[0].clips.len(), 1);
    assert_eq!(after.tracks[0].clips[0].asset, TAKE);
    assert_eq!(after.tracks[1].clips[0].parent_clip(), None);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, document.tracks);
}
