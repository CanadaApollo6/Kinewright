use super::*;

fn eq() -> Effect {
    audio_effect(2, "audio_eq", &[("low_gain_tenth_db", -240)])
}

fn check_split(rate: u32, edge: usize) {
    let (_media, doc) = mixed_bed(rate, false, 0..0);
    let dry = playback(&doc, 0, rate);
    check_pcm(&dry[2 * edge..2 * edge + 2], &[0.25, -0.125]);
    let filtered = run_chain(&chain_document(vec![eq()]), rate, 2, &dry, None);
    assert!((0.015..0.017).contains(&filtered[edge * 2]));
    assert_eq!(filtered[edge * 2 + 1], -0.5 * filtered[edge * 2]);
    for order in [0, 1] {
        let mut whole = doc.clone();
        let mut effects = limiter();
        effects.insert(order, eq());
        whole.composites[0].audio_mix.master.effects = effects;
        whole.validate().unwrap();
        check_pcm(&playback(&whole, 0, rate), &filtered);
        for (left, right) in [(-60, 0), (0, -60)] {
            let mut cut = whole.clone();
            split_shot(&mut cut, 1);
            cut.tracks[0].clips[0].audio_gain_tenth_db = left;
            cut.tracks[0].clips[1].audio_gain_tenth_db = right;
            let mut expected = filtered.clone();
            let (before, after) = expected.split_at_mut(edge * 2);
            for (samples, gain) in [(before, left), (after, right)] {
                for sample in samples {
                    *sample *= db_gain(i64::from(gain));
                }
            }
            check_seeks(&cut, rate, &expected, &[0, 1]);
        }
    }
}

#[test]
fn master_eq_and_transparent_limiter_split_at_44100() {
    check_split(44_100, 1470);
}

#[test]
fn master_eq_and_transparent_limiter_split_at_48000() {
    check_split(48_000, 1601);
}

#[test]
fn master_eq_and_transparent_limiter_split_at_96000() {
    check_split(96_000, 3202);
}

// Both recordings read the same constant stereo bed. The shorter one feeds a
// separate bus. The frame clip supplies the sidechain or digital silence.
fn tail_mix(rate: u32, duration: u32, nested: bool) -> (GeneratedMedia, Document) {
    let loud = if nested {
        0
    } else {
        usize::try_from(duration * rate / 48_000).unwrap()
    };
    let (media, mut doc) = unwrapped_bed(rate, false, 0..loud);
    doc.tracks.push(Track {
        id: TrackId(3),
        clips: vec![],
        ..doc.tracks[1].clone()
    });
    Operation::AddSampleAudio {
        track: TrackId(3),
        asset: AssetId(1),
        at: 0,
        source: 24_000..24_000 + u64::from(duration),
        decoded_frames: 48_000,
    }
    .apply(&mut doc)
    .unwrap();
    if nested {
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "One picture".into(),
            clips: vec![ClipId(3)],
        }
        .apply(&mut doc)
        .unwrap();
    }
    Operation::MakeComposite {
        composite: CompositeId(2),
        name: "Filtered recording".into(),
        clips: doc.tracks.iter().map(|t| t.clips[0].id).collect(),
    }
    .apply(&mut doc)
    .unwrap();
    let shot = doc.composites.last_mut().unwrap();
    let mut bus = part_b_bus(1, vec![shot.tracks[2].id.0], vec![eq()]);
    if nested {
        shot.audio_mix.master.effects = limiter();
    } else {
        bus.effects.push(duck());
        bus.ducking_sidechain_tracks = vec![shot.tracks[0].id];
    }
    shot.audio_mix.buses.push(bus);
    doc.validate().unwrap();
    (media, doc)
}

fn duck() -> Effect {
    audio_effect(1, "audio_ducking", &[("reduction_tenth_db", 120)])
}

