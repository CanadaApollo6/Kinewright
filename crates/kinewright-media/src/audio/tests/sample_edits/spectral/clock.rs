use super::*;

#[test]
fn count_and_dry_playback_include_the_delay_to_picture() {
    use packet_index::tests::{Point, hooked};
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
    let repair = correction(4001..20_003);
    let expected = reference(&dry, &repair);
    set(&mut doc, 1, repair);
    let opens = Arc::new(AtomicU32::new(0));
    let counter = opens.clone();
    let mixed = hooked(
        move |point| {
            if point == Point::Opened {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        },
        || delivered(&doc),
    );
    assert_eq!(opens.load(Ordering::Relaxed), 1);
    check_pcm(&mixed, &expected);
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
    let pcm = (0_i16..24_000)
        .flat_map(|n| [f32::from(n + 1) / 32768., f32::from(n - 24_000) / 32768.])
        .collect::<Vec<_>>();
    // This file has 1 ms timestamp ticks. Small deviations don't insert silence.
    for (jump_ms, silence) in [(10, 0), (21, 0), (22, 1056), (30, 1440)] {
        let file = GeneratedMedia::ffmpeg(
            "numbered-gap",
            &[
                "-i",
                source.path().to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:a",
                &format!(r"setts=ts=TS+gte(TS\,200)*{jump_ms}"),
            ],
            "mkv",
        );
        let mut dry = pcm.clone();
        dry.splice(2 * 9600..2 * 9600, std::iter::repeat_n(0., 2 * silence));
        let count = 24_000 + u64::try_from(silence).unwrap();
        let mut doc = fixture(file.path(), false);
        doc.media_pool[0].duration = TimeCode(14);
        put_recording(&mut doc, 0, 0..count, count);
        let cancel = ExportCancellation::default();
        assert_eq!(
            decoded_audio_frames(file.path(), &cancel).unwrap(),
            count,
            "{jump_ms} ms"
        );
        check_pcm(&delivered(&doc), &dry);
        check_seeks(&doc, 48_000, &dry);

        let read = read_positioned_stereo(file.path(), None, 0..26_000, &cancel).unwrap();
        check_pcm(&read.samples, &dry);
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
        start - 9600..length,
    )
    .unwrap();
    check_pcm(&playback(&doc, 755, 48_000), &dry.samples[2 * 2400..]);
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
    eprintln!("late AAC transition read {reads} packets");
    assert!(
        reads < 250,
        "{reads} packets for 1.6 seconds after the block restart"
    );
    check_pcm(&playback(&doc, 755, 48_000), &expected);
    check_pcm(&heard, &expected[2 * 9600..]);
    check_pcm(&playback(&doc, 761, 48_000), &expected[2 * 11_520..]);
}

#[test]
fn simultaneous_dry_and_wet_tracks_keep_distinct_stereo_cursors() {
    let (_file, mut doc) = recording(48_000);
    let dry = delivered(&doc);
    let repair = correction(8017..16_033);
    let mut expected = reference(&dry, &repair);
    set(&mut doc, 1, repair);
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: vec![],
    });
    Operation::AddSampleAudio {
        track: TrackId(2),
        asset: AssetId(1),
        at: 3181,
        source: 100..20_100,
        decoded_frames: 24_000,
    }
    .apply(&mut doc)
    .unwrap();
    for (sample, other) in expected[2 * 3181..]
        .iter_mut()
        .zip(&dry[2 * 100..2 * 20_100])
    {
        *sample += other;
    }
    check_pcm(&delivered(&doc), &expected);
    check_seeks(&doc, 48_000, &expected);
}

#[test]
fn wide_devices_keep_the_repaired_stereo_pair_and_silent_extra_channels() {
    let (_file, mut doc) = recording(48_000);
    set(&mut doc, 1, correction(4001..20_003));
    for rate in [8000, 44_100, 48_000, 96_000, 192_000] {
        let stereo = playback(&doc, 0, rate);
        let wide = AudioMixer::open(&doc, TimeCode::ZERO, rate, 16, None)
            .unwrap()
            .render_remaining()
            .unwrap();
        assert_eq!(wide.len(), stereo.len() * 8);
        for (pair, channels) in stereo
            .as_chunks::<2>()
            .0
            .iter()
            .zip(wide.as_chunks::<16>().0)
        {
            check_pcm(&channels[..2], pair);
            assert!(channels[2..].iter().all(|&v| v == 0.0));
        }
    }
}

