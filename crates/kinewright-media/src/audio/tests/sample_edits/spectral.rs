use super::*;
use crate::spectral::{SpectralRepair, StereoExcerpt};
use kinewright_core::SpectralCorrection;
use std::{f64::consts::TAU, ops::Range};

mod clock;

fn correction(frames: Range<u64>) -> SpectralCorrection {
    SpectralCorrection {
        frames,
        band_hz: 2930..3070,
        attenuation_tenth_db: 300,
        enabled: true,
    }
}

fn set(doc: &mut Document, id: u64, value: SpectralCorrection) {
    edit(
        doc,
        id,
        AudioEdit::SpectralRepair {
            repair: Some(value),
        },
    );
}

#[allow(clippy::cast_possible_truncation)]
fn recording(rate: u32) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let pcm = (0..rate / 2)
        .flat_map(|n| {
            let t = f64::from(n) / f64::from(rate);
            let tone = |hz: f64| 0.25 * (TAU * hz * t).sin();
            [
                (tone(3000.) + 0.1 * tone(180. + 80. * t)) as f32,
                tone(3156.) as f32,
            ]
        })
        .collect::<Vec<_>>();
    let media = GeneratedMedia::from_bytes("repair-tones", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].duration = TimeCode(13);
    let length = decoded_audio_frames(media.path(), &ExportCancellation::default()).unwrap();
    put_recording(&mut doc, 0, 0..length, length);
    (media, doc)
}

fn delivered(doc: &Document) -> Vec<f32> {
    crate::export::mix_audio(doc, &parity_settings(doc.fps)).unwrap()
}

fn reference(pcm: &[f32], edit: &SpectralCorrection) -> Vec<f32> {
    let source_frames = pcm.len() as u64 / 2;
    SpectralRepair {
        frames: edit.frames.clone(),
        band_hz: edit.band_hz.clone(),
        attenuation_tenth_db: edit.attenuation_tenth_db,
    }
    .apply(
        StereoExcerpt {
            source_frames,
            start: 0,
            samples: pcm,
        },
        0..source_frames,
    )
    .unwrap()
}

fn check_tones(mix: &[f32], rate: u32) {
    let amplitude = |channel: usize, hz: f64| {
        let mut sum = [0.0_f64; 2];
        for n in rate / 8..rate / 8 + rate / 4 {
            let sample = mix[2 * usize::try_from(n).unwrap() + channel];
            let phase = TAU * hz * f64::from(n) / f64::from(rate);
            sum[0] += f64::from(sample) * phase.cos();
            sum[1] += f64::from(sample) * phase.sin();
        }
        sum[0].hypot(sum[1]) * 8.0 / f64::from(rate)
    };
    let whistle = amplitude(0, 3000.);
    let neighbour = amplitude(1, 3156.);
    assert!((0.007..0.009).contains(&whistle), "{rate}: {whistle}");
    assert!((0.245..0.251).contains(&neighbour), "{rate}: {neighbour}");
    assert!(amplitude(0, 3156.) < 0.0001);
    assert!(amplitude(1, 3000.) < 0.0001);
}

fn check_seeks(doc: &Document, rate: u32, expected: &[f32]) {
    for frame in [7, 12, 3, 0, 9, 7] {
        let start = frame_to_samples(TimeCode(frame), rate, doc.fps);
        check_pcm(
            &playback(doc, frame, rate),
            &expected[2 * usize::try_from(start).unwrap()..],
        );
    }
}

#[test]
fn playback_review_and_delivery_repair_the_same_source_frames_once() {
    let (_media, mut doc) = recording(48_000);
    let dry = delivered(&doc);
    let repair = correction(4001..20_003);
    let expected = reference(&dry, &repair);
    set(&mut doc, 1, repair);
    let mix = delivered(&doc);
    check_tones(&mix, 48_000);
    check_pcm(&mix, &expected);
    check_pcm(&mix[..8002], &dry[..8002]);
    check_pcm(&mix[40_006..], &dry[40_006..]);
    check_seeks(&doc, 48_000, &mix);
    let range = TimeCode(4)..TimeCode(11);
    let mut review = AudioMixer::for_range(&doc, range.clone(), 48_000, 2, None).unwrap();
    let stems = crate::export::mix_audio_stems(&doc, range, &parity_settings(doc.fps)).unwrap();
    check_pcm(
        &review.render_remaining().unwrap(),
        &mix[6406 * 2..17_617 * 2],
    );
    check_pcm(&stems.master, &mix[6406 * 2..17_617 * 2]);
}

