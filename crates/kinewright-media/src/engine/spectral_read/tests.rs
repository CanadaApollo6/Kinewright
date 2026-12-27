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
    let length = (191_119_u64 * 48_000).div_ceil(44_100);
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
    assert_eq!(excerpt.samples.len() as u64, 2 * (length - excerpt.start));
    // Playback stops before the filter tail. Every sample it does return must match.
    let start = 2 * usize::try_from(excerpt.start).unwrap();
    assert!(excerpt.samples.starts_with(&reference[start..]));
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

#[test]
fn legacy_rejects_an_independently_probed_asset_with_the_same_id() {
    let engine = engine();
    let a = wav(&vec![0.25; 2 * 48_000]);
    let b = wav(&vec![-0.25; 2 * 48_000]);
    let (a, b) = (asset(&a), asset(&b));
    assert_eq!(a.id, b.id);
    let media = legacy(&engine, &a);
    let cancel = ExportCancellation::default();
    let read = |asset| media.read_spectral_audio(asset, 11..100, &cancel);
    assert!(read(&a).unwrap().excerpt().samples.iter().all(|s| *s > 0.0));
    assert!(matches!(read(&b), Err(MediaError::MediaAdmissionRequired)));

    let session = Arc::clone(&media);
    let replacement = Arc::new(single_clip_document(b.clone()));
    let changed = hooked(
        move |point| {
            if point == Point::Opened {
                kinewright_core::Playback::set_document(&*session, Arc::clone(&replacement));
            }
        },
        || read(&a),
    );
    assert!(matches!(changed, Err(MediaError::MediaAdmissionRequired)));
    assert!(matches!(read(&a), Err(MediaError::MediaAdmissionRequired)));
    assert!(read(&b).unwrap().excerpt().samples.iter().all(|s| *s < 0.0));
}

fn with_hole() -> (GeneratedMedia, Vec<f32>) {
    let source = GeneratedMedia::ffmpeg(
        "spectral-continuous",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.3*sin(2*PI*(150*t+220*t*t)):s=48000:n=960:d=6",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut expected = linear_stereo(&source);
    expected.splice(2 * 96_000..2 * 96_000, std::iter::repeat_n(0.0, 2 * 72_000));
    (
        crate::audio::seek_position_tests::with_hole(source.path()),
        expected,
    )
}

fn linear_stereo(file: &GeneratedMedia) -> Vec<f32> {
    let mut decoder =
        crate::audio::AudioDecoder::open(file.path(), 48_000, 2, 0, u64::MAX).unwrap();
    let mut pcm = Vec::new();
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        pcm.extend(chunk);
    }
    pcm
}

#[test]
fn a_guard_ending_inside_a_packet_gap_is_not_eof() {
    let engine = engine();
    let (file, expected) = with_hole();
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    for query in [0..144_000, 109_000..140_000, 94_100..105_000] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &cancel)
            .unwrap();
        assert_eq!(read.frames(), query);
        assert_eq!(read.source_frames(), None);
        let start = usize::try_from(query.start.saturating_sub(2047)).unwrap();
        let end = usize::try_from(query.end + 2047).unwrap();
        assert_eq!(read.excerpt().samples, &expected[2 * start..2 * end]);
    }
}

#[test]
fn a_hole_keeps_later_sound_and_repairs_on_the_source_clock() {
    let engine = engine();
    let (file, expected) = with_hole();
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    let whole = media
        .read_spectral_audio(&asset, 0..400_000, &cancel)
        .unwrap();
    assert_eq!(whole.source_frames(), Some(360_000));
    assert_eq!(whole.excerpt().samples, expected);
    let repair = SpectralRepair {
        frames: 167_927..245_023,
        band_hz: 100..7800,
        attenuation_tenth_db: 240,
    };
    for query in [
        99_000..172_000,
        166_311..170_219,
        240_000..245_501,
        359_990..390_000,
    ] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &cancel)
            .unwrap();
        let output = query.start..query.end.min(360_000);
        assert_eq!(read.frames(), output);
        let input = read.excerpt();
        let start = usize::try_from(input.start).unwrap();
        let end = usize::try_from((query.end + 2047).min(360_000)).unwrap();
        assert!(input.samples == &expected[2 * start..2 * end], "{query:?}");
        assert_eq!(
            repair.apply(input, output.clone()).unwrap(),
            repair.apply(whole.excerpt(), output).unwrap()
        );
    }
    assert!(
        media
            .read_spectral_audio(&asset, 360_000..360_001, &cancel)
            .is_err()
    );
}

