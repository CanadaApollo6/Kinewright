use std::sync::Arc;

use kinewright_core::{Analysis, AssetId, ColorContext, Document, InputTransformReport, TimeCode};

use super::{TempDirectory, high10, probe_path};
use crate::{
    FfmpegMediaEngine, SessionMedia, cc1_fixtures::fallback_gpu, test_support::single_clip_document,
};

const PIXELS: u64 = 64 * 64;
const PQ: [[u16; 3]; 4] = [
    [64, 512, 512],  // black
    [855, 512, 512], // nearest 10-bit limited code to 4000 nits
    [32, 512, 512],  // below black
    [240, 400, 790], // saturated red
];

fn session() -> SessionMedia {
    FfmpegMediaEngine::new_with_test_data_dir(
        fallback_gpu().context(),
        TempDirectory::new("cc8-input-session"),
    )
    .unwrap()
    .into_legacy_fixture()
}

fn footage(directory: &TempDirectory, transfer: &str, patches: &[[u16; 3]]) -> Document {
    crate::initialize_ffmpeg().unwrap();
    let path = high10(directory, transfer, "tv", patches);
    let asset = probe_path(&path, AssetId(47)).unwrap();
    let mut document = single_clip_document(asset);
    document.resolution = (32, 32);
    document
}

fn row(at: i64) -> InputTransformReport {
    InputTransformReport {
        asset: AssetId(47),
        source_frame: TimeCode(at),
        decoded_pixels: PIXELS,
        below_black_channels: 0,
        clipped_channels: 0,
        compressed_pixels: 0,
        clamped_luma_pixels: 0,
    }
}

fn measured(session: &SessionMedia, document: &Document, at: i64) -> Vec<InputTransformReport> {
    let at = TimeCode(at);
    let document = Arc::new(document.clone());
    let (proof, reports) = session
        .working_proof_with_inputs_for_document(Arc::clone(&document), at)
        .unwrap();
    assert_eq!((proof.image.width, proof.image.height), (32, 32));
    assert_eq!(
        proof,
        session.working_proof_for_document(document, at).unwrap()
    );
    reports.expect("the production proof must report HDR input conversions")
}

#[test]
fn cc8_input_proof_counts_the_native_pq_raster_before_compositing() {
    let dir = TempDirectory::new("cc8-input-proof");
    let mut doc = footage(&dir, "smpte2084", &PQ);
    let nits = kinewright_core::reference::pq_eotf(super::expected_signal(PQ[1])[0]).unwrap();
    assert!((nits - 4000.0).abs() < 25.0);
    let session = session();
    let clipped = InputTransformReport {
        clipped_channels: 3 * PIXELS,
        ..row(1)
    };
    assert_eq!(measured(&session, &doc, 1), std::slice::from_ref(&clipped));
    assert_eq!(measured(&session, &doc, 0), [row(0)]);
    assert_eq!(
        measured(&session, &doc, 2),
        [InputTransformReport {
            below_black_channels: 3 * PIXELS,
            ..row(2)
        }]
    );
    assert_eq!(
        measured(&session, &doc, 3),
        [InputTransformReport {
            below_black_channels: PIXELS,
            compressed_pixels: PIXELS,
            ..row(3)
        }]
    );
    assert_eq!(measured(&session, &doc, 1), [clipped]);
    doc.color_context = ColorContext::hdr_rec2020();
    assert!(measured(&session, &doc, 1).is_empty());
}

#[test]
fn cc8_input_proof_reports_only_the_frames_read_by_active_layers() {
    use crate::mo1_fixtures::hold_step_curve;
    use kinewright_core::{ClipContent, ClipId, FreezeFrame, TrackId};

    let dir = TempDirectory::new("cc8-input-freeze");
    let mut doc = footage(&dir, "smpte2084", &PQ);
    let session = session();
    let mut freeze = doc.tracks[0].clone();
    freeze.id = TrackId(2);
    let held = &mut freeze.clips[0];
    held.id = ClipId(2);
    held.content = ClipContent::Freeze(FreezeFrame {
        source_frame: TimeCode(1),
    });
    held.enabled_curve = Some(Box::new(hold_step_curve(&[(0, 0), (1, 1), (3, 0)])));
    doc.tracks.push(freeze);

    let bright = InputTransformReport {
        clipped_channels: 3 * PIXELS,
        ..row(1)
    };
    assert_eq!(measured(&session, &doc, 0), [row(0)]);
    // The live layer and freeze request the same picture.
    assert_eq!(measured(&session, &doc, 1), std::slice::from_ref(&bright));
    // Both source reads count even when the top layer covers the lower one.
    let dark = InputTransformReport {
        below_black_channels: 3 * PIXELS,
        ..row(2)
    };
    assert_eq!(measured(&session, &doc, 2), [bright.clone(), dark]);
    doc.tracks[0].clips[0].enabled = false;
    assert_eq!(measured(&session, &doc, 2), [bright]);
    assert!(measured(&session, &doc, 3).is_empty());
    assert!(measured(&session, &doc, 4).is_empty());
}

#[test]
fn cc8_input_proof_keeps_signed_hlg_distinct_from_pq() {
    let dir = TempDirectory::new("cc8-input-hlg");
    let doc = footage(&dir, "arib-std-b67", &[[32, 512, 512], [721, 512, 512]]);
    let session = session();
    assert_eq!(
        measured(&session, &doc, 0),
        [InputTransformReport {
            clamped_luma_pixels: PIXELS,
            ..row(0)
        }]
    );
    assert_eq!(measured(&session, &doc, 1), [row(1)]);
}