#[test]
fn trim_split_gain_and_nested_cut_keep_the_fft_guards() {
    let (_media, mut doc) = recording(48_000);
    let repair = correction(0..24_000);
    let mut expected = reference(&delivered(&doc), &repair);
    set(&mut doc, 1, repair);
    check_pcm(&playback(&doc, 0, 48_000), &expected);
    edit(
        &mut doc,
        1,
        AudioEdit::Trim {
            source: 3197..22_422,
        },
    );
    edit(&mut doc, 1, AudioEdit::Split { at: 11_129 });
    edit(
        &mut doc,
        2,
        AudioEdit::Shape {
            fade_in: 0,
            fade_out: 0,
            gain: vec![SampleGain {
                at: 0,
                tenth_db: -200,
            }],
        },
    );
    expected[..3197 * 2].fill(0.);
    expected.truncate(22_422 * 2);
    for x in &mut expected[11_129 * 2..] {
        *x *= 0.1;
    }
    check_pcm(&delivered(&doc), &expected);
    wrap_audio(&mut doc, 1);
    Operation::SplitClip {
        clip: doc.tracks[0].clips[0].id,
        at: TimeCode(7),
    }
    .apply(&mut doc)
    .unwrap();
    expected.resize(
        usize::try_from(frame_to_samples(doc.duration, 48_000, doc.fps)).unwrap() * 2,
        0.,
    );
    check_seeks(&doc, 48_000, &expected);
    check_pcm(&delivered(&doc), &expected);
}

#[test]
fn devices_keep_stereo_duration_and_dry_samples_through_split_and_seek() {
    for (input, rate) in [(44_100, 44_100), (48_000, 96_000)] {
        let (_media, mut doc) = recording(input);
        let dry = playback(&doc, 0, rate);
        let mut repair = correction(4000..20_000);
        repair.enabled = false;
        set(&mut doc, 1, repair.clone());
        check_pcm(&playback(&doc, 0, rate), &dry);
        repair.enabled = true;
        repair.attenuation_tenth_db = 0;
        set(&mut doc, 1, repair);
        check_pcm(&playback(&doc, 0, rate), &dry);
        set(&mut doc, 1, correction(4000..20_000));
        let wet = playback(&doc, 0, rate);
        assert_eq!(wet.len(), dry.len());
        check_tones(&wet, rate);
        let start = 2 * usize::try_from(rate / 12).unwrap();
        let end = 2 * usize::try_from(rate * 5 / 12).unwrap();
        check_pcm(&wet[..start], &dry[..start]);
        check_pcm(&wet[end..], &dry[end..]);
        edit(&mut doc, 1, AudioEdit::Split { at: 11_127 });
        check_seeks(&doc, rate, &wet);
    }
}

#[test]
fn matching_asset_on_another_clip_stays_dry_and_live_replacement_recues() {
    let (_media, mut doc) = recording(48_000);
    let dry = delivered(&doc);
    put_recording(&mut doc, 24_000, 0..24_000, 24_000);
    let mut mixer = AudioMixer::open(&doc, TimeCode::ZERO, 48_000, 2, None).unwrap();
    let repair = correction(0..24_000);
    set(&mut doc, 1, repair.clone());
    let mut expected = reference(&dry, &repair);
    expected.extend_from_slice(&dry);
    check_pcm(&delivered(&doc), &expected);
    check_pcm(&playback(&doc, 0, 48_000), &expected);
    assert!(!mixer.update_clip_shaping(doc.timeline()));
    let mut mixer = AudioMixer::open(&doc, TimeCode::ZERO, 48_000, 2, None).unwrap();
    let _ = mixer.next_chunk().unwrap();
    edit(&mut doc, 1, AudioEdit::SpectralRepair { repair: None });
    assert!(!mixer.update_clip_shaping(doc.timeline()));
    check_pcm(&delivered(&doc), &dry.repeat(2));
}

