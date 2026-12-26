use super::*;
use crate::test_support::GeneratedMedia;
use kinewright_core::{AudioEdit, Operation, caption_cues, dialogue::Word};

pub(super) fn movie(early: bool) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "speech-clock",
        &[
            "-itsoffset",
            if early { "0.2" } else { "0" },
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=25:d=1",
            "-itsoffset",
            if early { "0" } else { "0.2" },
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=0.6",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    )
}

pub(super) fn mixed(file: &GeneratedMedia, source: Range<u64>) -> Document {
    let fps = Rational::new(25, 1).unwrap();
    let mut doc = fixture_document(fps);
    doc.media_pool[0].path = file.path().into();
    doc.media_pool[0].duration = TimeCode(25);
    doc.fps = fps;
    doc.tracks[0].kind = TrackKind::Audio;
    let clip = &mut doc.tracks[0].clips[0];
    clip.source_range = TimeCode::ZERO..TimeCode(25);
    clip.timeline_start = TimeCode::ZERO;
    let mut frame = clip.clone();
    frame.id = ClipId(10);
    frame.timeline_start = TimeCode(25);
    doc.tracks[0].clips.push(frame);
    doc.duration = TimeCode(50);
    let decoded_frames =
        crate::audio::decoded_audio_frames(file.path(), &ExportCancellation::default()).unwrap();
    for edit in [
        AudioEdit::Convert { decoded_frames },
        AudioEdit::Trim { source },
    ] {
        Operation::EditSampleAudio {
            clip: ClipId(9),
            edit,
        }
        .apply(&mut doc)
        .unwrap();
    }
    doc.validate().unwrap();
    doc
}

fn cached_service(doc: &Document, words: &[Word]) -> (TempDirectory, TranscriptService) {
    let data = TempDirectory::new("recording-transcript");
    let service = TranscriptService::new(data.root().into()).unwrap();
    let asset = &doc.media_pool[0];
    let mut job = worker_job(&service.requests, &asset.path, asset.id.0);
    job.asset = asset.clone();
    test_store_source_transcript(
        data.root(),
        &sha256_file(&asset.path).unwrap(),
        asset.fps,
        asset.duration,
        crate::sound_profile::audio_stream(&asset.path).unwrap(),
        words,
    )
    .unwrap();
    let content = sha256_file(&asset.path).unwrap();
    let load = || {
        stored_source_transcript(data.root(), &content, asset.fps, asset.duration)
            .unwrap()
            .unwrap()
    };
    assert!(load().recording.is_none());
    let mut worker = TranscriptWorker::new(
        data.root().into(),
        service.root.clone(),
        service.requests.clone(),
    );
    let (arrived, _) = crossbeam_channel::bounded(1);
    let (_, released) = crossbeam_channel::bounded(1);
    *worker.inference_gate.lock().unwrap() = Some((arrived, released));
    worker.transcribe_asset(&job).unwrap();
    let stored = load();
    assert_eq!(stored.words, words);
    assert!(stored.recording.unwrap().runs().len() > 0);
    (data, service)
}

fn cached_words(doc: &Document, words: &[Word]) -> Vec<TimelineTranscriptWord> {
    let (_data, service) = cached_service(doc, words);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    service.timeline_words(doc, None).unwrap()
}

#[test]
fn recording_clock_keeps_delayed_speech_after_trim_and_frame_captions() {
    let file = movie(false);
    let doc = mixed(&file, 9_600..17_280);
    let settings =
        kinewright_core::output_review_default_settings(&doc, ExportCancellation::default());
    let mix = crate::export::mix_audio(&doc, &settings).unwrap();
    assert!(mix[..2 * 9_600].iter().all(|&x| x == 0.));
    assert!(
        mix[2 * 9_600..2 * 17_280]
            .as_chunks::<2>()
            .0
            .iter()
            .all(|p| p.map(f32::to_bits) == [0.25_f32, -0.25].map(f32::to_bits))
    );
    let words = cached_words(
        &doc,
        &[Word {
            text: "here".into(),
            start_micros: 0,
            end_micros: 160_000,
        }],
    );
    assert_eq!(
        words
            .iter()
            .map(|w| (w.clip, w.project_start.0..w.project_end.0))
            .collect::<Vec<_>>(),
        [(ClipId(9), 5..9), (ClipId(10), 25..29)]
    );
    let cues = caption_cues(&words, doc.fps);
    assert_eq!(cues[0].start, TimeCode(5));
    assert_eq!(cues[1].start, TimeCode(25));
}

