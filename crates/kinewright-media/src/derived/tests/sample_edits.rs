use super::*;
use crate::transcript::map_timeline_words;
use kinewright_core::{AssetTranscript, AudioEdit, Operation, TranscriptWord};

fn edit(document: &mut Document, edit: AudioEdit) {
    Operation::EditSampleAudio {
        clip: ClipId(1),
        edit,
    }
    .apply(document)
    .unwrap();
}

fn zero_offset() -> Arc<RecordingClock> {
    Arc::new(RecordingClock {
        checksum: [0; 32],
        audio: (0, (1, 48_000), 0),
        video: None,
        runs: vec![crate::audio::analysis_clock::Run {
            stream: 0..200_000,
            start: 0,
        }],
    })
}

fn recording() -> Document {
    let mut document = fixture_document();
    document.tracks[0].kind = TrackKind::Audio;
    document.fps = Rational::new(30_000, 1_001).unwrap();
    let clip = &document.tracks[0].clips[0];
    document.duration = clip
        .timeline_start
        .checked_add(document.clip_duration(clip).unwrap())
        .unwrap();
    document.validate().unwrap();
    edit(
        &mut document,
        AudioEdit::Convert {
            decoded_frames: 200_000,
        },
    );
    edit(
        &mut document,
        AudioEdit::Trim {
            source: 20_001..24_000,
        },
    );
    edit(
        &mut document,
        AudioEdit::Move {
            track: TrackId(1),
            at: 2_804,
        },
    );
    document
}

// At 24 fps, source frame 11 starts at sample 22,000. Move it from 4,803
// to 4,804, the first sample of project frame 3 at 30000/1001 fps.
fn nudge(document: &mut Document) {
    edit(
        document,
        AudioEdit::Move {
            track: TrackId(1),
            at: 2_805,
        },
    );
}

#[test]
fn words_follow_the_sample_cut_and_keep_their_source_frames() {
    let mut document = recording();
    let transcript = Arc::new(AssetTranscript {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        words: vec![TranscriptWord {
            source_start: TimeCode(11),
            source_end: TimeCode(13),
            text: "hello".into(),
            speaker: Some("A".into()),
        }],
    });
    let words = |doc: &Document, range| {
        map_timeline_words(doc, range, |_| Some(Arc::clone(&transcript))).unwrap()
    };
    let frame_two = Some(TimeCode(2)..TimeCode(3));
    assert_eq!(words(&document, frame_two.clone()).len(), 1);
    nudge(&mut document);
    assert!(words(&document, frame_two).is_empty());
    edit(&mut document, AudioEdit::Split { at: 4_805 });
    let mapped = words(&document, None);
    assert_eq!(mapped.len(), 2);
    for (word, clip) in mapped.iter().zip(&document.tracks[0].clips) {
        assert_eq!(word.clip, clip.id);
        assert_eq!(word.speaker.as_deref(), Some("A"));
        assert_eq!(
            word.source_start..word.source_end,
            TimeCode(11)..TimeCode(12)
        );
    }
    assert_eq!(
        mapped[0].project_start..mapped[0].project_end,
        TimeCode(3)..TimeCode(4)
    );
    assert_eq!(
        mapped[1].project_start..mapped[1].project_end,
        TimeCode(3)..TimeCode(5)
    );
}

#[test]
fn silence_uses_only_samples_remaining_on_each_side_of_the_split() {
    let mut document = recording();
    nudge(&mut document);
    edit(&mut document, AudioEdit::Split { at: 4_804 });
    let silences = Arc::new(AssetSilences {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        source_frames: TimeCode(100),
        threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
        window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
        spans: vec![SilenceSpan {
            source_start: TimeCode(9),
            source_end: TimeCode(13),
        }],
    });
    let mapped = |range, minimum| {
        map_timeline_silences(&document, range, TimeCode(minimum), |_| {
            Some((Arc::clone(&silences), Some(zero_offset())))
        })
        .unwrap()
    };
    let all = mapped(None, 1);
    assert_eq!(all.len(), 2);
    assert_eq!(
        all[0].source_start..all[0].source_end,
        TimeCode(10)..TimeCode(11)
    );
    assert_eq!(
        all[0].project_start..all[0].project_end,
        TimeCode(1)..TimeCode(3)
    );
    assert_eq!(
        all[1].source_start..all[1].source_end,
        TimeCode(11)..TimeCode(12)
    );
    assert_eq!(
        all[1].project_start..all[1].project_end,
        TimeCode(3)..TimeCode(5)
    );
    assert!(mapped(None, 2).is_empty());
    assert_eq!(mapped(Some(TimeCode(3)..TimeCode(4)), 1), all[1..]);
}