#[test]
fn certified_interruption_restarts_at_the_next_pair_and_cancellation_stops_decode() {
    use crate::owned_io::{ManifestFonts, PlaybackInputs};
    use packet_index::tests::{Point, hooked};
    let (media, mut doc) = recording(48_000);
    let repair = correction(0..24_000);
    let expected = reference(&delivered(&doc), &repair);
    set(&mut doc, 1, repair);
    doc.media_pool[0].source_fingerprint = crate::decode::probe_path(media.path(), AssetId(1))
        .unwrap()
        .source_fingerprint;
    let lease = interruption_tests::Lease::default();
    let inputs = PlaybackInputs::admit(
        Arc::new(doc.clone()),
        BTreeMap::from([(AssetId(1), lease.source(media.path()))]),
        Arc::new(crate::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    {
        let _deny = crate::locator::DenyLocatorOpens::enter();
        let mut mixer =
            AudioMixer::open_with_inputs(&doc, TimeCode::ZERO, 48_000, 2, None, Some(&inputs))
                .unwrap();
        let mut heard = mixer.next_chunk().unwrap().unwrap();
        // The source still holds the remainder of the first synthesis chunk.
        let cancelled = kinewright_core::AgentCancel::default();
        cancelled.cancel();
        assert_eq!(
            cancelled.scope(|| mixer.next_chunk()),
            Err(MediaError::Cancelled)
        );
        lease.go_away(1, 1);
        let mut lost = false;
        loop {
            match mixer.next_chunk() {
                Ok(Some(samples)) => heard.extend(samples),
                Ok(None) => break,
                Err(MediaError::MediaReadTemporarilyUnavailable) if !lost => lost = true,
                Err(e) => panic!("unexpected read failure {e:?}"),
            }
        }
        assert!(lost && lease.was_missed());
        check_pcm(&heard, &expected);
    }

    let settings = parity_settings(doc.fps);
    let stop = settings.cancellation.clone();
    let result = hooked(
        move |point| {
            if point == Point::Packet {
                stop.cancel();
            }
        },
        || crate::export::mix_audio(&doc, &settings),
    );
    assert_eq!(result, Err(MediaError::Cancelled));
}

#[test]
fn aac_at_44100_uses_the_positioned_clock_across_thirty_seconds() {
    use packet_index::tests::{Point, hooked};
    crate::initialize_ffmpeg().unwrap();
    let media = GeneratedMedia::ffmpeg(
        "spectral-aac-mix",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.3*sin(2*PI*(150*t+4*t*t))|0.25*sin(2*PI*3000*t):s=44100:d=31",
            "-c:a",
            "aac",
            "-aac_pns",
            "0",
        ],
        "m4a",
    );
    let cancel = ExportCancellation::default();
    let length = decoded_audio_frames(media.path(), &cancel).unwrap();
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].duration = TimeCode(775);
    let source = 1_423_991..1_458_167;
    put_recording(&mut doc, 0, source.clone(), length);
    let repair = correction(source.clone());
    let input = source.start - 2047..source.end + 2047;
    let pcm = read_positioned_stereo(media.path(), None, input.clone(), &cancel).unwrap();
    let expected = SpectralRepair {
        frames: source.clone(),
        band_hz: repair.band_hz.clone(),
        attenuation_tenth_db: repair.attenuation_tenth_db,
    }
    .apply(
        StereoExcerpt {
            source_frames: length,
            start: input.start,
            samples: &pcm.samples,
        },
        source,
    )
    .unwrap();
    let dry = delivered(&doc);
    let inside = repair.frames.start + 2003..repair.frames.end - 6005;
    set(&mut doc, 1, correction(inside));
    let partial = delivered(&doc);
    check_pcm(&partial[..2003 * 2], &dry[..2003 * 2]);
    let after = dry.len() - 6005 * 2;
    check_pcm(&partial[after..], &dry[after..]);
    check_pcm(&playback(&doc, 0, 48_000), &partial);

    set(&mut doc, 1, repair);
    let opens = Arc::new(AtomicU32::new(0));
    let count = opens.clone();
    let mix = hooked(
        move |point| {
            if point == Point::Opened {
                count.fetch_add(1, Ordering::Relaxed);
            }
        },
        || delivered(&doc),
    );
    check_pcm(&mix, &expected);
    assert!(opens.load(Ordering::Relaxed) <= 2);
    edit(&mut doc, 1, AudioEdit::Split { at: 16_008 });
    check_pcm(&playback(&doc, 7, 48_000), &expected[11_211 * 2..]);
    check_pcm(&delivered(&doc), &expected);
}

