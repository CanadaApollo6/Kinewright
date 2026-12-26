use super::*;
use crate::test_support::GeneratedMedia;

fn gap(file: &GeneratedMedia) -> GeneratedMedia {
    GeneratedMedia::ffmpeg(
        "speech-gap",
        &[
            "-i",
            file.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            r"setts=ts=TS+gte(TS\,400)*30",
        ],
        "mkv",
    )
}

struct Hit {
    _data: TempDirectory,
    job: TranscriptJob,
    input: Input,
    worker: TranscriptWorker,
    path: PathBuf,
}

impl Hit {
    fn new(file: &GeneratedMedia) -> Self {
        let data = TempDirectory::new("clock-backfill");
        let root = cache_root(data.root(), "transcripts", CACHE_VERSION).unwrap();
        let requests = Requests::new();
        let worker = TranscriptWorker::new(data.root().into(), root, requests.clone());
        let name = data.root().join("recording.mkv");
        fs::copy(file.path(), &name).unwrap();
        let job = worker_job(&requests, &name, 1);
        let input = Input::open(&job).unwrap();
        let mut entry = stored(&input.content);
        entry.source_fps = job.asset.fps;
        entry.source_frames = job.asset.duration;
        entry.identity = job.recipe.identity.clone();
        entry.language = None;
        entry.audio_stream = 1;
        entry.recognition.words[0].start_us = 0;
        entry.recognition.words[0].end_us = 160_000;
        let path = worker.store.path_for(
            &entry.content_sha256,
            &entry.identity,
            entry.source_fps,
            entry.source_frames,
            None,
        );
        worker.store.save(&entry, &job.cancellation).unwrap();
        Self {
            _data: data,
            input,
            job,
            worker,
            path,
        }
    }

    fn load(&self) -> StoredTranscript {
        self.worker
            .store
            .load(
                &self.input.content,
                &self.job.recipe.identity,
                self.job.asset.fps,
                self.job.asset.duration,
                None,
            )
            .unwrap()
            .unwrap()
    }
}

#[test]
fn replacement_after_hashing_cannot_supply_timing_for_the_old_digest() {
    let original = recording::movie(false);
    let replacement = gap(&original);
    let hit = Hit::new(&original);
    let cached = hit.load();
    let old = fs::read(&hit.path).unwrap();
    let other = hit.job.asset.path.with_extension("replacement.mkv");
    fs::copy(replacement.path(), &other).unwrap();
    fs::rename(other, &hit.job.asset.path).unwrap();
    // Even a temporary replacement between checks must not reach the decoder.
    let replay = timing::replay(&hit.job, &hit.input, None).unwrap().unwrap();
    assert_eq!(replay.runs.len(), 1);
    let result = hit.worker.restore(&hit.job, &hit.input, cached, None);
    assert!(
        fs::read(&hit.path).unwrap() == old,
        "cached a different recording's gap"
    );
    assert!(result.is_err());
    assert!(
        hit.worker
            .requests
            .timeline_words(&hit.job.asset.path)
            .is_none()
    );
}

#[test]
fn deleting_a_run_does_not_certify_a_prefix_as_silence() {
    let shifted = gap(&recording::movie(false));
    let hit = Hit::new(&shifted);
    hit.worker
        .restore(&hit.job, &hit.input, hit.load(), None)
        .unwrap();
    assert_eq!(hit.load().recording_v1.unwrap().runs.len(), 2);
    let intact: serde_json::Value = serde_json::from_slice(&fs::read(&hit.path).unwrap()).unwrap();
    for change in 0..7 {
        let mut entry = intact.clone();
        let map = &mut entry["recording_v1"];
        match change {
            0 | 1 => {
                map["runs"].as_array_mut().unwrap().remove(change);
            }
            2 => map["runs"][0]["start"] = 9_601.into(),
            3 => map["audio"][2] = 201.into(),
            4 => {
                map.as_object_mut().unwrap().remove("checksum");
            }
            5 => {
                map["runs"][0].as_object_mut().unwrap().remove("stream");
            }
            _ => map["checksum"] = "bad".into(),
        }
        fs::write(&hit.path, serde_json::to_vec(&entry).unwrap()).unwrap();
        let loaded = hit.load();
        assert_eq!(loaded.recognition.words.len(), 1);
        assert!(loaded.recording_v1.is_none());
    }
}

