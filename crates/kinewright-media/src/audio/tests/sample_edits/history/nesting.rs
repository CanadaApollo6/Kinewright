use super::*;

fn gated_shot(rate: u32, missing: bool) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; usize::try_from(rate).unwrap() * 2];
    let (frame, recording) = pcm.split_at_mut(usize::try_from(rate).unwrap());
    frame.as_chunks_mut::<2>().0.fill([0.25, -0.125]);
    recording.as_chunks_mut::<2>().0.fill([0.125, 0.25]);
    let media = GeneratedMedia::from_bytes("nested-gates", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].duration = TimeCode(30);
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode(0)..TimeCode(1),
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
    Operation::AddSampleAudio {
        track: TrackId(2),
        asset: AssetId(if missing { 2 } else { 1 }),
        at: if missing { 1601 } else { 0 },
        source: 24000..25601,
        decoded_frames: 48000,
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
    decoders: usize,
    edges: usize,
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
                    self.decoders += usize::from(source.opened);
                }
            }
        }
        self.leaves += usize::from(leaf);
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
            if effect.name == "audio_eq" {
                picture = process_buffer_static(effect, rate, 2, &picture).unwrap();
                expected = process_buffer_static(effect, rate, 2, &expected).unwrap();
                expected[2 * edge..].copy_from_slice(&picture[2 * edge..]);
            } else if effect.name == "audio_true_peak_limiter" {
                expected = process_buffer_static(effect, rate, 2, &expected).unwrap();
                assert!(expected[0] < 0.26);
            }
            let mut mixer = AudioMixer::open(&doc, TimeCode::ZERO, rate, 2, None).unwrap();
            check_pcm(&mixer.render_remaining().unwrap(), &expected);
            let mut work = Work::default();
            work.count(&mixer);
            eprintln!("{} {rate} Hz depth {depth} {work:?}", effect.name);
            if rate == 48_000 {
                assert_eq!(
                    (work.mixers, work.leaves, work.decoders, work.edges),
                    (depth + 1, 1, 2, 0)
                );
            } else if work.leaves > depth + 1
                || work.decoders > 2 * (depth + 1)
                || work.mixers > (depth + 1) * (depth + 2) / 2
            {
                excess.push((rate, depth, work));
            }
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