#[test]
fn counting_and_dry_export_honor_cancellation_during_a_packet_read() {
    use packet_index::tests::{Point, hooked};
    let (file, doc) = recording(44_100);
    let stop_at_packet = |cancel: ExportCancellation| {
        move |point| {
            if point == Point::Packet {
                cancel.cancel();
            }
        }
    };
    let cancel = ExportCancellation::default();
    let counted = hooked(stop_at_packet(cancel.clone()), || {
        decoded_audio_frames(file.path(), &cancel)
    });
    assert_eq!(counted, Err(MediaError::Cancelled));

    let settings = parity_settings(doc.fps);
    let delivered = hooked(stop_at_packet(settings.cancellation.clone()), || {
        crate::export::mix_audio(&doc, &settings)
    });
    assert_eq!(delivered, Err(MediaError::Cancelled));
}

#[test]
fn projection_phase_repeats_even_when_the_filter_cycle_is_a_second() {
    let (_file, mut doc) = recording(48_000);
    set(&mut doc, 1, correction(4001..20_003));
    for rate in [8003, 47_999, 383_999] {
        let wet = playback(&doc, 0, rate);
        check_tones(&wet, rate);
        check_seeks(&doc, rate, &wet);
        let mut split = doc.clone();
        edit(&mut split, 1, AudioEdit::Split { at: 11_127 });
        check_seeks(&split, rate, &wet);
    }
}

fn long_recording(title: &str) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        title,
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25*sin(2*PI*3000*t)|0.25*sin(2*PI*(400*t+t*t)):s=48000:n=960:d=64",
            "-c:a",
            "pcm_s16le",
            "-metadata",
            &format!("title={title}"),
            "-cluster_time_limit",
            "100",
        ],
        "mkv",
    );
    let mut doc = fixture(file.path(), false);
    doc.fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].duration = TimeCode(64 * 25);
    put_recording(&mut doc, 0, 0..64 * 48_000, 64 * 48_000);
    (file, doc)
}

fn live_chunk(doc: &Document, frame: i64) -> Result<Vec<f32>, MediaError> {
    AudioMixer::open(doc, TimeCode(frame), 48_000, 2, None)?
        .next_chunk()
        .map(Option::unwrap)
}

fn check_cold_start(title: &str, repaired_shot: bool) {
    use packet_index::tests::{Point, hooked, named, scans};
    let (file, mut doc) = long_recording(title);
    let name = named(file.path(), None).for_edits();
    assert!(matches!(INDEXES.find(&name), Found::Missing));
    let repair = correction(0..12_000);
    if repaired_shot {
        set(&mut doc, 1, repair.clone());
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Repair".into(),
            clips: vec![ClipId(1)],
        }
        .apply(&mut doc)
        .unwrap();
    }
    let start = || {
        let packets = Arc::new(AtomicU32::new(0));
        let count = packets.clone();
        let heard = hooked(
            move |point| {
                if point == Point::Packet {
                    count.fetch_add(1, Ordering::Relaxed);
                }
            },
            || live_chunk(&doc, 0),
        )
        .unwrap();
        let reads = packets.load(Ordering::Relaxed);
        eprintln!("{title} first chunk read {reads} packets on the playback thread");
        assert!(reads < 32, "{reads} reads before first sound");
        assert_eq!(heard.len(), 2 * MIX_CHUNK_SAMPLE_FRAMES);
        heard
    };
    let heard = start();
    packet_index::wait_for_background_count(&name);
    check_pcm(&start(), &heard);
    assert_eq!(scans(file.path()), 1);
    let dry = read_positioned_stereo(file.path(), None, 0..16_000, &ExportCancellation::default())
        .unwrap()
        .samples;
    let expected = if repaired_shot {
        reference(&dry, &repair)
    } else {
        dry
    };
    check_pcm(&heard, &expected[..heard.len()]);
}

#[test]
fn cold_dry_playback_starts_before_a_whole_file_scan() {
    check_cold_start("cold-dry", false);
}

#[test]
fn cold_repaired_shot_starts_before_a_whole_file_scan() {
    check_cold_start("cold-repaired-shot", true);
}

