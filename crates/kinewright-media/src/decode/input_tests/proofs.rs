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
    let (rows, truncated) = reports
        .expect("the production proof must report HDR input conversions")
        .into_parts();
    assert!(!truncated);
    rows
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

#[test]
fn cc8_input_proof_follows_cached_pictures_across_seeks_and_interpretations() {
    use crate::render::{DecodeStrategy, FrameRenderer, InputReports, RenderScale};
    use kinewright_core::{
        ColorPrimaries, ColorTransfer, ColorWhitePoint, Insertion, IntentId, IntentParams,
        SourceInterpretation, VersionedIntent,
    };

    let dir = TempDirectory::new("cc8-input-prefetch");
    let mut doc = footage(&dir, "smpte2084", &PQ);
    let mut renderer = FrameRenderer::legacy_fixture(fallback_gpu().context());
    // Prime all four pictures without measuring. The decoder ends on red.
    renderer
        .render_working(
            &doc,
            TimeCode::ZERO,
            doc.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Sequential,
        )
        .unwrap();
    let seeks = renderer.video_seek_count();
    let mut read = |doc: &Document, at: i64| {
        let mut rows = InputReports::default();
        let (image, _) = renderer
            .render_working_report(
                doc,
                TimeCode(at),
                doc.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
                Some(&mut rows),
            )
            .unwrap();
        (rows.into_parts().0, image, renderer.video_seek_count())
    };
    let (bright, clipped, after) = read(&doc, 1);
    assert_eq!(after, seeks);
    assert_eq!(
        bright,
        [InputTransformReport {
            clipped_channels: 3 * PIXELS,
            ..row(1)
        }]
    );
    assert_eq!(read(&doc, 0).0, [row(0)]);
    assert_eq!(
        read(&doc, 2).0,
        [InputTransformReport {
            below_black_channels: 3 * PIXELS,
            ..row(2)
        }]
    );
    let (repeat, image, after) = read(&doc, 1);
    assert_eq!(after, seeks);
    assert_eq!(repeat, bright);
    assert_eq!(image, clipped);

    doc.color_context.management.sources.insert(
        AssetId(47),
        SourceInterpretation::Explicit {
            transfer: ColorTransfer::Smpte2084,
            primaries: ColorPrimaries::Bt2020,
            white: ColorWhitePoint::D65,
            ref_white_nits: 203,
            ref_peak_nits: 1000,
            gamma_rule_version: 1,
            insertion: Insertion::AppearancePreserving,
            input_intent: VersionedIntent {
                params: IntentParams::Eetf {
                    source_ceiling_nits: Some(10_000),
                },
                ..VersionedIntent::new(IntentId::EetfToTarget)
            },
        },
    );
    let (wide, mapped, _) = read(&doc, 1);
    assert_eq!(wide, [row(1)]);
    assert_ne!(mapped, clipped);
    doc.color_context.management.sources.clear();
    assert_eq!(read(&doc, 1).0, bright);
}

#[test]
fn cc8_input_proof_reports_both_blend_samples_and_distinct_assets() {
    use kinewright_core::{ClipId, TrackId};

    let dir = TempDirectory::new("cc8-input-blend");
    let original = footage(&dir, "smpte2084", &PQ);
    let mut doc = crate::mo4_fixtures::running_back(&original.media_pool[0], 100, true);
    doc.resolution = original.resolution;
    let mut other = original.media_pool[0].clone();
    other.id = AssetId(48);
    let mut track = original.tracks[0].clone();
    track.id = TrackId(2);
    track.clips[0].id = ClipId(2);
    track.clips[0].asset = other.id;
    track.clips[0].source_range.end = doc.duration;
    doc.media_pool.push(other);
    doc.tracks.push(track);
    // At project frame 1, the reverse clip mixes source frames 1 and 2.
    let bright = InputTransformReport {
        clipped_channels: 3 * PIXELS,
        ..row(1)
    };
    let dark = InputTransformReport {
        below_black_channels: 3 * PIXELS,
        ..row(2)
    };
    assert_eq!(
        measured(&session(), &doc, 1),
        [
            bright.clone(),
            dark,
            InputTransformReport {
                asset: AssetId(48),
                ..bright
            }
        ]
    );
}

#[test]
fn cc8_input_rows_stay_bounded_and_in_source_order_across_repeats() {
    use crate::render::InputReports;
    let limit = i64::try_from(InputReports::LIMIT).unwrap();
    let mut reports = InputReports::default();
    for frame in (1..=limit).rev() {
        reports.record(row(frame));
        reports.record(row(frame));
    }
    let (at_limit, truncated) = reports.clone().into_parts();
    assert!(!truncated);
    assert_eq!(at_limit, (1..=limit).map(row).collect::<Vec<_>>());
    // New low keys displace higher keys. A repeated high key stays omitted.
    reports.record(row(0));
    for frame in limit..=10_000 {
        reports.record(row(frame));
        reports.record(row(1));
    }
    let (subset, truncated) = reports.into_parts();
    assert!(truncated);
    assert_eq!(subset, (0..limit).map(row).collect::<Vec<_>>());
}
