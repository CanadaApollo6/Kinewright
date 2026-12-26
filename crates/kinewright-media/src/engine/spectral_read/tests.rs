use std::sync::Arc;

use crate::{
    FfmpegMediaEngine, SessionMedia,
    audio::packet_index::tests::{Point, certify, hooked},
    owned_io::{ManifestFonts, PlaybackInputs},
    spectral::{MAX_QUERY_FRAMES, SpectralRepair, StereoExcerpt, spectrogram},
    test_support::{
        GeneratedMedia, TempDirectory, pseudo_random_amplitude, single_clip_document, wav_f32,
    },
};
use kinewright_core::{AssetId, ExportCancellation, MediaAsset, MediaError};

fn engine() -> Arc<FfmpegMediaEngine> {
    let root = TempDirectory::new("spectral-read");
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

fn asset(file: &GeneratedMedia) -> MediaAsset {
    crate::decode::probe_path(file.path(), AssetId(1)).unwrap()
}

fn legacy(engine: &Arc<FfmpegMediaEngine>, asset: &MediaAsset) -> Arc<SessionMedia> {
    engine.legacy_media(
        crate::locator::fixture_grant(),
        Arc::new(single_clip_document(asset.clone())),
    )
}

fn wav(pcm: &[f32]) -> GeneratedMedia {
    GeneratedMedia::from_bytes("spectral-read", "wav", &wav_f32(pcm, 48_000, 2))
}

#[test]
fn reads_match_full_source_spectrogram_and_repair_through_the_physical_edges() {
    let engine = engine();
    let samples = pseudo_random_amplitude(2 * 199_763, 0.5);
    let file = wav(&samples);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let full = StereoExcerpt {
        start: 0,
        source_frames: 199_763,
        samples: &samples,
    };
    assert_ne!(
        crate::clock::frame_to_samples(asset.duration, 48_000, asset.fps),
        full.source_frames
    );
    for query in [0..523, 107_397..110_523, 197_113..199_713, 199_221..200_503] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &cancel)
            .unwrap();
        let output = query.start..query.end.min(full.source_frames);
        assert_eq!(read.frames(), output);
        let input = read.excerpt();
        let start = query.start.saturating_sub(2047);
        let end = (query.end + 2047).min(full.source_frames);
        assert_eq!(input.start, start);
        assert_eq!(
            read.source_frames(),
            (end == full.source_frames).then_some(end)
        );
        assert_eq!(
            input.samples,
            &samples[2 * usize::try_from(start).unwrap()..2 * usize::try_from(end).unwrap()]
        );
        let again = media.read_spectral_audio(&asset, query, &cancel).unwrap();
        assert_eq!(again.excerpt().samples, input.samples);
        assert_eq!(
            spectrogram(input, output.clone()).unwrap(),
            spectrogram(full, output.clone()).unwrap()
        );
        let repair = SpectralRepair {
            frames: 0..full.source_frames,
            band_hz: 100..7800,
            attenuation_tenth_db: 240,
        };
        assert_eq!(
            repair.apply(input, output.clone()).unwrap(),
            repair.apply(full, output).unwrap()
        );
    }
}

#[test]
fn invalid_ranges_fail_before_io_and_maximum_query_accepts_both_guards() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let read = media
        .read_spectral_audio(&asset, 3000..3000 + MAX_QUERY_FRAMES, &cancel)
        .unwrap();
    assert_eq!(read.frames(), 3000..48_000);
    assert_eq!(read.source_frames(), Some(48_000));
    hooked(
        |_| panic!("opened a decoder for invalid bounds"),
        || {
            for (start, end) in [
                (9, 9),
                (9, 8),
                (0, MAX_QUERY_FRAMES + 1),
                (1, u64::MAX),
                (u64::MAX - 1, u64::MAX),
                (i64::MAX as u64 - 1, i64::MAX as u64),
            ] {
                assert!(
                    media
                        .read_spectral_audio(&asset, start..end, &cancel)
                        .is_err()
                );
            }
        },
    );
}

#[test]
fn cancellation_before_open_and_during_decode_discards_partial_audio() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let signal = cancel.clone();
    let read = || media.read_spectral_audio(&asset, 30..46_000, &cancel);
    let mut packets = 0;
    let cancelled = hooked(
        move |point| {
            if point == Point::Packet {
                packets += 1;
                if packets == 2 {
                    signal.cancel();
                }
            }
        },
        read,
    );
    assert!(matches!(cancelled, Err(MediaError::Cancelled)));
    assert!(matches!(
        hooked(|_| panic!("opened after cancellation"), read),
        Err(MediaError::Cancelled)
    ));
}

