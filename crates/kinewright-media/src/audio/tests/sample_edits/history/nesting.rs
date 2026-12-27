use super::*;

fn gated_shot(rate: u32, missing: bool) -> (GeneratedMedia, Document) {
    stereo_shot(rate, missing, TimeCode(1))
}

fn stereo_shot(rate: u32, missing: bool, duration: TimeCode) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let fps = Rational::new(30_000, 1001).unwrap();
    let samples = frame_to_samples(duration, 48_000, fps);
    let half_seconds = u32::try_from(samples.div_ceil(24_000)).unwrap();
    let length = usize::try_from(rate * half_seconds).unwrap();
    let mut pcm = vec![0.0; length * 2];
    let (frame, recording) = pcm.split_at_mut(length);
    frame.as_chunks_mut::<2>().0.fill([0.25, -0.125]);
    recording.as_chunks_mut::<2>().0.fill([0.125, 0.25]);
    let media = GeneratedMedia::from_bytes("nested-gates", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].duration = TimeCode(30 * i64::from(half_seconds));
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode(0)..duration,
    }
    .apply(&mut doc)
    .unwrap();
    doc.tracks.push(Track {
        id: TrackId(2),
        clips: vec![],
        ..doc.tracks[0].clone()
    });
    if missing {
        let mut asset = doc.media_pool[0].clone();
        asset.id = AssetId(2);
        asset.path = media.path().with_extension("missing.wav");
        doc.media_pool.push(asset);
    }
    let offset = 24_000 * u64::from(half_seconds);
    Operation::AddSampleAudio {
        track: TrackId(2),
        asset: AssetId(if missing { 2 } else { 1 }),
        at: if missing { 1601 } else { 0 },
        source: offset..offset + samples,
        decoded_frames: offset * 2,
    }
    .apply(&mut doc)
    .unwrap();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Stereo".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    doc.composites[0].audio_mix.master.effects = vec![audio_effect(1, "audio_gate", &[])];
    doc.validate().unwrap();
    (media, doc)
}

#[derive(Default, Debug)]
struct Work {
    mixers: usize,
    leaves: usize,
    opened_feeds: usize,
    edges: usize,
}

fn feed_opened(source: &crate::audio::AudioMixSource) -> bool {
    source.opened
        || source
            .recording
            .as_ref()
            .is_some_and(|input| input.read_positioned)
}

impl Work {
    fn count(&mut self, mixer: &AudioMixer) {
        self.mixers += 1;
        self.edges += usize::from(mixer.edge.is_some());
        let mut leaf = false;
        for source in &mixer.sources {
            match &source.feed {
                SoundFeed::Shot { mixer, .. } => self.count(mixer),
                SoundFeed::Media { .. } => {
                    leaf = true;
                    self.opened_feeds += usize::from(feed_opened(source));
                }
            }
        }
        self.leaves += usize::from(leaf);
    }
}

fn check_work(
    doc: &Document,
    expected: &[f32],
    rate: u32,
    depth: usize,
    label: &str,
    continuous: bool,
    excess: &mut Vec<(u32, usize, Work)>,
) {
    let mut mixer = AudioMixer::open(doc, TimeCode::ZERO, rate, 2, None).unwrap();
    check_pcm(&mixer.render_remaining().unwrap(), expected);
    let mut work = Work::default();
    work.count(&mixer);
    eprintln!("{label} {rate} Hz depth {depth} {work:?}");
    if rate == 48_000 || continuous {
        assert_eq!(
            (work.mixers, work.leaves, work.opened_feeds, work.edges),
            (depth + 1, 1, 2, 0)
        );
    } else if (work.mixers, work.leaves, work.opened_feeds) != (depth + 1, 1, 2)
        || work.edges > depth
    {
        excess.push((rate, depth, work));
    }
}

fn check_nested_work(effects: &[Effect]) {
    let mut excess = Vec::new();
    for (rate, edge, frame) in [CUT_44100, (48_000, 1601, 1601), CUT_96000] {
        let (_media, mut doc) = gated_shot(rate, false);
        let mut picture = [0.25, -0.125].repeat(frame);
        let mut expected = [0.375, 0.125].repeat(edge);
        expected.extend_from_slice(&picture[2 * edge..]);
        for depth in 1..=COMPOSITE_DEPTH_MAX {
            if depth > 1 {
                wrap_audio(&mut doc, depth as u64);
            }
            doc.composites.last_mut().unwrap().audio_mix.master.effects = effects.to_vec();
            doc.validate().unwrap();
            assert_eq!(doc.duration, TimeCode(1));
            let effect = &effects[0];
            let filtered = effect.name == "audio_eq";
            let last = &effects.last().unwrap().name;
            if filtered && last == "audio_true_peak_limiter" {
                eq_reference(rate, edge, effects, &mut expected, &mut picture);
            } else if filtered {
                picture = process_buffer_static(effect, rate, 2, &picture).unwrap();
                expected = process_buffer_static(effect, rate, 2, &expected).unwrap();
                expected[2 * edge..].copy_from_slice(&picture[2 * edge..]);
            } else if effect.name == "audio_true_peak_limiter" {
                expected = process_buffer_static(effect, rate, 2, &expected).unwrap();
                assert!(expected[0] < 0.26);
            }
            check_work(
                &doc,
                &expected,
                rate,
                depth,
                &format!("whole {} {last}", effect.name),
                !filtered,
                &mut excess,
            );
        }
    }
    assert!(excess.is_empty(), "{excess:?}");
}

