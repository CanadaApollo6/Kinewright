use std::{ops::Range, path::Path, sync::Arc};

use kinewright_core::{
    AssetId, ExportCancellation, MediaAsset, MediaError, MediaKind, MediaSourceOrigin,
};

use crate::{
    FfmpegMediaEngine, SessionMedia,
    audio::{
        interruption_tests::Lease,
        packet_index::tests::{Point, hooked},
    },
    owned_io::{ManifestFonts, PlaybackInputs},
    test_support::{
        GeneratedMedia, TempDirectory, pseudo_random_amplitude, single_clip_document, wav_f32,
    },
};

fn engine() -> Arc<FfmpegMediaEngine> {
    let root = TempDirectory::new("voice-take");
    let mut engine = FfmpegMediaEngine::new_for_harness(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.root().to_path_buf(),
        Some(crate::audio::simulated::SimulatedAudio::stepped()),
        Arc::default(),
        Arc::default(),
    )
    .unwrap();
    engine.test_data_owner = Some(root);
    Arc::new(engine)
}

fn wav(samples: &[f32]) -> GeneratedMedia {
    GeneratedMedia::from_bytes("voice-take", "wav", &wav_f32(samples, 48_000, 2))
}

fn probe(file: &GeneratedMedia) -> MediaAsset {
    crate::decode::probe_path(file.path(), AssetId(1)).unwrap()
}

fn legacy(engine: &Arc<FfmpegMediaEngine>, asset: &MediaAsset) -> Arc<SessionMedia> {
    engine.legacy_media(
        crate::locator::fixture_grant(),
        Arc::new(single_clip_document(asset.clone())),
    )
}

fn dry(
    media: &SessionMedia,
    asset: &MediaAsset,
    frames: Range<u64>,
) -> Result<Vec<f32>, MediaError> {
    media.render_voice_take(
        asset,
        frames,
        Path::new(""),
        0,
        &ExportCancellation::default(),
    )
}

fn assert_same_samples(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "interleaved sample {i}");
    }
}

#[test]
fn bypass_preserves_stereo_bits_through_the_last_frame_and_refuses_short_reads() {
    let engine = engine();
    let mut samples = pseudo_random_amplitude(2 * 199_763, 0.5);
    samples[2 * 197_000] = -0.0;
    samples[2 * 199_763 - 1] = 1.25;
    let file = wav(&samples);
    let asset = probe(&file);
    let media = legacy(&engine, &asset);
    for frames in [0..4800, 107_397..112_523, 194_963..199_763] {
        let selected = dry(&media, &asset, frames.clone()).unwrap();
        let start = 2 * usize::try_from(frames.start).unwrap();
        let end = 2 * usize::try_from(frames.end).unwrap();
        assert_same_samples(&selected, &samples[start..end]);
    }
    for frames in [194_963..199_764, 199_763..204_563] {
        assert!(matches!(
            dry(&media, &asset, frames),
            Err(MediaError::Backend(_))
        ));
    }
    assert!(
        media
            .render_voice_take(
                &asset,
                0..4800,
                Path::new(""),
                50,
                &ExportCancellation::default()
            )
            .is_err()
    );
}