#[test]
fn physical_end_on_a_guard_boundary_stays_in_the_source() {
    crate::initialize_ffmpeg().unwrap();
    let end = SpectralRepair {
        frames: 0..12_000,
        band_hz: 2930..3070,
        attenuation_tenth_db: 300,
    }
    .required_input(12_000, 0..8192)
    .unwrap()
    .end;
    let pcm = (0..end)
        .flat_map(|n| {
            let x = f32::from(u8::try_from(n % 16).unwrap()) / 32.;
            [x, -x]
        })
        .collect::<Vec<_>>();
    let media = GeneratedMedia::from_bytes("repair-exact-eof", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].duration = TimeCode(6);
    put_recording(&mut doc, 0, 0..end, end);
    let repair = correction(0..end);
    let expected = reference(&delivered(&doc), &repair);
    set(&mut doc, 1, repair);
    check_pcm(&delivered(&doc), &expected);
    check_pcm(&playback(&doc, 0, 48_000), &expected);
}

#[test]
fn projected_selection_follows_fractional_placement_through_a_nested_cut() {
    let (_media, mut doc) = recording(48_000);
    edit(
        &mut doc,
        1,
        AudioEdit::Trim {
            source: 101..23_200,
        },
    );
    edit(
        &mut doc,
        1,
        AudioEdit::Move {
            track: TrackId(1),
            at: 143,
        },
    );
    let dry = playback(&doc, 0, 44_100);
    set(&mut doc, 1, correction(4011..20_097));
    let wet = playback(&doc, 0, 44_100);
    assert_eq!(wet.len(), dry.len());
    assert_ne!(&wet[10_000..11_000], &dry[10_000..11_000]);
    let first = 2 * ((4011 + 42) * 147 / 160);
    let last = 2 * ((20_097 + 42) * 147 / 160);
    check_pcm(&wet[..first], &dry[..first]);
    check_pcm(&wet[last..], &dry[last..]);
    edit(&mut doc, 1, AudioEdit::Split { at: 8237 });
    check_seeks(&doc, 44_100, &wet);
    wrap_audio(&mut doc, 1);
    Operation::SplitClip {
        clip: doc.tracks[0].clips[0].id,
        at: TimeCode(7),
    }
    .apply(&mut doc)
    .unwrap();
    let mut expected = wet;
    expected.resize(
        2 * usize::try_from(frame_to_samples(doc.duration, 44_100, doc.fps)).unwrap(),
        0.,
    );
    check_seeks(&doc, 44_100, &expected);
}

fn delayed_recording() -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "repair-picture",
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
fn repair_places_delayed_audio_relative_to_picture() {
    let (file, mut doc) = delayed_recording();
    let cancel = ExportCancellation::default();
    let positioned = read_positioned_stereo(file.path(), None, 0..40_000, &cancel).unwrap();
    assert_eq!(positioned.source_frames, Some(33_600));
    assert!(positioned.samples[..9600 * 2].iter().all(|&x| x == 0.));
    assert_eq!(positioned.samples[9600 * 2].to_bits(), 0.25_f32.to_bits());
    let repair = correction(4001..20_003);
    let expected = reference(&positioned.samples, &repair);
    set(&mut doc, 1, repair);
    let mixed = delivered(&doc);
    // An older stored length still clips the run, including the dry tail.
    check_pcm(&mixed, &expected[..2 * 24_000]);
    let seek = playback(&doc, 3, 48_000);
    check_pcm(&seek, &expected[4804 * 2..2 * 24_000]);
}