#[test]
fn pending_edit_index_allows_sequential_play_but_never_an_approximate_seek() {
    use packet_index::tests::{Point, hooked, named};
    let (file, mut doc) = long_recording("busy-edit");
    let name = named(file.path(), None).for_edits();
    let counting = INDEXES.claim(&name).unwrap();
    let mut waited = false;
    let (first, late) = hooked(
        move |point| {
            if point == Point::Wait {
                assert!(!waited, "playback kept waiting for the count");
                waited = true;
            }
        },
        || {
            set(&mut doc, 1, correction(0..12_000));
            (live_chunk(&doc, 0), live_chunk(&doc, 31 * 25))
        },
    );
    drop(counting);
    assert_eq!(late, Err(positioned::uncertain()));
    check_pcm(&first.unwrap(), &live_chunk(&doc, 0).unwrap());
    packet_index::wait_for_background_count(&name);
    let expected = read_positioned_stereo(
        file.path(),
        None,
        31 * 48_000..31 * 48_000 + 1024,
        &ExportCancellation::default(),
    )
    .unwrap();
    check_pcm(&live_chunk(&doc, 31 * 25).unwrap(), &expected.samples);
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
    let positioned = read_positioned_stereo(file.path(), None, 0..24_000, &cancel).unwrap();
    assert_eq!(positioned.source_frames, Some(measured));
    check_pcm(&positioned.samples, expected);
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
    let repair = correction(0..14_400);
    set(&mut doc, 1, repair.clone());
    check(&doc, &reference(expected, &repair));

    let mut stale = fixture(file.path(), false);
    stale.media_pool[0].duration = TimeCode(25);
    put_recording(&mut stale, 0, 0..24_000, 24_000);
    assert_eq!(
        crate::export::mix_audio(&stale, &parity_settings(stale.fps)),
        Err(short_recording())
    );
    assert_eq!(
        AudioMixer::open(&stale, TimeCode::ZERO, 48_000, 2, None)
            .unwrap()
            .render_remaining(),
        Err(short_recording())
    );
}

#[test]
fn cancellation_during_a_live_seek_wins_over_a_missing_index() {
    use packet_index::tests::{Point, hooked, named};
    let (file, doc) = long_recording("cancel-live-seek");
    let name = named(file.path(), None).for_edits();
    let _counting = INDEXES.claim(&name).unwrap();
    let cancel = kinewright_core::AgentCancel::default();
    let stop = cancel.clone();
    let result = hooked(
        move |point| {
            if point == Point::Wait {
                stop.cancel();
            }
        },
        || cancel.scope(|| live_chunk(&doc, 31 * 25)),
    );
    assert_eq!(result, Err(MediaError::Cancelled));
}

#[test]
fn export_rejects_the_first_disputed_pair_even_before_the_conflicting_packet() {
    crate::initialize_ffmpeg().unwrap();
    let clean = GeneratedMedia::ffmpeg(
        "overlap-source",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=4800:d=1",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let file = GeneratedMedia::ffmpeg(
        "overlap-export",
        &[
            "-i",
            clean.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            r"setts=ts=TS-90*gte(TS\,500)",
        ],
        "mkv",
    );
    let boundary = 410 * 48;
    let clip = |source| {
        let mut doc = fixture(file.path(), false);
        doc.media_pool[0].duration = TimeCode(25);
        put_recording(&mut doc, 0, source, 48_000);
        doc
    };
    let name = packet_index::tests::named(file.path(), None).for_edits();
    assert!(matches!(INDEXES.find(&name), Found::Missing));
    let counting = INDEXES.claim(&name).unwrap();
    let disputed = clip(boundary..boundary + 1);
    let safe = clip(boundary - 1..boundary);
    check_pcm(&live_chunk(&safe, 0).unwrap(), &[0.25, -0.25]);
    let dry = live_chunk(&disputed, 0);
    let mut wet = disputed.clone();
    set(&mut wet, 1, correction(boundary..boundary + 1));
    let repaired = live_chunk(&wet, 0);
    let mut guarded = safe.clone();
    set(&mut guarded, 1, correction(boundary - 1..boundary));
    let guard = live_chunk(&guarded, 0);
    drop(counting);
    assert_eq!(
        [dry, repaired, guard],
        std::array::from_fn(|_| Err(positioned::uncertain()))
    );

    let reject = |doc: &Document| {
        assert_eq!(
            crate::export::mix_audio(doc, &parity_settings(doc.fps)),
            Err(positioned::uncertain())
        );
        assert_eq!(live_chunk(doc, 0), Err(positioned::uncertain()));
    };
    reject(&disputed);
    reject(&wet);
    check_pcm(&delivered(&safe), &[0.25, -0.25]);
    reject(&guarded);
}

