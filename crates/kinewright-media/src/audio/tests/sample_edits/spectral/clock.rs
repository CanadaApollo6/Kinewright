use super::*;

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
    let repair = correction(4001..20_003);
    let expected = reference(&dry, &repair);
    set(&mut doc, 1, repair);
    check_pcm(&delivered(&doc), &expected);
    check_seeks(&doc, 48_000, &expected);
    check_pcm(&playback(&doc, 20, 48_000), &expected[2 * 32_032..]);
}

#[test]
fn a_gap_across_a_repair_edge_keeps_every_stereo_pair_in_place() {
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
    let read = read_positioned_stereo(file.path(), None, 0..26_000, &cancel).unwrap();
    check_pcm(&read.samples, &dry);
    assert_eq!(decoded_audio_frames(file.path(), &cancel).unwrap(), 25_440);
    check_pcm(&delivered(&doc), &dry);
    for frames in [4001..10_321, 10_321..19_003, 9177..11_352] {
        let repair = correction(frames);
        let expected = reference(&dry, &repair);
        set(&mut doc, 1, repair);
        check_pcm(&delivered(&doc), &expected);
        check_seeks(&doc, 48_000, &expected);
        let mut review =
            AudioMixer::for_range(&doc, TimeCode(6)..TimeCode(8), 48_000, 2, None).unwrap();
        check_pcm(
            &review.render_remaining().unwrap(),
            &expected[2 * 9609..2 * 12_812],
        );
    }
}

#[test]
fn counted_resampler_tail_survives_the_last_seek_and_a_repair() {
    crate::initialize_ffmpeg().unwrap();
    let mut pairs = vec![0.; 2 * 44_100];
    pairs[2 * 44_090] = 0.75;
    pairs[2 * 44_099 + 1] = -0.75;
    let file = GeneratedMedia::from_bytes("mix-tail", "wav", &wav_f32(&pairs, 44_100, 2));
    let cancel = ExportCancellation::default();
    let length = decoded_audio_frames(file.path(), &cancel).unwrap();
    assert_eq!(length, 48_000);
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(25);
    put_recording(&mut doc, 0, 0..length, length);
    let dry = delivered(&doc);
    assert!(dry[2 * 47_989] > 0.5);
    assert!(dry[2 * 47_999 + 1] < -0.5);
    let repair = correction(42_019..47_991);
    let wet = reference(&dry, &repair);
    set(&mut doc, 1, repair);
    check_pcm(&delivered(&doc), &wet);
    check_pcm(&playback(&doc, 29, 48_000), &wet[2 * 46_446..]);
}

#[test]
fn a_late_aac_transition_does_not_replay_an_untrimmed_clip() {
    use packet_index::tests::{Point, hooked};
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "late-repair",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.1*sin(2*PI*3000*t)|0.2*sin(2*PI*(400*t+t*t)):s=48000:d=32",
            "-c:a",
            "aac",
        ],
        "m4a",
    );
    let cancel = ExportCancellation::default();
    let length = decoded_audio_frames(file.path(), &cancel).unwrap();
    let mut doc = fixture(file.path(), true);
    doc.audio_mix.buses[0].effects.clear();
    doc.fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].duration = TimeCode(801);
    put_recording(&mut doc, 0, 0..length, length);
    let start = 760 * 1920;
    let repair = correction(start - 8003..start + 3001);
    let dry = read_positioned_stereo(file.path(), None, start - 12_000..length, &cancel).unwrap();
    let expected = SpectralRepair {
        frames: repair.frames.clone(),
        band_hz: repair.band_hz.clone(),
        attenuation_tenth_db: repair.attenuation_tenth_db,
    }
    .apply(
        StereoExcerpt {
            source_frames: length,
            start: start - 12_000,
            samples: &dry.samples,
        },
        start..length,
    )
    .unwrap();
    set(&mut doc, 1, repair);
    let packets = Arc::new(AtomicU32::new(0));
    let count = packets.clone();
    let heard = hooked(
        move |point| {
            if point == Point::Packet {
                count.fetch_add(1, Ordering::Relaxed);
            }
        },
        || playback(&doc, 760, 48_000),
    );
    let reads = packets.load(Ordering::Relaxed);
    assert!(
        reads < 250,
        "{reads} packets for 1.6 seconds after the block restart"
    );
    check_pcm(&heard, &expected);
    check_pcm(&playback(&doc, 761, 48_000), &expected[2 * 1920..]);
}