#[test]
fn nested_gates_bound_mixed_clock_work() {
    check_nested_work(&[audio_effect(1, "audio_gate", &[])]);
}

#[test]
fn nested_limiters_bound_mixed_clock_work() {
    let mut chain = limiter();
    chain[0]
        .parameters
        .insert("ceiling_tenth_db".into(), ParamValue::Integer(-120));
    check_nested_work(&chain);
}

#[test]
fn nested_gates_preserve_each_clocks_eq_history() {
    check_nested_work(&[
        audio_effect(2, "audio_eq", &[("low_gain_tenth_db", -240)]),
        audio_effect(1, "audio_gate", &[]),
    ]);
}

// The extra channel stays below the ceiling. Scaling it back by a power
// of two gives the exact gain the mixed stereo peak imposes on the frame bed.
fn limited_picture(limit: &Effect, rate: u32, context: &[f32], picture: &mut [f32]) {
    let probe: Vec<_> = context
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|&[left, right]| [left, right, 0.0625])
        .collect();
    let gains = process_buffer_static(limit, rate, 3, &probe).unwrap();
    let gains = gains.as_chunks::<3>().0;
    assert!(gains.iter().any(|frame| frame[2] < 0.0625));
    for (pair, gain) in picture.as_chunks_mut::<2>().0.iter_mut().zip(gains) {
        for sample in pair {
            *sample *= gain[2] * 16.0;
        }
    }
}

fn eq_reference(
    rate: u32,
    edge: usize,
    effects: &[Effect],
    mixed: &mut Vec<f32>,
    picture: &mut Vec<f32>,
) {
    let frames = picture.len() / 2;
    let [filter, limit] = effects else {
        unreachable!()
    };
    let delay = latency_offset(&chain_document(vec![limit.clone()]), rate);
    let filter_tail = |samples: &mut Vec<f32>| {
        samples.resize(2 * (frames + delay), 0.0);
        process_buffer_static(filter, rate, 2, samples).unwrap()
    };
    let mut context = filter_tail(mixed);
    *mixed = process_buffer_static(limit, rate, 2, &context).unwrap();
    mixed.truncate(2 * frames);
    if edge < frames {
        *picture = filter_tail(picture);
        picture.truncate(2 * frames);
        context[2 * edge..2 * frames].copy_from_slice(&picture[2 * edge..]);
        limited_picture(limit, rate, &context, picture);
        mixed[2 * edge..].copy_from_slice(&picture[2 * edge..]);
    }
}

fn filtered_limiter() -> Vec<Effect> {
    let mut effects = limiter();
    effects[0]
        .parameters
        .insert("ceiling_tenth_db".into(), ParamValue::Integer(-120));
    effects.insert(0, audio_effect(2, "audio_eq", &[("low_gain_tenth_db", 30)]));
    effects
}

#[test]
fn nested_filtered_limiters_have_bounded_work() {
    check_nested_work(&filtered_limiter());
}

fn check_crop(gain: bool, bus: bool) {
    let mut excess = Vec::new();
    for (rate, _, frame) in [CUT_44100, (48_000, 1601, 1601), CUT_96000] {
        let loud = usize::try_from(1599 * rate / 48_000).unwrap();
        let (_media, mut doc) = mixed_bed(rate, true, 0..loud);
        trim(&mut doc, 0, 1);
        let mut expected = [1.0, -0.5].repeat(loud);
        expected.extend([0.25, -0.125].repeat(frame - loud));
        for depth in 1..=COMPOSITE_DEPTH_MAX {
            if depth > 1 {
                wrap_audio(&mut doc, depth as u64);
            }
            let shot = doc.composites.last_mut().unwrap();
            let mut effects = limiter();
            expected = process_buffer_static(&effects[0], rate, 2, &expected).unwrap();
            assert!((0.12..0.13).contains(&expected[2 * (frame - 1)]));
            if gain {
                effects.push(audio_effect(2, "audio_gain", &[("gain_tenth_db", 0)]));
            }
            if bus {
                let tracks = shot.tracks.iter().map(|track| track.id.0).collect();
                shot.audio_mix.buses.push(part_b_bus(1, tracks, Vec::new()));
            }
            shot.audio_mix.master.effects = effects;
            doc.validate().unwrap();
            assert_eq!(doc.duration, TimeCode(1));
            check_work(
                &doc,
                &expected,
                rate,
                depth,
                &format!("crop gain={gain} bus={bus}"),
                false,
                &mut excess,
            );
        }
    }
    assert!(excess.is_empty(), "{excess:?}");
}

