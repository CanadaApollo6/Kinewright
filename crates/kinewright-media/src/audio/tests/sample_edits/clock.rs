use super::*;
fn delivered(doc: &Document) -> Vec<f32> {
    crate::export::mix_audio(doc, &parity_settings(doc.fps)).unwrap()
}

fn delayed_recording() -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "delayed-picture",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=5:d=1",
            "-itsoffset",
            "0.2",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|0.25*sin(2*PI*3000*t):s=48000:n=960:d=0.5",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(25);
    put_recording(&mut doc, 0, 0..24_000, 24_000);
    (file, doc)
}
#[test]
fn count_and_dry_playback_include_the_delay_to_picture() {
    let (file, mut doc) = delayed_recording();
    let cancel = ExportCancellation::default();
    assert_eq!(decoded_audio_frames(file.path(), &cancel).unwrap(), 33_600);
    doc.tracks[0].clips.clear();
    doc.duration = TimeCode::ZERO;
    put_recording(&mut doc, 0, 0..33_600, 33_600);
    let dry = delivered(&doc);
    assert_eq!(dry.len(), 2 * 33_600);
    assert!(dry[..2 * 9600].iter().all(|&x| x == 0.));
    for pair in dry[2 * 9600..].as_chunks::<2>().0 {
        assert_eq!(pair[0].to_bits(), 0.25_f32.to_bits());
    }
    check_pcm(&playback(&doc, 20, 48_000), &dry[2 * 32_032..]);
}
#[test]
fn a_gap_keeps_every_stereo_pair_in_place() {
    crate::initialize_ffmpeg().unwrap();
    let source = GeneratedMedia::ffmpeg(
        "numbered-pairs",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=(n+1)/32768|-(24000-n)/32768:s=48000:n=960:d=0.5",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let file = GeneratedMedia::ffmpeg(
        "numbered-gap",
        &[
            "-i",
            source.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            "setts=ts=TS+gte(TS\\,200)*30",
        ],
        "mkv",
    );
    let mut dry = (0_i16..24_000)
        .flat_map(|n| [f32::from(n + 1) / 32768., f32::from(n - 24_000) / 32768.])
        .collect::<Vec<_>>();
    dry.splice(2 * 9600..2 * 9600, [0.; 2 * 1440]);
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(14);
    put_recording(&mut doc, 0, 0..25_440, 25_440);
    let cancel = ExportCancellation::default();
    assert_eq!(decoded_audio_frames(file.path(), &cancel).unwrap(), 25_440);
    check_pcm(&delivered(&doc), &dry);
}
#[test]
fn measured_recording_skips_only_the_pairs_before_picture() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "early-numbered",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=(n+1)/32768|-(24000-n)/32768:s=48000:n=960:d=0.5",
            "-itsoffset",
            "0.2",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=5:d=1",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let cancel = ExportCancellation::default();
    let pcm = (0_i16..24_000)
        .flat_map(|n| [f32::from(n + 1) / 32768., f32::from(n - 24_000) / 32768.])
        .collect::<Vec<_>>();
    let full =
        decode_audio_samples_with_source(file.path(), 0..24_000, true, 48_000, 2, &cancel, None)
            .unwrap();
    check_pcm(&full, &pcm);
    let expected = &pcm[9600 * 2..];
    let measured = decoded_audio_frames(file.path(), &cancel).unwrap();
    assert_eq!(measured, 14_400);
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(25);
    put_recording(&mut doc, 0, 0..measured, measured);
    let check = |doc: &Document, expected: &[f32]| {
        check_pcm(&delivered(doc), expected);
        for frame in 0..doc.duration.0 {
            let start = frame_to_samples(TimeCode(frame), 48_000, doc.fps);
            check_pcm(
                &playback(doc, frame, 48_000),
                &expected[2 * usize::try_from(start).unwrap()..],
            );
        }
    };
    check(&doc, expected);
}