#[test]
fn an_optional_timing_write_failure_preserves_cached_words() {
    let hit = Hit::new(&recording::movie(false));
    let cached = hit.load();
    fs::rename(&hit.path, hit.path.with_extension("old")).unwrap();
    // Replacing a directory by a cache file fails even for a privileged user.
    fs::create_dir(&hit.path).unwrap();
    hit.worker
        .restore(&hit.job, &hit.input, cached, None)
        .unwrap();
    let words = hit
        .worker
        .requests
        .timeline_words(&hit.job.asset.path)
        .unwrap();
    assert_eq!(words.frames.words[0].text, "Um,");
    assert!(matches!(words.timing, WordTiming::Recognized(Some(_))));
}

#[test]
fn pre_picture_only_recognition_does_not_hide_other_placements() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "before-picture",
        &[
            "-itsoffset",
            "1.2",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=25:d=1",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=2.2",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let hit = Hit::new(&file);
    let doc = recording::mixed(&file, 1..17_280);
    hit.worker
        .restore(&hit.job, &hit.input, hit.load(), None)
        .unwrap();
    let clock = hit.load().recording_v1.expect("the prefix was measured");
    assert!(clock.runs.is_empty());
    let words = map_timeline_words(&doc, None, |_| {
        hit.worker.requests.timeline_words(&hit.job.asset.path)
    })
    .unwrap();
    assert_eq!(words.len(), 1);
    assert_eq!(words[0].clip, ClipId(10));
}

#[test]
fn cancellation_and_revoked_authority_block_backfill_publication() {
    let file = recording::movie(false);
    let hit = Hit::new(&file);
    let cached = hit.load();
    hit.job.cancellation.cancel();
    assert_eq!(
        hit.worker.restore(&hit.job, &hit.input, cached, None),
        Err(MediaError::Cancelled)
    );
    assert!(hit.load().recording_v1.is_none());
    assert!(
        hit.worker
            .requests
            .timeline_words(&hit.job.asset.path)
            .is_none()
    );

    let mut hit = Hit::new(&file);
    let origin = kinewright_core::MediaSourceOrigin::new_project();
    let authority = crate::owned_io::ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "transcript".into(),
        Arc::new(|| Ok(())),
    );
    hit.job.source = Some(
        crate::audio::packet_index::tests::certify(
            file.path(),
            Arc::new(|_| Ok(Arc::new(()) as crate::owned_io::LifetimeGuard)),
        )
        .with_read_authority(authority)
        .unwrap()
        .with_selected_streams(Some(0), Some(1))
        .unwrap(),
    );
    hit.job.asset.source_fingerprint = crate::sha256::source_fingerprint(file.path()).unwrap();
    let cached = hit.load();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let input = Input::open(&hit.job).unwrap();
    hit.job.asset.source_fingerprint.content_sha256 = Some("0".repeat(64));
    assert!(matches!(
        Input::open(&hit.job),
        Err(MediaError::MediaAdmissionRequired)
    ));
    hit.job.asset.source_fingerprint.content_sha256 = Some(input.content.clone());
    origin.revoke_legacy_media();
    assert!(hit.worker.restore(&hit.job, &input, cached, None).is_err());
    assert!(hit.load().recording_v1.is_none());
    assert!(
        hit.worker
            .requests
            .timeline_words(&hit.job.asset.path)
            .is_none()
    );
}