#[test]
fn a_cold_stream_checks_the_next_stamp_before_releasing_a_late_pair() {
    use packet_index::tests::{Point, hooked, named};
    crate::initialize_ffmpeg().unwrap();
    let clean = GeneratedMedia::ffmpeg(
        "late-overlap-source",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=4800:d=6",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let shifted = |shift| {
        GeneratedMedia::ffmpeg(
            "late-overlap",
            &[
                "-i",
                clean.path().to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:a",
                &format!(r"setts=ts=TS+({shift})*gte(TS\,5000)"),
            ],
            "mkv",
        )
    };
    let overlap = shifted(-90);
    let gap = shifted(90);
    let play = |file: &GeneratedMedia, end, repair| {
        let name = named(file.path(), None).for_edits();
        assert!(matches!(INDEXES.find(&name), Found::Missing));
        let _counting = INDEXES.claim(&name).unwrap();
        let mut doc = fixture(file.path(), false);
        doc.media_pool[0].duration = TimeCode(160);
        put_recording(&mut doc, 0, 0..end, 6 * 48_000);
        if repair {
            set(&mut doc, 1, correction(end - 1..end));
        }
        hooked(
            |point| assert_ne!(point, Point::Wait),
            || AudioMixer::open(&doc, TimeCode::ZERO, 48_000, 2, None)?.render_remaining(),
        )
    };
    let boundary = 4910 * 48;
    let pcm = [0.25, -0.25].repeat(5 * 48_000);
    check_pcm(&play(&clean, 5 * 48_000, false).unwrap(), &pcm);
    let mut gapped = pcm.clone();
    gapped.resize(gapped.len() + 2 * 4320, 0.);
    gapped.extend([0.25, -0.25]);
    check_pcm(&play(&gap, 5090 * 48 + 1, false).unwrap(), &gapped);
    check_pcm(
        &play(&overlap, boundary, false).unwrap(),
        &pcm[..2 * 4910 * 48],
    );
    for (end, repair) in [(boundary + 1, false), (boundary, true)] {
        assert_eq!(
            play(&overlap, end, repair).err(),
            Some(positioned::uncertain()),
            "end={end} repair={repair}"
        );
    }
}

#[test]
fn a_cold_clock_checks_past_jitter_and_reuses_the_accepted_pairs() {
    use packet_index::tests::{Point, hooked, named};
    crate::initialize_ffmpeg().unwrap();
    let clean = GeneratedMedia::ffmpeg(
        "cold-jitter",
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
    let shifted = |stamps| {
        GeneratedMedia::ffmpeg(
            "jitter-shift",
            &[
                "-i",
                clean.path().to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:a",
                stamps,
            ],
            "mkv",
        )
    };
    let drift = shifted(r"setts=ts=TS-19*gte(TS\,200)");
    let overlap = shifted(r"setts=ts=TS-10*gte(TS\,200)-19*gte(TS\,220)");
    let boundary = 191 * 48;
    let pcm = (0_i16..24_000)
        .flat_map(|n| [f32::from(n + 1) / 32768., f32::from(n - 24_000) / 32768.])
        .collect::<Vec<_>>();
    let play = |file: &GeneratedMedia, end| {
        let name = named(file.path(), None).for_edits();
        assert!(matches!(INDEXES.find(&name), Found::Missing));
        let _counting = INDEXES.claim(&name).unwrap();
        let mut doc = fixture(file.path(), false);
        doc.media_pool[0].duration = TimeCode(13);
        put_recording(&mut doc, 0, 0..end, 24_000);
        let mut mixer = AudioMixer::open(&doc, TimeCode::ZERO, 48_000, 2, None)?;
        mixer.render_remaining()
    };
    check_pcm(&play(&drift, 24_000).unwrap(), &pcm);
    check_pcm(&play(&overlap, boundary).unwrap(), &pcm[..2 * 191 * 48]);
    assert_eq!(
        play(&overlap, boundary + 1).err(),
        Some(positioned::uncertain())
    );

    let cancel = kinewright_core::AgentCancel::default();
    let stop = cancel.clone();
    let mut packets = 0;
    let result = hooked(
        move |point| {
            if point == Point::Packet {
                packets += 1;
                // The 220 ms packet is the first stamp beyond 191 ms.
                if packets == 12 {
                    stop.cancel();
                }
            }
        },
        || cancel.scope(|| play(&drift, boundary)),
    );
    assert_eq!(result, Err(MediaError::Cancelled));
    check_pcm(&play(&drift, boundary).unwrap(), &pcm[..2 * 191 * 48]);
}

#[test]
fn a_stalled_timestamp_cannot_turn_a_cold_pair_into_a_whole_file_read() {
    use packet_index::tests::{Point, hooked, named};
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "stalled-packet-clock",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=1:d=0.25",
            "-c:a",
            "pcm_s16le",
            "-bsf:a",
            "setts=ts=0",
        ],
        "mkv",
    );
    let name = named(file.path(), None).for_edits();
    assert!(matches!(INDEXES.find(&name), Found::Missing));
    let _counting = INDEXES.claim(&name).unwrap();
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(7);
    put_recording(&mut doc, 0, 0..1, 12_000);
    let mut packets = 0;
    let result = hooked(
        move |point| {
            if point == Point::Packet {
                packets += 1;
                assert!(packets < 12_000, "read the whole stalled recording");
            }
        },
        || live_chunk(&doc, 0),
    );
    assert_eq!(result, Err(positioned::uncertain()));
}