fn spoken(start_micros: u64, end_micros: u64) -> Word {
    Word {
        text: "yes".into(),
        start_micros,
        end_micros,
    }
}

#[test]
fn recording_clock_excludes_the_audio_before_picture_and_keeps_exact_edges() {
    let file = movie(true);
    let doc = mixed(&file, 1..1_921);
    let words = cached_words(
        &doc,
        &[
            spoken(0, 160_000),
            spoken(200_000, 240_000),
            spoken(240_100, 300_000),
        ],
    );
    assert_eq!(
        words.iter().filter(|word| word.clip == ClipId(10)).count(),
        3
    );
    let sample = words
        .iter()
        .filter(|word| word.clip == ClipId(9))
        .collect::<Vec<_>>();
    assert_eq!(sample.len(), 1);
    assert_eq!(
        sample[0].project_start..sample[0].project_end,
        TimeCode(0)..TimeCode(1)
    );
}

#[test]
fn recording_clock_counts_holes_but_ignores_jitter() {
    let file = movie(false);
    for (offset, start) in [(30, 20_640), (10, 19_200)] {
        let shifted = GeneratedMedia::ffmpeg(
            "speech-gap",
            &[
                "-i",
                file.path().to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:a",
                &format!("setts=ts=TS+gte(TS\\,400)*{offset}"),
            ],
            "mkv",
        );
        let doc = mixed(&shifted, 19_200..28_800);
        let words = cached_words(&doc, &[spoken(200_000, 360_000)]);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].project_start, TimeCode(10));
        assert_eq!(
            words[0].project_end,
            if offset == 30 {
                TimeCode(15)
            } else {
                TimeCode(14)
            }
        );
        assert_eq!(words[1].project_start, TimeCode(30));
        if offset == 30 {
            let hole = mixed(&shifted, 19_200..start);
            let crossing = cached_words(&hole, &[spoken(160_000, 280_000)]);
            assert_eq!(crossing.len(), 1);
            assert_eq!(crossing[0].clip, ClipId(10));
        }
    }
}

#[test]
fn recording_clock_replay_uses_certified_streams_and_honors_cancellation() {
    let file = movie(false);
    let source = crate::audio::packet_index::tests::certify(
        file.path(),
        Arc::new(|_| Ok(Arc::new(()) as crate::owned_io::LifetimeGuard)),
    )
    .with_selected_streams(Some(0), Some(1))
    .unwrap();
    let requests = Requests::new();
    let mut job = worker_job(&requests, Path::new("never-open-this.mkv"), 1);
    job.asset.source_fingerprint = crate::sha256::source_fingerprint(file.path()).unwrap();
    job.source = Some(source);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let input = Input::open(&job).unwrap();
    let timing = timing::replay(&job, &input, None).unwrap().unwrap();
    assert_eq!(timing.audio, (1, (1, 1000), 200));
    assert_eq!(timing.video, Some((0, (1, 1000), 0)));
    assert_eq!(timing.runs[0].start, 9_600);
    job.cancellation.cancel();
    assert_eq!(
        timing::replay(&job, &input, None),
        Err(MediaError::Cancelled)
    );
}

#[test]
fn invalid_recording_tables_do_not_certify_sample_speech_or_discard_frame_words() {
    use crate::audio::analysis_clock::Run;
    let data = TempDirectory::new("recording-table");
    let store = TranscriptStore::new(CacheDirectory::new(data.root(), Path::new("")).unwrap());
    let mut entry = stored("bad-clock");
    for runs in [
        vec![Run {
            stream: 0..12,
            start: u64::MAX,
        }],
        vec![
            Run {
                stream: 0..12,
                start: 9,
            },
            Run {
                stream: 12..24,
                start: 16,
            },
        ],
        (0..4097)
            .map(|i| Run {
                stream: i..i + 1,
                start: i * 2,
            })
            .collect(),
    ] {
        entry.recording_v1 = Some(
            RecordingClock {
                audio: (entry.audio_stream, (1, 48_000), 0),
                video: None,
                runs,
                checksum: [0; 32],
            }
            .bound(&entry.content_sha256),
        );
        store.save(&entry, &ExportCancellation::default()).unwrap();
        let hit = store
            .load(
                &entry.content_sha256,
                &entry.identity,
                entry.source_fps,
                entry.source_frames,
                entry.language.as_deref(),
            )
            .unwrap()
            .unwrap();
        assert!(hit.recording_v1.is_none());
        assert_eq!(hit.recognition, entry.recognition);
    }
}