#[test]
fn a_repair_needs_room_on_the_playback_cursor_only_when_audible() {
    use crate::owned_io::{ManifestFonts, PlaybackInputs, is_capacity_error};
    let (file, mut doc) = recording(48_000);
    doc.media_pool[0].source_fingerprint = crate::decode::probe_path(file.path(), AssetId(1))
        .unwrap()
        .source_fingerprint;
    let cancel = ExportCancellation::default().shared_signal();
    let play = |doc: &Document, processing_budget| {
        let source = packet_index::tests::certify(
            file.path(),
            Arc::new(|bytes| {
                if bytes == SPECTRAL_REPAIR_BYTES {
                    Err("test repair budget exhausted".to_owned())
                } else {
                    Ok(Arc::new(()))
                }
            }),
        );
        let inputs = PlaybackInputs::admit(
            Arc::new(doc.clone()),
            BTreeMap::from([(AssetId(1), source)]),
            Arc::new(crate::LutLibrary::default()),
            Arc::new(()),
            ManifestFonts::bind([]),
        )
        .unwrap();
        let _deny = crate::locator::DenyLocatorOpens::enter();
        AudioMixer::prerolled(
            doc,
            TimeCode::ZERO..doc.duration,
            MixerSetup {
                output_rate: 48_000,
                output_channels: 2,
                inputs: Some(&inputs),
                cancel: Some(&cancel),
                processing_budget,
                live: None,
                has_effects: false,
                depth: 0,
            },
        )?
        .render_remaining()
    };
    let dry = delivered(&doc);
    let mut repair = correction(4001..20_003);
    repair.enabled = false;
    set(&mut doc, 1, repair.clone());
    check_pcm(&play(&doc, ProcessingBudget::OnDemand).unwrap(), &dry);
    repair.enabled = true;
    set(&mut doc, 1, repair);
    wrap_audio(&mut doc, 1);
    wrap_audio(&mut doc, 2);
    assert!(
        matches!(play(&doc, ProcessingBudget::OnDemand), Err(ref error) if is_capacity_error(error))
    );
    check_pcm(
        &play(&doc, ProcessingBudget::Prepaid).unwrap(),
        &delivered(&doc),
    );
}

#[test]
fn a_repair_beyond_physical_eof_refuses_playback_and_delivery() {
    let (file, _) = recording(48_000);
    let mut doc = fixture(file.path(), false);
    put_recording(&mut doc, 0, 23_999..24_001, 24_001);
    set(&mut doc, 1, correction(23_999..24_001));
    assert_eq!(
        crate::export::mix_audio(&doc, &parity_settings(doc.fps)),
        Err(short_recording()),
    );
    assert_eq!(
        AudioMixer::open(&doc, TimeCode::ZERO, 48_000, 2, None)
            .unwrap()
            .render_remaining(),
        Err(short_recording()),
    );
}

#[test]
fn delivery_keeps_neutral_bypassed_and_trimmed_away_samples_dry() {
    let (_media, mut doc) = recording(48_000);
    let dry = delivered(&doc);
    let mut repair = correction(15_000..20_003);
    repair.enabled = false;
    set(&mut doc, 1, repair.clone());
    check_pcm(&delivered(&doc), &dry);
    repair.enabled = true;
    repair.attenuation_tenth_db = 0;
    set(&mut doc, 1, repair.clone());
    check_pcm(&delivered(&doc), &dry);
    repair.attenuation_tenth_db = 300;
    set(&mut doc, 1, repair);
    edit(&mut doc, 1, AudioEdit::Trim { source: 0..14_999 });
    check_pcm(&delivered(&doc), &dry[..2 * 14_999]);
    check_pcm(&playback(&doc, 0, 48_000), &dry[..2 * 14_999]);
}