#[test]
fn a_certified_cut_can_use_the_count_that_finished_after_play_started() {
    use crate::owned_io::{ManifestFonts, PlaybackInputs};
    use packet_index::tests::{Point, exact, hooked, named};
    let (file, mut doc) = long_recording("certified-cut");
    let late = 31 * 48_000;
    edit(&mut doc, 1, AudioEdit::Trim { source: 0..1024 });
    put_recording(&mut doc, 1024, late..late + 1024, 64 * 48_000);
    doc.media_pool[0].source_fingerprint = crate::decode::probe_path(file.path(), AssetId(1))
        .unwrap()
        .source_fingerprint;
    let source = interruption_tests::Lease::default().source(file.path());
    let inputs = PlaybackInputs::admit(
        Arc::new(doc.clone()),
        BTreeMap::from([(AssetId(1), source.clone())]),
        Arc::new(crate::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let name = named(file.path(), Some(&source)).for_edits();
    let counting = INDEXES.claim(&name).unwrap();
    let mut mixer =
        AudioMixer::open_with_inputs(&doc, TimeCode::ZERO, 48_000, 2, None, Some(&inputs)).unwrap();
    let first = hooked(
        |point| assert_ne!(point, Point::Wait),
        || mixer.next_chunk().unwrap().unwrap(),
    );
    drop(counting);
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    exact(file.path(), &name, &options).unwrap();
    let second = mixer.next_chunk().unwrap().unwrap();
    for (start, heard) in [(0, first), (late, second)] {
        let expected = read_positioned_stereo(
            file.path(),
            Some(&source),
            start..start + 1024,
            &ExportCancellation::default(),
        )
        .unwrap();
        check_pcm(&heard, &expected.samples);
    }
}

#[test]
fn a_video_only_tail_cannot_hold_up_the_first_pair() {
    use packet_index::tests::{Point, hooked, named};
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "video-only-tail",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=30:d=300",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=0.02",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "1",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let name = named(file.path(), None).for_edits();
    assert!(matches!(INDEXES.find(&name), Found::Missing));
    let counting = INDEXES.claim(&name).unwrap();
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(7500);
    put_recording(&mut doc, 0, 0..1, 960);
    let packets = Arc::new(AtomicU32::new(0));
    let count = packets.clone();
    let first = hooked(
        move |point| {
            if point == Point::Packet {
                count.fetch_add(1, Ordering::Relaxed);
            }
        },
        || live_chunk(&doc, 0),
    );
    let reads = packets.load(Ordering::Relaxed);
    eprintln!("first pair before a video-only tail took {reads} foreground packet reads");
    assert!(reads < 512, "read {reads} packets before first sound");
    assert_eq!(first, Err(positioned::uncertain()));

    let mut wet = doc.clone();
    set(&mut wet, 1, correction(0..960));
    let cancel = kinewright_core::AgentCancel::default();
    let stop = cancel.clone();
    let cancelled = hooked(
        move |point| {
            if point == Point::Wait {
                stop.cancel();
            }
        },
        || cancel.scope(|| live_chunk(&wet, 0)),
    );
    assert_eq!(cancelled, Err(MediaError::Cancelled));

    let mut counting = Some(counting);
    let path = file.path().to_owned();
    let recovered = hooked(
        move |point| {
            if point == Point::Wait {
                drop(counting.take().unwrap());
                INDEXES.start_live(&path, &name, None);
                packet_index::wait_for_background_count(&name);
            }
        },
        || live_chunk(&doc, 0),
    );
    check_pcm(&recovered.unwrap(), &[0.25, -0.25]);
    assert_eq!(packet_index::tests::scans(file.path()), 1);
    edit(&mut doc, 1, AudioEdit::Slip { source_start: 959 });
    check_pcm(&live_chunk(&doc, 0).unwrap(), &[0.25, -0.25]);
    check_pcm(&delivered(&doc), &[0.25, -0.25]);
    let cancel = ExportCancellation::default();
    let end = read_positioned_stereo(file.path(), None, 959..961, &cancel).unwrap();
    assert_eq!(end.source_frames, Some(960));
    check_pcm(&end.samples, &[0.25, -0.25]);
}

#[test]
fn interleaved_picture_keeps_every_pair_through_the_final_edit() {
    use packet_index::tests::{Point, hooked, named};
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "interleaved-picture",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=120:d=5",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=4800:d=5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let name = named(file.path(), None).for_edits();
    let counting = INDEXES.claim(&name).unwrap();
    let mut doc = fixture(file.path(), false);
    doc.media_pool[0].duration = TimeCode(125);
    put_recording(&mut doc, 0, 0..240_000, 240_000);
    let dry = [0.25, -0.25].repeat(240_000);
    let repair = correction(238_000..240_000);
    let wet = reference(&dry, &repair);
    let play = |doc: &Document| {
        hooked(
            |point| assert_ne!(point, Point::Wait),
            || playback(doc, 0, 48_000),
        )
    };
    check_pcm(&play(&doc), &dry);
    set(&mut doc, 1, repair);
    check_pcm(&play(&doc), &wet);
    drop(counting);
    check_pcm(&delivered(&doc), &wet);
}

fn large_pictures(size: &str, audio: &str, timestamps: &str, order: [&str; 2]) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "large-interleaved-picture",
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=black:s={size}:r=120:d=0.2"),
            "-f",
            "lavfi",
            "-i",
            audio,
            "-map",
            order[0],
            "-map",
            order[1],
            "-c:v",
            "rawvideo",
            "-bsf:v",
            timestamps,
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    )
}

