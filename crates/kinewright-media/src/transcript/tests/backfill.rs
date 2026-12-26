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
        let mut entry = stored(&job.content_sha256().unwrap());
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
            job,
            worker,
            path,
        }
    }

    fn load(&self) -> StoredTranscript {
        self.worker
            .store
            .load(
                &self.job.content_sha256().unwrap(),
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
    let result = hit.worker.restore(&hit.job, cached, None);
    assert!(
        fs::read(&hit.path).unwrap() == old,
        "cached a different recording's gap"
    );
    assert!(result.is_err());
}

#[test]
fn deleting_a_run_does_not_certify_a_prefix_as_silence() {
    let shifted = gap(&recording::movie(false));
    let hit = Hit::new(&shifted);
    hit.worker.restore(&hit.job, hit.load(), None).unwrap();
    assert_eq!(hit.load().recording_v1.unwrap().runs.len(), 2);
    let mut entry: serde_json::Value =
        serde_json::from_slice(&fs::read(&hit.path).unwrap()).unwrap();
    entry["recording_v1"]["runs"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    fs::write(&hit.path, serde_json::to_vec(&entry).unwrap()).unwrap();
    let loaded = hit.load();
    assert_eq!(loaded.recognition.words.len(), 1);
    assert!(loaded.recording_v1.is_none());
}

#[test]
fn an_optional_timing_write_failure_preserves_cached_words() {
    let hit = Hit::new(&recording::movie(false));
    let cached = hit.load();
    fs::rename(&hit.path, hit.path.with_extension("old")).unwrap();
    // Replacing a directory by a cache file fails even for a privileged user.
    fs::create_dir(&hit.path).unwrap();
    hit.worker.restore(&hit.job, cached, None).unwrap();
    let words = hit
        .worker
        .requests
        .timeline_words(&hit.job.asset.path)
        .unwrap();
    assert_eq!(words.frames.words[0].text, "Um,");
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
    hit.worker.restore(&hit.job, hit.load(), None).unwrap();
    assert!(hit.load().recording_v1.is_none());
    let words = map_timeline_words(&doc, None, |_| {
        hit.worker.requests.timeline_words(&hit.job.asset.path)
    })
    .unwrap();
    assert_eq!(words.len(), 1);
    assert_eq!(words[0].clip, ClipId(10));
}