#[test]
fn cropped_limiter_lookahead_has_bounded_work() {
    check_crop(false, false);
}

#[test]
fn cropped_limiters_with_unity_gain_have_bounded_work() {
    check_crop(true, false);
}

#[test]
fn cropped_limiters_with_buses_have_bounded_work() {
    check_crop(false, true);
}

#[test]
fn leading_crop_preserves_the_mixed_release_on_seek() {
    for (rate, edge, end) in [
        (44_100, 1470, 2942),
        (48_000, 1601, 3203),
        (96_000, 3202, 6406),
    ] {
        let loud = usize::try_from(1599 * rate / 48_000).unwrap();
        let (_media, mut doc) = mixed_bed(rate, false, 0..loud);
        let mut expected = [1.0, -0.5].repeat(loud);
        expected.extend([0.25, -0.125].repeat(end - loud));
        for depth in 1..=COMPOSITE_DEPTH_MAX {
            if depth > 1 {
                wrap_audio(&mut doc, depth as u64);
            }
            let effects = limiter();
            expected = process_buffer_static(&effects[0], rate, 2, &expected).unwrap();
            doc.composites.last_mut().unwrap().audio_mix.master.effects = effects;
        }
        trim(&mut doc, 1, 2);
        doc.validate().unwrap();
        expected[..2 * edge].fill(0.0);
        assert!((0.12..0.13).contains(&expected[2 * edge]));
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}

#[test]
fn the_prefix_and_its_last_sample_hear_different_limiter_peaks() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_media, mut doc) = mixed_bed(rate, false, edge..frame);
        trim(&mut doc, 0, 1);
        let effects = limiter();
        doc.composites[0]
            .audio_mix
            .master
            .effects
            .clone_from(&effects);
        let limit = |input: &[f32]| process_buffer_static(&effects[0], rate, 2, input).unwrap();
        let mut input = [0.25, -0.125].repeat(2 * frame);
        input[2 * edge..2 * frame].copy_from_slice(&[1.0, -0.5]);
        let mut expected = limit(&input)[..2 * frame].to_vec();
        input[2 * edge..2 * frame].copy_from_slice(&[0.75, -0.375]);
        let picture = limit(&input);
        assert!(expected[2 * edge - 2] < picture[2 * edge - 2]);
        expected[2 * edge..].copy_from_slice(&picture[2 * edge..2 * frame]);
        check_pcm(&playback(&doc, 0, rate), &expected);

        for depth in 2..=COMPOSITE_DEPTH_MAX {
            wrap_audio(&mut doc, depth as u64);
            let shot = doc.composites.last_mut().unwrap();
            let bus = part_b_bus(1, vec![shot.tracks[0].id.0], effects.clone());
            shot.audio_mix.buses.push(bus);
            expected = limit(&expected);
        }
        doc.validate().unwrap();
        let mut mixer = AudioMixer::open(&doc, TimeCode::ZERO, rate, 2, None).unwrap();
        let mut played = Vec::new();
        while let Some(chunk) = mixer.next_chunk_limited(37).unwrap() {
            played.extend(chunk);
        }
        check_pcm(&played, &expected);
        let mut work = Work::default();
        work.count(&mixer);
        assert_eq!((work.leaves, work.opened_feeds), (1, 2));
    }
}

fn check_excluded_recording(rate: u32, frame: usize) {
    let (_media, mut doc) = gated_shot(rate, true);
    let needs_recording = |project: &Document| {
        let mut mixer = AudioMixer::open(project, TimeCode::ZERO, rate, 2, None).unwrap();
        assert!(
            matches!(mixer.render_remaining(), Err(MediaError::Backend(error)) if error.contains("missing.wav"))
        );
    };
    needs_recording(&doc);
    for depth in 1..=2 {
        if depth == 2 {
            wrap_audio(&mut doc, 2);
            doc.composites[1].audio_mix.master.effects = vec![audio_effect(1, "audio_gate", &[])];
        }
        let mut cut = doc.clone();
        trim(&mut cut, 0, 1);
        check_pcm(&playback(&cut, 0, rate), &[0.25, -0.125].repeat(frame));
        cut.composites.last_mut().unwrap().audio_mix.master.effects = limiter();
        needs_recording(&cut);
    }
}

#[test]
fn excluded_recording_at_44100() {
    check_excluded_recording(44_100, 1471);
}

#[test]
fn excluded_recording_at_48000() {
    check_excluded_recording(48_000, 1601);
}

#[test]
fn excluded_recording_at_96000() {
    check_excluded_recording(96_000, 3203);
}

mod preroll;