#[test]
fn large_interleaved_pictures_keep_the_cold_cut_playing() {
    check_interleaved("1152x640");
}

#[test]
fn full_hd_pictures_keep_the_cold_cut_playing() {
    check_interleaved("1920x1080");
}

fn check_interleaved(size: &str) {
    use packet_index::tests::{Point, hooked, named};
    for order in [["0:v", "1:a"], ["1:a", "0:v"]] {
        let file = large_pictures(
            size,
            "aevalsrc=(n+1)/32768|-(9600-n)/32768:s=48000:n=4800:d=0.2",
            "setts=ts=TS",
            order,
        );
        let name = named(file.path(), None).for_edits();
        assert!(matches!(INDEXES.find(&name), Found::Missing));
        let counting = INDEXES.claim(&name).unwrap();
        let mut doc = fixture(file.path(), false);
        put_recording(&mut doc, 0, 0..9600, 9600);
        let dry = (0_i16..9600)
            .flat_map(|n| [f32::from(n + 1) / 32768., f32::from(n - 9600) / 32768.])
            .collect::<Vec<_>>();
        let mut cut = doc.clone();
        edit(&mut cut, 1, AudioEdit::Trim { source: 0..1 });
        let cancel = kinewright_core::AgentCancel::default();
        let stop = cancel.clone();
        let mut reads = 0;
        let cancelled = hooked(
            move |point| {
                if point == Point::Packet {
                    reads += 1;
                    if reads == 12 {
                        stop.cancel();
                    }
                }
            },
            || cancel.scope(|| live_chunk(&cut, 0)),
        );
        assert_eq!(cancelled, Err(MediaError::Cancelled));
        check_pcm(&live_chunk(&cut, 0).unwrap(), &dry[..2]);
        let first = live_chunk(&doc, 0).unwrap();
        check_pcm(&first, &dry[..2 * MIX_CHUNK_SAMPLE_FRAMES]);
        let repair = correction(7600..9600);
        let wet = reference(&dry, &repair);
        hooked(
            |point| assert_ne!(point, Point::Wait),
            || {
                check_pcm(&playback(&doc, 0, 48_000), &dry);
                set(&mut doc, 1, repair);
                check_pcm(&playback(&doc, 0, 48_000), &wet);
            },
        );
        drop(counting);
        check_pcm(&delivered(&doc), &wet);
    }
}