fn check_tail_mix(rate: u32, edge: usize, nested: bool) {
    let duration = if nested { 1601 } else { 1599 };
    let (_media, mut doc) = tail_mix(rate, duration, nested);
    let whole = playback(&doc, 0, rate);
    let stop = usize::try_from(duration * rate / 48_000).unwrap();
    let mut input = vec![0.0; whole.len()];
    input[..2 * stop]
        .as_chunks_mut::<2>()
        .0
        .fill([0.25, -0.125]);
    let mut keys = vec![0.0; whole.len()];
    keys[..2 * stop].as_chunks_mut::<2>().0.fill([0.75, -0.375]);
    let tail = run_chain(&chain_document(vec![eq()]), rate, 2, &input, None);
    assert!(tail[2 * edge] < -0.20);
    let filtered = if nested {
        assert_eq!(edge, stop);
        tail
    } else {
        let ducked = run_chain(
            &chain_document(vec![eq(), duck()]),
            rate,
            2,
            &input,
            Some(&keys),
        );
        let gain = ducked[2 * edge] / tail[2 * edge];
        assert!((0.3..0.5).contains(&gain));
        ducked
    };
    let mut expected = vec![0.0; whole.len()];
    for (out, sample) in expected[2 * edge..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(filtered[2 * edge..].as_chunks::<2>().0)
    {
        *out = [0.25 + sample[0], -0.125 + sample[1]];
    }
    check_pcm(&whole[2 * edge..], &expected[2 * edge..]);
    let mut split = doc.clone();
    split_shot(&mut split, 1);
    check_seeks(&split, rate, &whole, &[0, 1]);
    trim(&mut doc, 1, 2);
    check_seeks(&doc, rate, &expected, &[0, 1]);
}

#[test]
fn ducking_keys_the_eq_tail_after_the_recording_ends_at_44100() {
    check_tail_mix(44_100, 1470, false);
}

#[test]
fn ducking_keys_the_eq_tail_after_the_recording_ends_at_96000() {
    check_tail_mix(96_000, 3202, false);
}

#[test]
fn nested_recording_tail_reaches_the_master_limiter_at_44100() {
    check_tail_mix(44_100, 1470, true);
}

#[test]
fn nested_recording_tail_reaches_the_master_limiter_at_96000() {
    check_tail_mix(96_000, 3202, true);
}

#[test]
fn recording_tails_at_48000() {
    check_tail_mix(48_000, 1601, false);
    check_tail_mix(48_000, 1601, true);
}

fn limited(rate: u32, mut input: Vec<f32>) -> Vec<f32> {
    let chain = chain_document(limiter());
    let delay = 2 * latency_offset(&chain, rate);
    input.resize(input.len() + delay, 0.0);
    run_chain(&chain, rate, 2, &input, None)[delay..].to_vec()
}

#[test]
fn shared_limiter_controls_the_recording_eq_in_either_order() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let stop = usize::try_from(1599 * rate / 48_000).unwrap();
        let (_media, mut doc) = mixed_bed(rate, false, 0..stop);
        let both = playback(&doc, 0, rate);
        check_pcm(&both[..2], &[1.0, -0.5]);
        let mut bed = both.clone();
        bed.as_chunks_mut::<2>().0.fill([0.25, -0.125]);
        let filter =
            |samples: &[f32]| run_chain(&chain_document(vec![eq()]), rate, 2, samples, None);
        for order in [0, 1] {
            let mut effects = limiter();
            effects.insert(order, eq());
            doc.composites[0].audio_mix.master.effects = effects;
            let mut expected = playback(&doc, 0, rate);
            let reference = if order == 0 {
                let mut context = filter(&both);
                context[2 * edge..2 * frame].copy_from_slice(&filter(&bed)[2 * edge..2 * frame]);
                limited(rate, context)
            } else {
                // The left channel is exactly 1.0 before the step and 0.25
                // afterwards, so the division recovers the exact applied gain.
                let mut recording = limited(rate, both.clone());
                for (pair, input) in recording
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(both.as_chunks::<2>().0)
                {
                    let gain = pair[0] / input[0];
                    *pair = [0.25 * gain, -0.125 * gain];
                }
                filter(&recording)
            };
            assert!(
                (0.006..0.015).contains(&reference[2 * edge]),
                "{rate} Hz, EQ at {order}, got {}",
                reference[2 * edge]
            );
            expected[..2 * edge].fill(0.0);
            expected[2 * edge..2 * frame].copy_from_slice(&reference[2 * edge..2 * frame]);
            let mut cut = doc.clone();
            trim(&mut cut, 1, 2);
            check_seeks(&cut, rate, &expected, &[0, 1]);
        }
    }
}

// The two clocks add to an independently known detector signal. At the
// disputed sample the frame input is zero, so only the recording can play.
fn check_restoration(effect: &Effect, click: bool) {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_media, mut doc) = mixed_bed(rate, false, 0..0);
        let half = usize::try_from(rate).unwrap();
        let mut pcm = vec![0.0; 2 * half];
        let (picture_pcm, recording) = pcm.split_at_mut(half);
        for (i, (picture, bed)) in picture_pcm
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(recording.as_chunks_mut::<2>().0)
            .enumerate()
        {
            let (signal, full) = if click {
                // An isolated spike in the recording is a steady note in the mix.
                let quiet = if i % 2 == 0 {
                    1.0 / 1024.0
                } else {
                    -1.0 / 1024.0
                };
                (if i == edge { 0.25 } else { quiet }, 0.25)
            } else if i < edge {
                // With shared bin gains, the tail stays a quarter of the mix.
                (0.25, 1.0)
            } else {
                (0.0, 0.0)
            };
            *bed = [signal, -0.5 * signal];
            *picture = [full - signal, -0.5 * (full - signal)];
        }
        let fixture = GeneratedMedia::from_bytes("shared-detector", "wav", &wav_f32(&pcm, rate, 2));
        doc.media_pool[0].path = fixture.path().to_owned();
        let dry = playback(&doc, 0, rate);
        let mut expected = process_buffer_static(effect, rate, 2, &dry).unwrap();
        doc.composites[0].audio_mix.master.effects = vec![effect.clone()];
        doc.validate().unwrap();
        check_pcm(&playback(&doc, 0, rate), &expected);
        expected[..2 * edge].fill(0.0);
        let interval = 2 * edge..2 * frame;
        if click {
            check_pcm(&expected[interval.clone()], &[0.25, -0.125]);
        } else {
            for sample in &mut expected[interval.clone()] {
                *sample *= 0.25;
            }
            assert!(expected[2 * edge].abs() > 0.0001);
        }
        let alone = process_buffer_static(effect, rate, 2, &pcm[half..half + dry.len()]).unwrap();
        assert!((alone[2 * edge] - expected[2 * edge]).abs() > 0.0001);
        trim(&mut doc, 1, 2);
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}