#[test]
fn legacy_rejects_replaced_content_before_and_during_decode() {
    let engine = engine();
    let file = wav(&vec![0.125; 2 * 48_000]);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let read = || media.read_spectral_audio(&asset, 7..301, &cancel);
    let path = file.path().to_path_buf();
    let other = wav(&vec![0.25; 2 * 48_000]);
    let changed = hooked(
        move |point| {
            if point == Point::Opened {
                std::fs::rename(other.path(), &path).unwrap();
            }
        },
        read,
    );
    assert!(changed.is_err());
    assert!(read().is_err());
    let unavailable = engine.unadmitted_media(Arc::default());
    assert!(matches!(
        unavailable.read_spectral_audio(&asset, 7..301, &cancel),
        Err(MediaError::MediaAdmissionRequired)
    ));
}

#[test]
fn no_audio_and_bad_input_are_errors() {
    let engine = engine();
    let video = GeneratedMedia::ffmpeg(
        "spectral-video",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:d=1",
            "-c:v",
            "libx264",
        ],
        "mp4",
    );
    let mut asset = asset(&video);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    assert!(media.read_spectral_audio(&asset, 0..1, &cancel).is_err());
    std::fs::write(video.path(), b"invalid audio").unwrap();
    asset.source_fingerprint = crate::source_fingerprint(video.path()).unwrap();
    let media = legacy(&engine, &asset);
    assert!(media.read_spectral_audio(&asset, 0..1, &cancel).is_err());
}

#[test]
fn owned_uses_only_the_certified_stream_and_rechecks_the_descriptor() {
    let engine = engine();
    let file = GeneratedMedia::ffmpeg(
        "spectral-streams",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.125:s=48000:d=3",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=-0.25:s=48000:d=3",
            "-map",
            "0:a",
            "-map",
            "1:a",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut asset = asset(&file);
    let cancel = ExportCancellation::default();
    let start = 120_027;
    let ordinary = legacy(&engine, &asset)
        .read_spectral_audio(&asset, start..start + 1, &cancel)
        .unwrap();
    assert!(ordinary.excerpt().samples.iter().all(|value| *value > 0.0));
    let source = certify(file.path(), Arc::new(|_| Ok(Arc::new(()))))
        .with_selected_streams(None, Some(1))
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
    let read = || media.read_spectral_audio(&asset, start..start + 1, &cancel);
    let selected = read().unwrap();
    assert_eq!(selected.excerpt().samples.len(), 2 * 4095);
    assert!(selected.excerpt().samples.iter().all(|value| *value < 0.0));
    let mut wrong = asset.clone();
    wrong.path = file.path().to_path_buf();
    assert!(matches!(
        media.read_spectral_audio(&wrong, 1..2, &cancel),
        Err(MediaError::MediaAdmissionRequired)
    ));
    let path = file.path().to_path_buf();
    let changed = hooked(
        move |point| {
            if point == Point::Packet {
                use std::os::unix::fs::FileExt;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .write_all_at(&[0], 0)
                    .unwrap();
            }
        },
        read,
    );
    assert!(changed.is_err());
    assert!(read().is_err());
}

#[test]
fn late_resampled_read_matches_the_decoder_clock_from_zero() {
    let engine = engine();
    let pcm = pseudo_random_amplitude(2 * 191_119, 0.25);
    let file = GeneratedMedia::from_bytes("spectral-rate", "wav", &wav_f32(&pcm, 44_100, 2));
    let mut asset = asset(&file);
    let mut decoder = crate::audio::AudioDecoder::open(file.path(), 48_000, 2, 0, 300_000).unwrap();
    let mut reference = Vec::new();
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        reference.extend(chunk);
    }
    let length = (reference.len() / 2) as u64;
    // The last frame in the document can precede the last decoded sample.
    asset.duration = kinewright_core::TimeCode(1);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let read = media
        .read_spectral_audio(&asset, length - 1331..length + 157, &cancel)
        .unwrap();
    assert_eq!(read.source_frames(), Some(length));
    assert_eq!(read.frames(), length - 1331..length);
    let excerpt = read.excerpt();
    assert_eq!(
        excerpt.samples,
        &reference[2 * usize::try_from(excerpt.start).unwrap()..]
    );
    assert!(
        media
            .read_spectral_audio(&asset, length + 1..length + 100, &cancel)
            .is_err()
    );
}

#[test]
fn a_lost_owned_read_lease_is_not_eof() {
    let engine = engine();
    let file = wav(&vec![0.375; 2 * 48_000]);
    let asset = asset(&file);
    let lease = crate::audio::interruption_tests::Lease::default();
    let inputs = PlaybackInputs::admit(
        Arc::new(single_clip_document(asset.clone())),
        [(asset.id, lease.source(file.path()))].into(),
        Arc::default(),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let media = engine.certified_media(Arc::new(inputs));
    let cancel = ExportCancellation::default();
    let read = || media.read_spectral_audio(&asset, 1000..48_200, &cancel);
    let stopped = hooked(
        move |point| {
            if point == Point::Packet {
                lease.go_away(0, 1);
            }
        },
        read,
    );
    assert!(matches!(
        stopped,
        Err(MediaError::MediaReadTemporarilyUnavailable)
    ));
    assert_eq!(read().unwrap().source_frames(), Some(48_000));
}