#[test]
fn stalled_picture_and_video_tails_bound_the_cold_read() {
    use packet_index::tests::{Point, hooked, named};
    for (audio, timestamps, frames, max_reads) in [
        (
            "aevalsrc=0.25|-0.25:s=48000:n=4800:d=0.1",
            r"setts=ts=min(TS\,1)",
            4800,
            10,
        ),
        (
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=0.02",
            "setts=ts=TS",
            960,
            10,
        ),
        (
            "aevalsrc=0.25|-0.25:s=48000:n=9600:d=0.2",
            "setts=ts=TS",
            9600,
            18,
        ),
    ] {
        let file = large_pictures("1152x640", audio, timestamps, ["0:v", "1:a"]);
        let name = named(file.path(), None).for_edits();
        let _counting = INDEXES.claim(&name).unwrap();
        let mut doc = fixture(file.path(), false);
        put_recording(&mut doc, 0, 0..1, frames);
        let mut reads = 0;
        let first = hooked(
            move |point| {
                if point == Point::Packet {
                    reads += 1;
                    assert!(
                        reads <= max_reads,
                        "scanned too many large pictures for {audio}"
                    );
                }
            },
            || live_chunk(&doc, 0),
        );
        assert_eq!(first, Err(positioned::uncertain()));
    }
}

fn numbered_movie() -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "selected-picture",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=30:d=32",
            "-itsoffset",
            "0.2",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=32x32:r=30:d=32",
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=(mod(n\,239)+1)/512|-(mod(n\,241)+1)/512:s=48000:n=960:d=32",
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "30",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    )
}

#[test]
fn certified_matroska_positions_pairs_on_the_selected_picture_even_after_a_seek() {
    let file = numbered_movie();
    let path = file.path();
    let source = interruption_tests::Lease::default().source(path);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let cancel = ExportCancellation::default();
    let pairs = |start| {
        (start..start + 1024)
            .flat_map(|n: u64| {
                let level = |period: u64| f32::from(u8::try_from(n % period + 1).unwrap()) / 512.;
                [level(239), -level(241)]
            })
            .collect::<Vec<_>>()
    };
    for (video, skip) in [(Some(1), 9_600), (Some(0), 0), (None, 0)] {
        let selected = source
            .clone()
            .with_selected_streams(video, Some(2))
            .unwrap();
        let bound = Some(&selected);
        let frame_clip =
            decode_audio_samples_with_source(path, 0..1024, true, 48_000, 2, &cancel, bound)
                .unwrap();
        check_pcm(&frame_clip, &pairs(0));
        for start in [0, 31 * 48_000 + 17] {
            let read = read_positioned_stereo(path, bound, start..start + 1024, &cancel).unwrap();
            check_pcm(&read.samples, &pairs(start + skip));
        }
    }
}

#[test]
fn certified_matroska_keeps_admission_stamps_and_places_analysis_on_picture() {
    let file = numbered_movie();
    let source = interruption_tests::Lease::default()
        .source(file.path())
        .with_selected_streams(Some(1), Some(2))
        .unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let cancel = ExportCancellation::default();
    let probe = source.probe(cancel.shared_signal()).unwrap();
    let mut decoder =
        AudioDecoder::open_cancellable(file.path(), 16_000, 1, 0..16_000, Some(&source), &cancel)
            .unwrap();
    let mut clock = analysis_clock::AnalysisClock::new(&decoder, Some(&source));
    let mut fed = 0;
    while let Some(chunk) = clock.next_chunk(&mut decoder, None).unwrap() {
        fed += chunk.len() as u64;
    }
    let timing = clock.finish(fed).unwrap();
    assert_eq!(
        timing.video,
        Some((1, (1, 1000), probe.streams[1].timestamp_origin))
    );
    assert_eq!(
        timing.audio,
        (2, (1, 1000), probe.streams[2].timestamp_origin)
    );
    assert_eq!(timing.project(0..9_600, 0..48_000), None);
    assert_eq!(timing.project(9_600..9_601, 0..48_000), Some(0..1));
}

fn picture_preroll(size: &str, seconds: u32, rate: u32, samples: u32) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "picture-preroll",
        &[
            "-itsoffset",
            &seconds.to_string(),
            "-f",
            "lavfi",
            "-i",
            &format!("color=black:s={size}:r=30:d=0.5"),
            "-f",
            "lavfi",
            "-i",
            &format!("aevalsrc=0.25|-0.25:s={rate}:n={samples}:d={seconds}.5"),
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-bf",
            "2",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    )
}