#[test]
fn invalid_bounds_mix_and_media_kind_fail_before_decoding() {
    let engine = engine();
    let file = wav(&vec![0.25; 2 * 48_000]);
    let mut asset = probe(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    hooked(
        |_| panic!("opened an invalid voice selection"),
        || {
            for (start, end) in [
                (10, 9),
                (11, 11),
                (0, 4799),
                (0, 1_440_001),
                (u64::MAX - 4800, u64::MAX),
            ] {
                assert!(matches!(
                    dry(&media, &asset, start..end),
                    Err(MediaError::Backend(_))
                ));
            }
            assert!(
                media
                    .render_voice_take(&asset, 0..4800, Path::new(""), 101, &cancel)
                    .is_err()
            );
            asset.kind = MediaKind::Video;
            assert!(dry(&legacy(&engine, &asset), &asset, 0..4800).is_err());
        },
    );
}

#[test]
fn isolation_gets_real_handles_at_both_edges_and_across_a_decoder_block() {
    let engine = engine();
    let samples = pseudo_random_amplitude(2 * 1_555_005, 0.5);
    let file = wav(&samples);
    let asset = probe(&file);
    let media = legacy(&engine, &asset);
    let longest = dry(&media, &asset, 96_023..1_536_023).unwrap();
    assert_same_samples(&longest, &samples[2 * 96_023..2 * 1_536_023]);
    for (frames, window, selection) in [
        (0..4800, 0_usize..9600, 0..4800),
        (96_023..1_536_023, 23..1_540_823, 96_000..1_536_000),
        (1_550_117..1_555_001, 1_454_117..1_555_005, 96_000..100_884),
    ] {
        let result = media.with_voice_audio(
            &asset,
            frames,
            &ExportCancellation::default(),
            |pcm, cut| {
                assert_eq!(cut, selection);
                assert_same_samples(pcm, &samples[2 * window.start..2 * window.end]);
                Ok(pcm[2 * cut.start..2 * cut.end].to_vec())
            },
        );
        assert_eq!(result.unwrap().len(), 2 * selection.len());
    }
}

#[test]
fn studio_uses_the_admitted_stream_on_the_picture_clock_including_the_resampler_tail() {
    let engine = engine();
    let file = GeneratedMedia::ffmpeg(
        "voice-streams",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=5:d=2",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=-0.25:s=48000:d=2",
            "-itsoffset",
            "0.25",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=44100:n=882:d=1",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-bf",
            "0",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut asset = probe(&file);
    let ordinary = dry(&legacy(&engine, &asset), &asset, 9997..15_023).unwrap();
    assert!(ordinary.iter().all(|v| *v < -0.1));

    let lease = Lease::default();
    let source = lease
        .source(file.path())
        .with_selected_streams(Some(0), Some(2))
        .unwrap();
    asset.path = "inert label".into();
    let inputs = PlaybackInputs::admit(
        Arc::new(single_clip_document(asset.clone())),
        [(asset.id, source)].into(),
        Arc::default(),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let media = engine.certified_media(Arc::new(inputs));
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let start = dry(&media, &asset, 9997..15_023).unwrap();
    assert!(start[..2 * 2003].iter().all(|v| *v == 0.0));
    assert!(
        start[2 * 2003..]
            .as_chunks::<2>()
            .0
            .iter()
            .all(|[l, r]| *l > 0.1 && *r < -0.1)
    );
    let end = dry(&media, &asset, 55_197..60_000).unwrap();
    assert_eq!(end.len(), 2 * 4803);
    assert!(end[end.len() - 1] < -0.1);
    assert!(dry(&media, &asset, 55_197..60_001).is_err());

    let lost = media.with_voice_audio(&asset, 0..4800, &ExportCancellation::default(), |_, _| {
        lease.go_away(0, 1);
        Ok(vec![0.0; 9600])
    });
    assert!(matches!(
        lost,
        Err(MediaError::MediaReadTemporarilyUnavailable)
    ));
    assert!(lease.was_missed());
    let mut changed = std::fs::read(file.path()).unwrap();
    changed[0] ^= 1;
    std::fs::write(file.path(), changed).unwrap();
    assert!(dry(&media, &asset, 0..4800).is_err());
}

#[test]
fn legacy_rejects_stale_document_and_same_size_replacement_during_and_before_a_take() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let other = wav(&vec![0.25; 2 * 48_000]);
    let asset = probe(&file);
    let stale = probe(&other);
    let media = legacy(&engine, &asset);
    assert_eq!(asset.id, stale.id);
    assert!(matches!(
        dry(&media, &stale, 0..4800),
        Err(MediaError::MediaAdmissionRequired)
    ));
    let replaced = media.with_voice_audio(
        &asset,
        7..5007,
        &ExportCancellation::default(),
        |pcm, cut| {
            std::fs::rename(other.path(), file.path()).unwrap();
            Ok(pcm[2 * cut.start..2 * cut.end].to_vec())
        },
    );
    assert!(matches!(replaced, Err(MediaError::Backend(_))));
    assert!(matches!(
        dry(&media, &asset, 7..5007),
        Err(MediaError::Backend(_))
    ));
}

#[test]
fn legacy_rechecks_the_grant_after_processing_without_holding_the_locator_open() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let asset = probe(&file);
    let origin = MediaSourceOrigin::new_project();
    let grant = origin.legacy_media().unwrap();
    let media = engine.legacy_media(grant.clone(), Arc::new(single_clip_document(asset.clone())));
    let revoked = media.with_voice_audio(
        &asset,
        0..4800,
        &ExportCancellation::default(),
        |pcm, cut| {
            assert!(grant.is_quiescent());
            origin.revoke_legacy_media();
            Ok(pcm[2 * cut.start..2 * cut.end].to_vec())
        },
    );
    assert!(matches!(revoked, Err(MediaError::MediaAdmissionRequired)));
    assert!(matches!(
        dry(&media, &asset, 0..4800),
        Err(MediaError::MediaAdmissionRequired)
    ));
}

#[test]
fn cancellation_discards_samples_before_during_and_after_decode() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let asset = probe(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let signal = cancel.clone();
    let render = || media.render_voice_take(&asset, 1..40_000, Path::new(""), 0, &cancel);
    let stopped = hooked(
        move |point| {
            if point == Point::Packet {
                signal.cancel();
            }
        },
        render,
    );
    assert!(matches!(stopped, Err(MediaError::Cancelled)));
    assert!(matches!(
        hooked(|_| panic!("opened after cancellation"), render),
        Err(MediaError::Cancelled)
    ));

    let cancel = ExportCancellation::default();
    let stopped = media.with_voice_audio(&asset, 1..40_000, &cancel, |pcm, cut| {
        cancel.cancel();
        Ok(pcm[2 * cut.start..2 * cut.end].to_vec())
    });
    assert!(matches!(stopped, Err(MediaError::Cancelled)));
}