#[test]
fn denoise_uses_shared_bin_gains_on_the_recording_tail() {
    check_restoration(&denoise_effect(1, 240, Some(-300)), false);
}

fn declick() -> Effect {
    audio_effect(
        1,
        "audio_declick",
        &[
            ("max_click_milliseconds", 1),
            ("detector_threshold_tenth_db", 240),
            ("lookahead_milliseconds", 3),
        ],
    )
}

#[test]
fn click_repair_listens_to_the_whole_mix() {
    check_restoration(&declick(), true);
}

#[test]
fn an_earlier_trimmed_child_edge_still_drives_the_parent_limiter() {
    for (rate, edge, _) in [CUT_44100, CUT_96000] {
        let (_media, mut doc) = mixed_bed(rate, false, 0..0);
        let start = usize::try_from(frame_to_samples(TimeCode(2), rate, doc.fps)).unwrap();
        let end = usize::try_from(frame_to_samples(TimeCode(3), rate, doc.fps)).unwrap();
        let half = usize::try_from(rate).unwrap();
        let mut pcm = vec![0.0; 2 * half];
        pcm[half + 2 * edge..half + 2 * edge + 2].copy_from_slice(&[1.0, -0.5]);
        pcm[2 * start..2 * end]
            .as_chunks_mut::<2>()
            .0
            .fill([0.25, 0.125]);
        let fixture = GeneratedMedia::from_bytes("child-edge", "wav", &wav_f32(&pcm, rate, 2));
        doc.media_pool[0].path = fixture.path().to_owned();
        doc.composites[0].audio_mix.master.effects = vec![audio_effect(1, "audio_gate", &[])];
        trim(&mut doc, 1, 2);
        for at in [0, 2] {
            Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(at),
                source: TimeCode(at)..TimeCode(at + 1),
            }
            .apply(&mut doc)
            .unwrap();
        }
        wrap_audio(&mut doc, 2);
        doc.composites[1].audio_mix.master.effects = limiter();
        doc.validate().unwrap();
        let mut input = pcm[..2 * end].to_vec();
        input[2 * edge..2 * edge + 2].copy_from_slice(&[1.0, -0.5]);
        let expected = limited(rate, input);
        assert!(expected[2 * end - 2] < 0.24);
        check_seeks(&doc, rate, &expected, &[0, 1, 2]);
    }
}

#[test]
fn a_shared_click_uses_the_recordings_own_interpolation_neighbours() {
    let click = declick();
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_media, mut doc) = mixed_bed(rate, false, 0..0);
        let half = usize::try_from(rate).unwrap();
        let mut pcm = vec![0.0; 2 * half];
        let (picture, recording) = pcm.split_at_mut(half);
        for (i, (other, signal)) in picture
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(recording.as_chunks_mut::<2>().0)
            .enumerate()
        {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            *signal = match i.cmp(&edge) {
                std::cmp::Ordering::Less => [0.0625, -0.125],
                std::cmp::Ordering::Equal => [0.5, -0.25],
                std::cmp::Ordering::Greater => [0.1875, 0.125],
            };
            if i + 2 < edge {
                signal[0] += sign / 32.0;
                signal[1] += sign / 16.0;
            }
            if i != edge {
                *other = [sign / 1024.0 - signal[0], sign / 2048.0 - signal[1]];
            }
        }
        let alone = process_buffer_static(&click, rate, 2, recording).unwrap();
        check_pcm(&alone[2 * edge..2 * frame], &[0.5, -0.25]);
        let fixture = GeneratedMedia::from_bytes("repaired-edge", "wav", &wav_f32(&pcm, rate, 2));
        doc.media_pool[0].path = fixture.path().to_owned();
        let dry = playback(&doc, 0, rate);
        let report = detect_clicks(&dry, 2, rate, 240, 1);
        assert_eq!(report.spans, [(edge as u64, edge as u64 + 2)]);
        let mut expected = process_buffer_static(&click, rate, 2, &dry).unwrap();
        doc.composites[0].audio_mix.master.effects = vec![click.clone()];
        check_pcm(&playback(&doc, 0, rate), &expected);
        expected[..2 * edge].fill(0.0);
        // Both tangents are zero. At 1/4 the second endpoint has weight 5/32.
        expected[2 * edge..2 * frame].copy_from_slice(&[0.082_031_25, -0.085_937_5]);
        trim(&mut doc, 1, 2);
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}