#[test]
fn certified_matroska_refuses_to_guess_when_the_picture_is_out_of_reach() {
    // One second of audio fits as 50 packets, but not as 1,000. A long
    // lead in large packets reaches the byte limit first.
    for (seconds, samples, limit) in [
        (1, 960, None),
        (1, 48, Some("packet")),
        (46, 9_600, Some("read")),
    ] {
        let file = picture_preroll("32x32", seconds, 48_000, samples);
        let path = file.path();
        let pinned = interruption_tests::Lease::default()
            .source(path)
            .with_selected_streams(Some(0), Some(1))
            .unwrap();
        let _deny = crate::locator::DenyLocatorOpens::enter();
        let cancel = ExportCancellation::default();
        let count = count_audio_frames(path, Some(&pinned), &cancel);
        if let Some(limit) = limit {
            assert_eq!(
                count,
                Err(MediaError::Backend(format!(
                    "certified decoder: first picture exceeds {limit} limit"
                )))
            );
        } else {
            assert_eq!(count.unwrap(), 24_000);
        }
        let clip =
            decode_audio_samples_with_source(path, 0..1, true, 48_000, 2, &cancel, Some(&pinned))
                .unwrap();
        check_pcm(&clip, &[0.25, -0.25]);
    }
}

fn check_hd_preroll(audio_first: bool) {
    use crate::decode::VideoDecoder;
    use std::sync::atomic::AtomicU64;

    struct Charge(Arc<AtomicU64>, u64);
    impl Drop for Charge {
        fn drop(&mut self) {
            self.0.fetch_sub(self.1, Ordering::AcqRel);
        }
    }

    // The probe sees enough of the first H.264 packet to identify its
    // pixel format, but too few packets to place it on the timeline.
    let file = picture_preroll("1920x1080", 1, 8000, 160);
    let path = file.path();
    let live = Arc::new(AtomicU64::new(0));
    let used = live.clone();
    let source = packet_index::tests::certify(
        path,
        Arc::new(move |bytes| {
            let charge = Charge(used.clone(), bytes);
            let total = used.fetch_add(bytes, Ordering::AcqRel) + bytes;
            if total > 4 << 30 {
                return Err(format!("{total} bytes exceed 4 GiB"));
            }
            Ok(Arc::new(charge))
        }),
    )
    .with_selected_streams(Some(0), Some(1))
    .unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let cancel = ExportCancellation::default();
    let probe = source.probe(cancel.shared_signal()).unwrap();
    let Operation::SetAssetColorDescription {
        color_description, ..
    } = kinewright_core::assume_rec709_operation(AssetId(1), &probe.color_description)
    else {
        unreachable!()
    };
    let mut audio = positioned::Stream::default();
    let options = ReadOptions {
        source: Some(&source),
        ..ReadOptions::default()
    };
    let mut read_pair = |start| {
        let mut pair = [0.; 2];
        audio
            .read(path, &options, start..start + 1, 24_000, &mut pair)
            .unwrap();
        assert!(pair[0] > 0.24 && pair[1] < -0.24, "{pair:?}");
    };
    if audio_first {
        read_pair(0);
    }
    let video = VideoDecoder::open_certified(
        path,
        probe.fps,
        None,
        &color_description,
        None,
        &source,
        None,
    )
    .unwrap();
    if audio_first {
        read_pair(1);
    } else {
        assert_eq!(
            count_audio_frames(path, Some(&source), &cancel).unwrap(),
            24_000
        );
    }
    drop((video, audio));
    assert_eq!(live.load(Ordering::Acquire), 0);
}

#[test]
fn certified_matroska_counts_early_audio_with_hd_picture_open() {
    check_hd_preroll(false);
}

#[test]
fn certified_matroska_opens_hd_picture_with_early_audio_playing() {
    check_hd_preroll(true);
}

#[test]
fn certified_matroska_rechecks_permission_and_cancellation_for_a_known_picture() {
    let file = picture_preroll("32x32", 1, 48_000, 960);
    let lease = interruption_tests::Lease::default();
    let source = lease
        .source(file.path())
        .with_selected_streams(Some(0), Some(1))
        .unwrap();
    let cancel = ExportCancellation::default();
    let input = crate::owned_io::DecodeInput::open(&source, cancel.shared_signal()).unwrap();
    let video = input.stream(0).unwrap();
    let start = || input.picture_start(&video, Some(&source));
    for _ in 0..2 {
        lease.go_away(0, 1);
        assert_eq!(start(), Err(MediaError::MediaReadTemporarilyUnavailable));
        assert!(lease.was_missed());
        assert_eq!(start(), Ok(1000));
    }
    let audio_only = source.only_audio(1).unwrap();
    assert!(input.picture_start(&video, Some(&audio_only)).is_err());
    let agent = kinewright_core::AgentCancel::default();
    agent.cancel();
    assert_eq!(agent.scope(start), Err(MediaError::Cancelled));
    cancel.cancel();
    assert_eq!(start(), Err(MediaError::Cancelled));
}