#[test]
fn selected_word_projects_only_the_live_ordinal_even_for_repeated_text() {
    let file = movie(false);
    let doc = mixed(&file, 9_600..26_880);
    let trimmed = mixed(&file, 19_200..26_880);
    let (_data, service) = cached_service(&doc, &[spoken(0, 160_000), spoken(200_000, 360_000)]);
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let TranscriptStatus::Ready(live) = service.status(file.path()) else {
        panic!("missing fixture transcript");
    };
    let seek = |index, selected| service.selected_word(&doc, &live, index, selected).unwrap();
    assert_eq!(seek(0, Some(ClipId(9))), Some(TimeCode(5)));
    assert_eq!(seek(1, Some(ClipId(9))), Some(TimeCode(10)));
    assert_eq!(seek(1, Some(ClipId(10))), Some(TimeCode(30)));
    assert_eq!(seek(1, None), Some(TimeCode(10)));
    assert_eq!(seek(2, None), None);
    assert_eq!(
        service
            .selected_word(&trimmed, &live, 0, Some(ClipId(9)))
            .unwrap(),
        Some(TimeCode(25))
    );
    service.register(file.path(), live.as_ref().clone());
    assert_eq!(seek(1, Some(ClipId(9))), None);
}

#[test]
fn a_replaced_fingerprint_does_not_reuse_the_same_paths_live_words() {
    let file = movie(false);
    let mut doc = mixed(&file, 9_600..26_880);
    let (_data, service) = cached_service(&doc, &[spoken(0, 160_000)]);
    let TranscriptStatus::Ready(live) = service.status(file.path()) else {
        panic!("missing fixture transcript");
    };
    let _deny = crate::locator::DenyLocatorOpens::enter();
    doc.media_pool[0].source_fingerprint = kinewright_core::MediaSourceFingerprint {
        content_sha256: Some(live.content_sha256.clone()),
        byte_len: Some(std::fs::metadata(file.path()).unwrap().len()),
    };
    let seek = |doc: &Document| {
        service
            .selected_word(doc, &live, 0, Some(ClipId(9)))
            .unwrap()
    };
    assert_eq!(seek(&doc), Some(TimeCode(5)));
    assert_eq!(service.timeline_words(&doc, None).unwrap().len(), 2);
    doc.media_pool[0].source_fingerprint.content_sha256 = Some("f".repeat(64));
    assert_eq!(seek(&doc), None);
    assert!(service.timeline_words(&doc, None).is_err());
}

#[test]
fn an_authored_word_still_belongs_to_the_imported_recording() {
    let file = movie(false);
    let mut doc = mixed(&file, 9_600..26_880);
    let (_data, service) = cached_service(&doc, &[spoken(200_000, 360_000)]);
    let TranscriptStatus::Ready(transcript) = service.status(file.path()) else {
        panic!("missing fixture transcript");
    };
    service.register(file.path(), transcript.as_ref().clone());
    let TranscriptStatus::Ready(words) = service.status(file.path()) else {
        panic!("missing registered transcript");
    };
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let seek = |doc: &Document| {
        service
            .selected_word(doc, &words, 0, Some(ClipId(10)))
            .unwrap()
    };
    doc.media_pool[0].source_fingerprint.content_sha256 = Some(words.content_sha256.clone());
    assert_eq!(seek(&doc), Some(TimeCode(30)));
    assert_eq!(service.timeline_words(&doc, None).unwrap().len(), 2);
    doc.media_pool[0].source_fingerprint.content_sha256 = Some("f".repeat(64));
    assert_eq!(seek(&doc), None);
    assert!(service.timeline_words(&doc, None).is_err());
}