#[test]
fn beat_belongs_only_to_the_piece_containing_its_onset() {
    let mut document = recording();
    let beats = Arc::new(AssetBeats {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        source_frames: TimeCode(100),
        estimated_bpm_milli: 120_000,
        beats: (10..=12)
            .map(|frame| BeatMarker {
                source_frame: TimeCode(frame),
                strength_basis_points: 9_000,
            })
            .collect(),
    });
    let mapped = |doc: &Document, range| {
        map_timeline_beats(doc, range, 9_000, |_| {
            Some((Arc::clone(&beats), Some(zero_offset())))
        })
        .unwrap()
    };
    let before = mapped(&document, None);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].source_frame, TimeCode(11));
    assert_eq!(before[0].project_frame, TimeCode(2));
    nudge(&mut document);
    edit(&mut document, AudioEdit::Split { at: 4_804 });
    let after = mapped(&document, None);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].clip, document.tracks[0].clips[1].id);
    assert_eq!(after[0].project_frame, TimeCode(3));
    assert!(mapped(&document, Some(TimeCode(2)..TimeCode(3))).is_empty());
}

fn delayed_recording() -> (crate::test_support::GeneratedMedia, Document) {
    use crate::test_support::GeneratedMedia;
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "analysis-clock",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=25:d=1",
            "-itsoffset",
            "0.2",
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=if(between(t\,0.2\,0.39999)\,0.25\,0):s=48000:n=960:d=0.8",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut doc = fixture_document();
    doc.fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].path = file.path().into();
    doc.media_pool[0].duration = TimeCode(25);
    doc.duration = TimeCode(50);
    doc.tracks[0].kind = TrackKind::Audio;
    let clip = &mut doc.tracks[0].clips[0];
    clip.timeline_start = TimeCode::ZERO;
    clip.source_range = TimeCode::ZERO..TimeCode(25);
    let mut copy = clip.clone();
    copy.id = ClipId(2);
    copy.timeline_start = TimeCode(25);
    doc.tracks[0].clips.push(copy);
    edit(
        &mut doc,
        AudioEdit::Convert {
            decoded_frames: 48_000,
        },
    );

    (file, doc)
}

fn check_timeline(directory: &TempDirectory, doc: &Document) {
    let grant = crate::locator::fixture_grant();
    let _scope = crate::locator::LocatorAuthority::enter(&grant);
    let mut service =
        DerivedAnalysisService::new(directory.root(), DerivedAnalysisConfig::default()).unwrap();
    let (tx, queue) = unbounded();
    service.jobs = crate::worker::OwnedWorker::inline(tx);
    service.request_silences(doc.media_pool[0].clone(), grant.clone());
    service.request_beats(doc.media_pool[0].clone(), grant.clone());
    let mut worker = service.worker_for_test();
    for job in queue.try_iter() {
        assert!(worker.handle_scoped(job));
    }

    let _deny = crate::locator::DenyLocatorOpens::enter();
    let spans = service.timeline_silences(doc, None, TimeCode(1)).unwrap();
    assert_eq!(
        spans
            .iter()
            .map(|s| s.project_start.0..s.project_end.0)
            .collect::<Vec<_>>(),
        [0..10, 15..25, 25..30, 35..50]
    );
    let beats = service.timeline_beats(doc, None, 9_000).unwrap();
    assert_eq!(
        beats
            .iter()
            .map(|b| (b.source_frame.0, b.project_frame.0))
            .collect::<Vec<_>>(),
        [(10, 10), (5, 30)]
    );
}