#[test]
fn an_unavailable_recording_clock_cannot_authorize_partial_captions() {
    let file = recording::movie(false);
    let hit = Hit::new(&file);
    let doc = recording::mixed(&file, 9_600..17_280);
    let mut cached = hit.load();
    cached.audio_stream += 1;
    hit.worker
        .restore(&hit.job, &hit.input, cached, None)
        .unwrap();
    let query = |range| {
        map_timeline_words(&doc, range, |_| {
            hit.worker.requests.timeline_words(&hit.job.asset.path)
        })
    };
    let frames = query(Some(TimeCode(25)..TimeCode(50))).unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].clip, ClipId(10));
    assert!(matches!(query(None), Err(MediaError::Backend(_))));

    let mut service = TranscriptService::new(hit._data.root().into()).unwrap();
    service.requests = hit.worker.requests.clone();
    let mut placements = doc;
    placements.media_pool[0]
        .path
        .clone_from(&hit.job.asset.path);
    let TranscriptStatus::Ready(words) = service.status(&hit.job.asset.path) else {
        panic!("frame transcript must remain available");
    };
    for selected in [Some(ClipId(10)), None] {
        assert_eq!(
            service
                .selected_word(&placements, &words, 0, selected)
                .unwrap(),
            Some(TimeCode(25))
        );
    }
    placements.tracks[0].clips.pop();
    assert_eq!(
        service.selected_word(&placements, &words, 0, None).unwrap(),
        None
    );
}

#[test]
fn changed_wav_cannot_publish_a_profile_under_the_original_digest() {
    use crate::sound_profile::{ProfileIdentity, SoundMeasurement, SoundProfileCache};
    use crate::test_support::wav_f32;
    crate::initialize_ffmpeg().unwrap();
    let data = TempDirectory::new("changed-wav");
    let path = data.path("source.wav");
    let original = wav_f32(&[0.125; 3_200], 16_000, 1);
    let changed = wav_f32(&[0.5; 3_200], 16_000, 1);
    fs::write(&path, &original).unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let requests = Requests::new();
    let mut job = worker_job(&requests, &path, 1);
    job.asset.source_fingerprint = crate::source_fingerprint(&path).unwrap();
    let key = ProfileIdentity::new(&job.asset.source_fingerprint, 0).unwrap();
    let cache = SoundProfileCache::new(data.root()).unwrap();
    let worker = TranscriptWorker::new(
        data.root().into(),
        cache_root(data.root(), "transcripts", CACHE_VERSION).unwrap(),
        requests,
    );
    let input = Input::open(&job).unwrap();
    let target = || {
        worker
            .profile_target(&job.asset, &input.content, &input.path, None)
            .unwrap()
            .unwrap()
    };
    let fresh_target = target();
    let replay_target = target();
    let recognized = recognizer::queue::measurement_tests::recognize_fixture(
        &input.path,
        &job.cancellation,
        &job.recipe.identity,
        || fs::write(&path, &changed).unwrap(),
    )
    .unwrap();
    assert!(recognized.recording.is_some());
    assert!(recognized.profile.is_some());
    assert!(
        worker
            .finish_recognition(&job, &input, 0, Some(fresh_target), Ok(recognized))
            .is_err()
    );
    assert!(
        cache.load(&key).unwrap().is_none(),
        "published before verifying the decoded WAV"
    );
    assert!(timing::replay(&job, &input, Some(replay_target)).is_err());
    fs::write(&path, &original).unwrap();
    assert!(cache.load(&key).unwrap().is_none());

    let input = Input::open(&job).unwrap();
    let recognize = || {
        let target = worker
            .profile_target(&job.asset, &input.content, &input.path, None)
            .unwrap();
        let recognized = recognizer::queue::measurement_tests::recognize_fixture(
            &input.path,
            &job.cancellation,
            &job.recipe.identity,
            || {},
        )
        .unwrap();
        (target, recognized)
    };
    let (pending, recognized) = recognize();
    let cancelled = worker_job(&Requests::new(), &path, 2);
    cancelled.cancellation.cancel();
    assert_eq!(
        worker.finish_recognition(&cancelled, &input, 0, pending, Ok(recognized)),
        Err(MediaError::Cancelled)
    );
    assert!(cache.load(&key).unwrap().is_none());
    let (pending, recognized) = recognize();
    worker
        .finish_recognition(&job, &input, 0, pending, Ok(recognized))
        .unwrap();
    let Some(SoundMeasurement::Measured { profile }) = cache.load(&key).unwrap() else {
        panic!("verified recognition must publish the profile")
    };
    assert_eq!(profile.duration_micros(), 200_000);
    assert_eq!(profile.len(), 20);
    assert!(
        profile
            .hops()
            .all(|hop| (hop.rms_dbfs_hundredths + 1806).abs() <= 1)
    );
}