#[test]
fn delayed_sound_starts_at_its_position_relative_to_picture() {
    let engine = engine();
    let file = GeneratedMedia::ffmpeg(
        "spectral-delayed",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=5:d=8",
            "-itsoffset",
            "5.5",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25:s=48000:n=960:d=2",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let cancel = ExportCancellation::default();
    for query in [
        0..144_000,
        240_000..255_000,
        240_000..270_000,
        300_000..361_000,
    ] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &cancel)
            .unwrap_or_else(|error| panic!("read {query:?}: {error}"));
        assert_eq!(read.frames(), query.start..query.end.min(360_000));
        assert_eq!(
            read.source_frames(),
            (query.end > 360_000).then_some(360_000)
        );
        let input = read.excerpt();
        for (offset, pair) in input.samples.as_chunks::<2>().0.iter().enumerate() {
            let at = input.start + offset as u64;
            assert!(
                pair.iter()
                    .all(|s| if at < 264_000 { *s == 0.0 } else { *s > 0.1 }),
                "{at}"
            );
        }
    }
}

#[test]
fn thirty_seconds_with_both_guards_are_real_audio() {
    let engine = engine();
    let samples = pseudo_random_amplitude(2 * 36 * 48_000, 0.5);
    let file = wav(&samples);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let query = 240_021..240_021 + MAX_QUERY_FRAMES;
    let read = media
        .read_spectral_audio(&asset, query.clone(), &ExportCancellation::default())
        .unwrap();
    assert_eq!(read.frames(), query);
    assert_eq!(read.source_frames(), None);
    let start = usize::try_from(query.start - 2047).unwrap();
    let end = usize::try_from(query.end + 2047).unwrap();
    assert_eq!(read.excerpt().start, query.start - 2047);
    assert_eq!(read.excerpt().samples, &samples[2 * start..2 * end]);
}

#[test]
fn primed_aac_seeks_keep_the_linear_resampling_phase() {
    let engine = engine();
    let file = GeneratedMedia::ffmpeg(
        "spectral-priming",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.3*sin(2*PI*(150*t+220*t*t)):s=44100:d=8",
            "-c:a",
            "aac",
            "-aac_pns",
            "0",
        ],
        "m4a",
    );
    let linear = linear_stereo(&file);
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let whole = media
        .read_spectral_audio(&asset, 0..400_000, &ExportCancellation::default())
        .unwrap();
    let expected = whole.excerpt().samples;
    assert!(expected.starts_with(&linear));
    assert_eq!(whole.source_frames(), Some(8 * 48_000));
    for query in [0..2048, 240_123..242_123, 381_111..400_000] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &ExportCancellation::default())
            .unwrap();
        let start = usize::try_from(query.start.saturating_sub(2047)).unwrap();
        let end = usize::try_from(query.end + 2047)
            .unwrap()
            .min(expected.len() / 2);
        assert!(
            read.excerpt().samples == &expected[2 * start..2 * end],
            "{query:?}"
        );
    }
}