#[test]
fn simultaneous_dry_recordings_hold_separate_cursor_reservations() {
    use crate::owned_io::{ManifestFonts, PlaybackInputs, is_capacity_error};
    let (file, mut doc) = recording(48_000);
    doc.media_pool[0].source_fingerprint = crate::decode::probe_path(file.path(), AssetId(1))
        .unwrap()
        .source_fingerprint;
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
        at: 1,
        source: 0..23_999,
        decoded_frames: 24_000,
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    for (rate, channels, working) in [
        (48_000, 2, 384 * 1024),
        (44_100, 2, 1024 * 1024),
        (48_000, 16, 1024 * 1024),
    ] {
        for available in [1, 2] {
            let held = Arc::new(());
            let source = packet_index::tests::certify(
                file.path(),
                Arc::new({
                    let held = held.clone();
                    move |bytes| {
                        if bytes != working {
                            return Ok(Arc::new(()));
                        }
                        if Arc::strong_count(&held) >= 2 + available {
                            return Err("positioned cursor limit".to_owned());
                        }
                        Ok(held.clone())
                    }
                }),
            );
            let inputs = PlaybackInputs::admit(
                Arc::new(doc.clone()),
                BTreeMap::from([(AssetId(1), source)]),
                Arc::new(crate::LutLibrary::default()),
                Arc::new(()),
                ManifestFonts::bind([]),
            )
            .unwrap();
            let _deny = crate::locator::DenyLocatorOpens::enter();
            let mut mixer = AudioMixer::prerolled(
                &doc,
                TimeCode::ZERO..doc.duration,
                MixerSetup {
                    output_rate: rate,
                    output_channels: channels,
                    inputs: Some(&inputs),
                    cancel: None,
                    processing_budget: ProcessingBudget::OnDemand,
                    live: None,
                    has_effects: false,
                    depth: 0,
                },
            )
            .unwrap();
            let chunk = mixer.mix_next(2048);
            if available == 1 {
                assert!(
                    matches!(chunk,Err(ref error) if is_capacity_error(error)),
                    "{rate} Hz, {channels} channels should refuse a second cursor"
                );
            } else {
                assert!(chunk.unwrap().unwrap().iter().any(|&v| v != 0.0));
                assert_eq!(Arc::strong_count(&held), 4, "two overlapping recordings");
            }
            drop(mixer);
            assert_eq!(
                Arc::strong_count(&held),
                2,
                "retired cursors must release the holds"
            );
        }
    }
}

#[test]
fn reopened_repair_reaches_the_encoded_aac_only_inside_the_cut() {
    let (_media, mut doc) = recording(48_000);
    let root = crate::test_support::TempDirectory::new("repair-export");
    let gpu = crate::compositor::GpuContext::headless(true).unwrap();
    let (progress, _events) = crossbeam_channel::unbounded();
    let export = |doc: &Document, file: &str| {
        let reopened: Document = serde_json::from_slice(&serde_json::to_vec(doc).unwrap()).unwrap();
        reopened.validate().unwrap();
        let output = root.path(file);
        let mut settings = parity_settings(reopened.fps);
        settings.audio_bitrate = 192_000;
        crate::export::export_document(&reopened, &output, &settings, &progress, gpu.clone())
            .unwrap();
        let decoded = std::process::Command::new(crate::test_support::ffmpeg_executable())
            .args(["-nostdin", "-v", "error", "-threads", "2", "-i"])
            .arg(output)
            .args(["-map", "0:a:0", "-f", "f32le", "-c:a", "pcm_f32le", "-"])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        assert_eq!(decoded.stdout.len() % 8, 0);
        decoded
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect::<Vec<_>>()
    };
    let dry = export(&doc, "original.mp4");
    set(&mut doc, 1, correction(4001..20_003));
    let repaired = export(&doc, "repaired.mp4");
    let mut muted = correction(4001..20_003);
    muted.enabled = false;
    set(&mut doc, 1, muted);
    let bypassed = export(&doc, "bypassed.mp4");
    check_pcm(&dry, &bypassed);
    assert_eq!(repaired.len(), dry.len());
    // Estimate the level at each known frequency directly in decoded stereo.
    // Keep the selection edges clear of the AAC transform windows.
    let level = |samples: &[f32], channel: usize, hz: f64, frames: Range<u32>| {
        let n = f64::from(frames.end - frames.start);
        let mut sum = [0.0_f64; 2];
        for frame in frames {
            let x = f64::from(samples[2 * usize::try_from(frame).unwrap() + channel]);
            let radians = TAU * hz * f64::from(frame) / 48_000.0;
            sum[0] += x * radians.cos();
            sum[1] += x * radians.sin();
        }
        sum[0].hypot(sum[1]) * 2. / n
    };
    for region in [500..2500, 6000..18000, 21500..23500] {
        let original = level(&dry, 0, 3000., region.clone());
        let whistle = level(&repaired, 0, 3000., region.clone());
        let neighbour = level(&repaired, 1, 3156., region.clone());
        eprintln!(
            "decoded {region:?} original={original:.6} repaired={whistle:.6} adjacent={neighbour:.6}"
        );
        assert!((0.21..0.29).contains(&original));
        assert!((0.21..0.29).contains(&neighbour));
        if region.start == 6000 {
            assert!((0.004..0.013).contains(&whistle));
        } else {
            assert!((whistle - original).abs() < 0.02);
        }
    }
}