#[test]
fn recording_clock_places_detected_silence_and_beats_and_reloads_the_same_results() {
    let (_file, doc) = delayed_recording();
    let directory = TempDirectory::new("energy-clock");
    check_timeline(&directory, &doc);
    check_timeline(&directory, &doc);
}

#[test]
fn recording_clock_repairs_unsealed_and_damaged_audio_caches_on_reopen() {
    let (file, doc) = delayed_recording();
    let directory = TempDirectory::new("energy-repair");
    check_timeline(&directory, &doc);
    let hash = crate::sha256_file(file.path()).unwrap();
    let root = cache_directory(directory.root()).unwrap();
    let silence = SilenceStore::new(
        root.child("silences").unwrap(),
        SilenceDetectionConfig::default(),
    );
    let beat = BeatStore::new(root.child("beats").unwrap(), BeatDetectionConfig::default());
    for path in [silence.path_for(&hash), beat.path_for(&hash)] {
        let intact: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for case in 0..6 {
            let mut entry = intact.clone();
            match case {
                0 => {
                    entry["recording"]
                        .as_object_mut()
                        .unwrap()
                        .remove("checksum")
                        .unwrap();
                }
                1 => entry["recording"]["runs"][0]["start"] = 0.into(),
                2 => entry["recording"]["runs"] = "bad".into(),
                3 => entry["recording"] = serde_json::Value::Null,
                4 => entry["recording"]["checksum"] = serde_json::Value::from([0_u8; 32].to_vec()),
                _ => {
                    entry.as_object_mut().unwrap().remove("recording").unwrap();
                }
            }
            fs::write(&path, serde_json::to_vec(&entry).unwrap()).unwrap();
            check_timeline(&directory, &doc);
            let repaired: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(repaired, intact);
        }
        fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        check_timeline(&directory, &doc);
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            std::time::UNIX_EPOCH
        );
    }
}

#[test]
fn recording_clock_preserves_measured_empty_video_and_unavailable_frame_results() {
    let directory = TempDirectory::new("energy-empty");
    let root = cache_directory(directory.root()).unwrap();
    let store = BeatStore::new(root.child("beats").unwrap(), BeatDetectionConfig::default());
    let beats = AssetBeats {
        asset: AssetId(1),
        content_sha256: "a".repeat(64),
        source_fps: Rational::new(25, 1).unwrap(),
        source_frames: TimeCode(25),
        estimated_bpm_milli: 0,
        beats: Vec::new(),
    };
    let empty = RecordingClock {
        audio: (1, (1, 1_000), 0),
        video: Some((0, (1, 1_000), 1_200)),
        runs: Vec::new(),
        checksum: [0; 32],
    }
    .bound(&beats.content_sha256);
    for clock in [Some(empty), None] {
        store.save(&beats, clock.as_ref()).unwrap();
        let (loaded, measured) = store
            .load(&beats.content_sha256, beats.source_fps, beats.source_frames)
            .unwrap()
            .unwrap();
        assert!(loaded.beats.is_empty());
        assert_eq!(measured, clock);
    }
}

#[test]
fn recording_energy_refuses_a_replacement_after_hashing() {
    use crate::test_support::{TempDirectory, wav_f32};
    crate::initialize_ffmpeg().unwrap();
    let data = TempDirectory::new("energy-replacement");
    let path = data.path("measured.wav");
    std::fs::write(&path, wav_f32(&[0.; 1_600], 16_000, 1)).unwrap();
    let content = ContentHashes::default().get(&path).unwrap();
    let replacement = data.path("different.wav");
    std::fs::write(&replacement, wav_f32(&[0.25; 1_600], 16_000, 1)).unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert!(
        decode_energy_windows(
            &path,
            &content,
            Rational::new(25, 1).unwrap(),
            TimeCode(3),
            20,
            &ExportCancellation::default(),
        )
        .is_err()
    );
}