#[test]
fn resampling_across_a_gap_keeps_silence_and_seeks_in_phase() {
    let engine = engine();
    let source = GeneratedMedia::ffmpeg(
        "spectral-44100",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.3*sin(2*PI*(150*t+220*t*t)):s=44100:n=882:d=6",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let file = crate::audio::seek_position_tests::with_hole(source.path());
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let read = |query| {
        media
            .read_spectral_audio(&asset, query, &ExportCancellation::default())
            .unwrap()
    };
    let whole = read(0..400_000);
    let expected = linear_stereo(&source);
    let samples = whole.excerpt().samples;
    assert_eq!(whole.source_frames(), Some(360_000));
    assert_eq!(samples.len(), 2 * 360_000);
    assert!(
        samples[2 * 95_992..2 * 96_000]
            .iter()
            .any(|v| v.abs() > 0.01)
    );
    assert!(samples[2 * 96_000..2 * 168_000].iter().all(|v| *v == 0.0));
    assert!(samples[2 * 168_100..].starts_with(&expected[2 * 96_100..]));
    for query in [164_001..171_000, 240_173..247_000, 358_111..365_000] {
        let read = read(query.clone());
        let start = usize::try_from(read.excerpt().start).unwrap();
        let end = usize::try_from(query.end + 2047)
            .unwrap()
            .min(samples.len() / 2);
        assert!(
            read.excerpt().samples == &samples[2 * start..2 * end],
            "{query:?}"
        );
    }
}

#[test]
fn certified_reads_require_the_current_asset_before_and_after_decode() {
    let engine = engine();
    let a = wav(&vec![0.25; 2 * 48_000]);
    let b = wav(&vec![-0.25; 2 * 48_000]);
    let source = certify(a.path(), Arc::new(|_| Ok(Arc::new(()))));
    let (a, b) = (asset(&a), asset(&b));
    assert_eq!(a.id, b.id);
    let inputs = PlaybackInputs::admit(
        Arc::new(single_clip_document(a.clone())),
        [(a.id, source)].into(),
        Arc::default(),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let media = engine.certified_media(Arc::new(inputs));
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let read = |asset| media.read_spectral_audio(asset, 11..100, &ExportCancellation::default());
    assert!(read(&a).is_ok());

    let replacement = Arc::new(single_clip_document(b.clone()));
    let session = Arc::clone(&media);
    let changed = hooked(
        move |point| {
            if point == Point::Opened {
                kinewright_core::Playback::set_document(&*session, Arc::clone(&replacement));
            }
        },
        || read(&a),
    );
    assert!(matches!(changed, Err(MediaError::MediaAdmissionRequired)));
    hooked(
        |_| panic!("opened a decoder after the document changed"),
        || {
            assert!(matches!(read(&a), Err(MediaError::MediaAdmissionRequired)));
            assert!(matches!(read(&b), Err(MediaError::MediaAdmissionRequired)));
        },
    );
}

#[test]
fn physical_eof_includes_the_last_resampled_impulses() {
    let engine = engine();
    let mut pcm = vec![0.0; 2 * 44_100];
    pcm[2 * 44_090] = 0.75;
    pcm[2 * 44_099 + 1] = -0.75;
    let file = GeneratedMedia::from_bytes("spectral-tail", "wav", &wav_f32(&pcm, 44_100, 2));
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let read = |range| media.read_spectral_audio(&asset, range, &ExportCancellation::default());
    let whole = read(0..50_000).unwrap();
    assert_eq!(whole.source_frames(), Some(48_000));
    assert_eq!(whole.frames(), 0..48_000);
    let samples = whole.excerpt().samples;
    assert_eq!(samples.len(), 2 * 48_000);
    assert!(samples[2 * 47_989] > 0.5);
    assert!(samples[2 * 47_999 + 1] < -0.5);
    for query in [
        45_951..45_952,
        45_952..45_953,
        45_952..45_954,
        47_999..48_001,
    ] {
        let part = read(query.clone()).unwrap();
        let first = usize::try_from(query.start - 2047).unwrap();
        let end = usize::try_from((query.end + 2047).min(48_000)).unwrap();
        assert_eq!(part.frames(), query.start..query.end.min(48_000));
        assert_eq!(part.excerpt().samples, &samples[2 * first..2 * end]);
    }
    assert!(read(48_000..48_001).is_err());
    assert!(read(48_000..48_000).is_err());
}

fn check_gap(at_ms: u64, gap_ms: u64, rate: u32) {
    let engine = engine();
    let source = GeneratedMedia::ffmpeg(
        "spectral-steady",
        &[
            "-f",
            "lavfi",
            "-i",
            &format!(
                "aevalsrc=0.25+0.05*(random(0)-0.5):s={rate}:n={}:d=33",
                rate / 50
            ),
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let file = GeneratedMedia::ffmpeg(
        "spectral-short-gap",
        &[
            "-i",
            source.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            &format!("setts=ts=TS+gte(TS\\,{at_ms})*{gap_ms}"),
        ],
        "mkv",
    );
    let asset = asset(&file);
    let media = legacy(&engine, &asset);
    let steady = linear_stereo(&source);
    let hole = at_ms * 48..(at_ms + gap_ms) * 48;
    let eof = 33 * 48_000 + gap_ms * 48;
    for query in [
        1_439_999..1_440_001,
        hole.start - 1..hole.end + 1,
        4 * 48_000..34 * 48_000,
        eof - 500..eof + 100,
    ] {
        let read = media
            .read_spectral_audio(&asset, query.clone(), &ExportCancellation::default())
            .unwrap();
        assert_eq!(read.frames(), query.start..query.end.min(eof));
        assert_eq!(
            read.source_frames(),
            (query.end + 2047 > eof).then_some(eof)
        );
        let input = read.excerpt();
        assert_eq!(input.start, query.start - 2047);
        let end = (query.end + 2047).min(eof);
        assert_eq!(input.samples.len() as u64, 2 * (end - input.start));
        for (i, pair) in input.samples.as_chunks::<2>().0.iter().enumerate() {
            let at = input.start + i as u64;
            assert!(
                pair.iter().all(|s| if hole.contains(&at) {
                    *s == 0.0
                } else {
                    *s > 0.1
                }),
                "{query:?} at {at} with gap {hole:?} at {rate} Hz: {pair:?}"
            );
            // Both gaps span complete resampling cycles. Away from the
            // filter edges the following audio must match sample for sample.
            if (hole.end + 100..eof - 100).contains(&at) {
                let original = usize::try_from(at - gap_ms * 48).unwrap();
                assert_eq!(pair, &steady.as_chunks::<2>().0[original], "{at}");
            }
        }
    }
}

#[test]
fn both_guards_inside_a_short_gap_across_the_seek_boundary_are_silent() {
    check_gap(29_900, 150, 48_000);
}

#[test]
fn an_eighty_ms_gap_keeps_the_next_packet_in_place() {
    check_gap(10_000, 80, 48_000);
}

#[test]
fn a_hundred_fifty_ms_gap_is_one_contiguous_hole() {
    check_gap(10_000, 150, 48_000);
    check_gap(10_000, 150, 44_100);
}
