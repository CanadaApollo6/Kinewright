use std::{fs, os::unix::fs::MetadataExt, path::Path};

use kinewright_core::{
    Analysis, AssetId, Document, MediaAsset, Operation, ProbeObserver, RelinkCandidate,
};

pub(super) fn missing(asset: &MediaAsset) -> bool {
    if asset.remote_locator.is_some() || asset.path.as_os_str().is_empty() {
        return true;
    }
    let Ok(meta) = fs::metadata(&asset.path) else {
        return true;
    };
    !meta.is_file()
        || asset
            .source_fingerprint
            .byte_len
            .is_some_and(|len| meta.len() != len)
}

pub(super) fn plan(
    doc: &Document,
    asset_id: AssetId,
    selected: &Path,
    media: &dyn Analysis,
    observer: &dyn ProbeObserver,
) -> Result<Vec<Operation>, String> {
    if observer.cancelled() {
        return Err("Relink cancelled".into());
    }
    if doc.asset(asset_id).is_none() {
        return Err(format!("Missing asset {}", asset_id.0));
    }
    let path = selected
        .canonicalize()
        .map_err(|e| format!("{}: {e}", selected.display()))?;
    let name = path.to_str().ok_or("The file path is not valid UTF-8")?;
    let stamp = || {
        let m = path.metadata().map_err(|e| format!("{name}: {e}"))?;
        if !m.is_file() {
            return Err(format!("Not a regular file: {name}"));
        }
        Ok((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
    };
    let before = stamp()?;
    let probed = media
        .probe_observed(&path, observer)
        .map_err(|e| e.to_string())?;
    if stamp()? != before || probed.path != path || !probed.source_fingerprint.is_verified() {
        return Err(format!("Could not verify {name}"));
    }
    let operation = Operation::RelinkAsset {
        asset: asset_id,
        candidate: RelinkCandidate {
            path: path.clone(),
            fingerprint: probed.source_fingerprint,
            kind: probed.kind,
            fps: probed.fps,
            duration: probed.duration,
            resolution: probed.resolution,
        },
        allow_unverified_source: false,
    };
    let mut candidate = doc.clone();
    operation
        .apply_to_unpublished(&mut candidate)
        .map_err(|e| format!("{name}: {e}"))?;
    Ok(vec![operation])
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::symlink,
        path::PathBuf,
        process::Command as ProcessCommand,
        sync::{Arc, Mutex},
        thread,
    };

    use kinewright_core::{
        Command, ImportRecord, InterchangeFormat, MediaCounts, MediaError, MediaKind,
        MediaSourceFingerprint, MediaSourceOrigin, OpError, Rational, RefusedMedia, RemoteLocator,
        TimeCode,
        undo::{History, RetentionPolicy, RoleBounds},
    };
    use kinewright_media::{FfmpegMediaEngine, GpuContext, SessionMedia};

    use super::*;
    use crate::import::Import;

    type ProbeReply = Box<dyn FnOnce(&Path) -> Result<MediaAsset, MediaError> + Send>;

    struct StubAnalysis {
        reply: Mutex<Option<ProbeReply>>,
    }

    impl StubAnalysis {
        fn new(f: impl FnOnce(&Path) -> Result<MediaAsset, MediaError> + Send + 'static) -> Self {
            Self {
                reply: Mutex::new(Some(Box::new(f))),
            }
        }

        fn returning(asset: MediaAsset) -> Self {
            Self::new(move |_| Ok(asset))
        }
    }

    impl Analysis for StubAnalysis {
        fn probe(&self, path: &Path) -> Result<MediaAsset, MediaError> {
            let f = self.reply.lock().unwrap().take().unwrap();
            f(path)
        }
        fn thumbnail_at(
            &self,
            t: TimeCode,
            max_w: u32,
        ) -> Result<kinewright_core::RgbaImage, MediaError> {
            RefusedMedia.thumbnail_at(t, max_w)
        }
        fn request_transcription(&self, asset: MediaAsset) {
            RefusedMedia.request_transcription(asset);
        }
        fn transcript_status(&self, asset: &MediaAsset) -> kinewright_core::TranscriptStatus {
            RefusedMedia.transcript_status(asset)
        }
        fn timeline_transcript(
            &self,
            doc: &Document,
            range: Option<std::ops::Range<TimeCode>>,
        ) -> Result<Vec<kinewright_core::TimelineTranscriptWord>, MediaError> {
            RefusedMedia.timeline_transcript(doc, range)
        }
        fn request_silence_detection(&self, asset: MediaAsset) {
            RefusedMedia.request_silence_detection(asset);
        }
        fn silence_status(&self, asset: &MediaAsset) -> kinewright_core::SilenceStatus {
            RefusedMedia.silence_status(asset)
        }
        fn timeline_silences(
            &self,
            doc: &Document,
            range: Option<std::ops::Range<TimeCode>>,
            min_len: TimeCode,
        ) -> Result<Vec<kinewright_core::TimelineSilenceSpan>, MediaError> {
            RefusedMedia.timeline_silences(doc, range, min_len)
        }
        fn request_scene_detection(&self, asset: MediaAsset) {
            RefusedMedia.request_scene_detection(asset);
        }
        fn scene_status(&self, asset: &MediaAsset) -> kinewright_core::SceneStatus {
            RefusedMedia.scene_status(asset)
        }
        fn timeline_scene_changes(
            &self,
            doc: &Document,
            range: Option<std::ops::Range<TimeCode>>,
            threshold: u16,
        ) -> Result<Vec<kinewright_core::TimelineSceneChange>, MediaError> {
            RefusedMedia.timeline_scene_changes(doc, range, threshold)
        }
        fn request_waveform(&self, asset: MediaAsset, generation: u64) -> bool {
            RefusedMedia.request_waveform(asset, generation)
        }
        fn request_thumbnail(
            &self,
            asset: MediaAsset,
            source_at: TimeCode,
            max_width: u32,
            generation: u64,
        ) -> bool {
            RefusedMedia.request_thumbnail(asset, source_at, max_width, generation)
        }
        fn visual_asset_results(
            &self,
        ) -> crossbeam_channel::Receiver<kinewright_core::VisualAssetResult> {
            RefusedMedia.visual_asset_results()
        }
    }

    struct Cancelled;

    impl ProbeObserver for Cancelled {
        fn observe(&self, _: kinewright_core::ProbeEvent) -> bool {
            false
        }

        fn cancelled(&self) -> bool {
            true
        }
    }

    fn studio() -> (Arc<SessionMedia>, MediaSourceOrigin, tempfile::TempDir) {
        let gpu = GpuContext::headless(true).unwrap();
        assert_eq!(gpu.device.adapter_info().device_type, wgpu::DeviceType::Cpu);
        let cache = tempfile::tempdir().unwrap();
        let engine =
            FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, cache.path().into()).unwrap();
        let origin = MediaSourceOrigin::new_project();
        let live = Arc::new(crate::ingest::project());
        let media = Arc::new(engine).legacy_media(origin.legacy_media().unwrap(), live);
        (media, origin, cache)
    }

    fn wav(sample_count: usize, amplitude: i16) -> Vec<u8> {
        let rate: u32 = 48_000;
        let data_len = (sample_count * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..sample_count {
            let sample = if i % 64 < 32 { amplitude } else { -amplitude };
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn verified_doc(path: PathBuf, byte_len: u64) -> Document {
        let mut doc = crate::cut::tests::linked();
        let asset = &mut doc.media_pool[0];
        asset.path = path;
        asset.source_fingerprint = MediaSourceFingerprint {
            content_sha256: Some("ab".repeat(32)),
            byte_len: Some(byte_len),
        };
        doc
    }

    fn mkfifo(path: &Path) {
        let status = ProcessCommand::new("mkfifo").arg(path).status().unwrap();
        assert!(status.success());
    }

    fn finish_import(job: Import) -> Result<Vec<Operation>, String> {
        while !job.finished() {
            thread::yield_now();
        }
        job.finish().unwrap()
    }

    #[test]
    fn missing_checks_existence_file_type_remote_and_byte_length() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("take.bin");
        fs::write(&file, b"abcdef").unwrap();
        let link = dir.path().join("link.bin");
        symlink(&file, &link).unwrap();
        let broken = dir.path().join("broken.bin");
        symlink(dir.path().join("gone.bin"), &broken).unwrap();
        let subdir = dir.path().join("dir");
        fs::create_dir(&subdir).unwrap();
        let dir_link = dir.path().join("dir-link");
        symlink(&subdir, &dir_link).unwrap();
        let fifo = dir.path().join("pipe");
        mkfifo(&fifo);

        let mut asset = verified_doc(file.clone(), 6).media_pool.remove(0);
        assert!(!missing(&asset));

        asset.path = link;
        assert!(!missing(&asset));

        asset.path = file.clone();
        asset.source_fingerprint.byte_len = None;
        asset.source_fingerprint.content_sha256 = None;
        assert!(!missing(&asset));

        asset.source_fingerprint = MediaSourceFingerprint {
            content_sha256: Some("ab".repeat(32)),
            byte_len: Some(7),
        };
        assert!(missing(&asset));

        asset.source_fingerprint.byte_len = Some(6);
        asset.path = dir.path().join("gone.bin");
        assert!(missing(&asset));

        asset.path = PathBuf::new();
        assert!(missing(&asset));

        asset.path = file;
        asset.remote_locator = Some(RemoteLocator::new("file://server/take.bin".into()));
        assert!(missing(&asset));

        asset.remote_locator = None;
        asset.path = PathBuf::new();
        asset.remote_locator = Some(RemoteLocator::new("file://server/take.bin".into()));
        assert!(missing(&asset));

        asset.remote_locator = None;
        for bad in [subdir, dir_link, broken, fifo] {
            asset.path = bad;
            assert!(missing(&asset));
        }
    }

    #[test]
    fn real_probe_relinks_exact_source_and_refuses_other_media() {
        let (media, _origin, _cache) = studio();
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.wav");
        let moved = dir.path().join("moved.wav");
        let same_len = dir.path().join("same_len.wav");
        let longer = dir.path().join("longer.wav");
        let alias = dir.path().join("alias.wav");
        let bytes = wav(24_000, 12_000);
        fs::write(&original, &bytes).unwrap();
        fs::write(&moved, &bytes).unwrap();
        fs::write(&same_len, wav(24_000, 6_000)).unwrap();
        fs::write(&longer, wav(48_000, 12_000)).unwrap();
        symlink(&moved, &alias).unwrap();

        let empty = Arc::new(crate::ingest::project());
        let imported = finish_import(
            Import::begin(media.clone(), empty.clone(), vec![original.clone()]).unwrap(),
        )
        .unwrap();
        let mut history = History::new(empty, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        history.execute(Command::DoBatch(imported)).unwrap();
        let doc = history.document().clone();
        let before = doc.media_pool[0].clone();
        let original_id = before.id;
        assert!(!missing(&before));

        fs::remove_file(&original).unwrap();
        assert!(missing(&before));

        let mut same_len_asset = before.clone();
        same_len_asset.path = same_len.clone();
        assert!(!missing(&same_len_asset));

        let mut longer_asset = before.clone();
        longer_asset.path = longer.clone();
        assert!(missing(&longer_asset));

        let mismatch = finish_import(
            Import::relink(media.clone(), doc.clone(), original_id, same_len).unwrap(),
        )
        .unwrap_err();
        assert!(mismatch.contains("fingerprint"), "{mismatch}");

        let wrong_duration =
            finish_import(Import::relink(media.clone(), doc.clone(), original_id, longer).unwrap())
                .unwrap_err();
        assert!(wrong_duration.contains("duration"), "{wrong_duration}");

        let ops =
            finish_import(Import::relink(media.clone(), doc, original_id, alias).unwrap()).unwrap();
        assert_eq!(ops.len(), 1);
        let canonical = moved.canonicalize().unwrap();
        assert!(matches!(
            &ops[0],
            Operation::RelinkAsset {
                asset,
                candidate,
                allow_unverified_source: false,
            } if *asset == original_id
                && candidate.path == canonical
                && candidate.fingerprint == before.source_fingerprint
                && candidate.kind == before.kind
                && candidate.fps == before.fps
                && candidate.duration == before.duration
                && candidate.resolution == before.resolution
        ));

        history.execute(Command::DoBatch(ops)).unwrap();
        let after = &history.document().media_pool[0];
        history.document().validate().unwrap();
        assert_eq!(after.id, before.id);
        assert_eq!(after.name, before.name);
        assert_eq!(after.path, canonical);
        assert_eq!(after.source_fingerprint, before.source_fingerprint);
        assert_eq!(after.kind, before.kind);
        assert_eq!(after.fps, before.fps);
        assert_eq!(after.duration, before.duration);
        assert_eq!(after.resolution, before.resolution);
        assert_eq!(after.color_description, before.color_description);
        assert_eq!(after.assumed_from, before.assumed_from);
        assert!(!missing(after));

        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().media_pool[0].path, original);
        assert!(missing(&history.document().media_pool[0]));

        history.execute(Command::Redo).unwrap();
        assert_eq!(history.document().media_pool[0].path, canonical);

        fs::write(&original, &bytes).unwrap();
        let same_path = finish_import(
            Import::relink(
                media.clone(),
                history.document().clone(),
                original_id,
                original.clone(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(same_path.len(), 1);
        history.execute(Command::DoBatch(same_path)).unwrap();
        assert_eq!(history.document().media_pool[0].path, original);

        let cancelled =
            Import::relink(media, history.document().clone(), original_id, moved).unwrap();
        cancelled.cancel();
        while !cancelled.finished() {
            thread::yield_now();
        }
        assert!(cancelled.finish().is_none());
    }

    #[test]
    fn refuses_invalid_inputs_and_respects_media_admission() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mov");
        fs::write(&file, b"bytes").unwrap();
        let fifo = dir.path().join("pipe");
        mkfifo(&fifo);
        let broken = dir.path().join("broken");
        symlink(dir.path().join("missing"), &broken).unwrap();
        let doc = crate::cut::tests::linked();

        assert_eq!(
            plan(&doc, AssetId(99), &file, &RefusedMedia, &()).unwrap_err(),
            "Missing asset 99"
        );
        assert_eq!(
            plan(&doc, AssetId(1), &file, &RefusedMedia, &Cancelled).unwrap_err(),
            "Relink cancelled"
        );
        for bad in [dir.path(), fifo.as_path()] {
            let error = plan(&doc, AssetId(1), bad, &RefusedMedia, &()).unwrap_err();
            assert!(error.contains("Not a regular file"), "{error}");
        }
        assert!(plan(&doc, AssetId(1), &broken, &RefusedMedia, &()).is_err());
        assert_eq!(
            plan(&doc, AssetId(1), &file, &RefusedMedia, &()).unwrap_err(),
            MediaError::MediaAdmissionRequired.to_string()
        );
    }

    #[test]
    fn refuses_unverified_and_estimated_assets_without_explicit_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("replacement.mov");
        fs::write(&file, b"abcdef").unwrap();
        let canonical = file.canonicalize().unwrap();

        let local = crate::cut::tests::linked();
        let mut probed = local.media_pool[0].clone();
        probed.path = canonical.clone();
        probed.source_fingerprint = MediaSourceFingerprint {
            content_sha256: Some("ab".repeat(32)),
            byte_len: Some(6),
        };
        let error = plan(
            &local,
            AssetId(1),
            &file,
            &StubAnalysis::returning(probed.clone()),
            &(),
        )
        .unwrap_err();
        let expected =
            OpError::RelinkRequiresExplicitUnverifiedSource { asset: AssetId(1) }.to_string();
        assert!(error.contains(&expected), "{error}");

        let mut estimated = crate::cut::tests::linked();
        estimated.media_pool[0].path = PathBuf::new();
        estimated.media_pool[0].remote_locator =
            Some(RemoteLocator::new("file://server/shot.mov".into()));
        estimated.imported_from.push(ImportRecord {
            format: InterchangeFormat::Otio,
            format_version: "Timeline.1".into(),
            source_name: "source.otio".into(),
            source_sha256: ImportRecord::hash_source(b"otio"),
            start_offset_frames: 0,
            items: 1,
            exact: 1,
            approximated: 0,
            dropped: 0,
            media: MediaCounts {
                assets: 1,
                online: 0,
                offline: 1,
                remote: 1,
                timed_out: 0,
            },
            estimated_assets: vec![AssetId(1)..AssetId(2)],
            retimed_source_end_drift_frames: None,
            rows: Vec::new(),
            omitted_codes: Vec::new(),
        });
        estimated.validate().unwrap();
        let error = plan(
            &estimated,
            AssetId(1),
            &file,
            &StubAnalysis::returning(probed),
            &(),
        )
        .unwrap_err();
        assert!(error.contains(&expected), "{error}");
    }

    #[test]
    fn enforces_core_metadata_and_identity_checks_and_detects_probe_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shot.mov");
        fs::write(&file, b"abcdef").unwrap();
        let canonical = file.canonicalize().unwrap();
        let doc = verified_doc(dir.path().join("missing.mov"), 6);
        let base = doc.media_pool[0].clone();

        let mut same_id = base.clone();
        same_id.path = canonical.clone();
        let ops = plan(
            &doc,
            AssetId(1),
            &file,
            &StubAnalysis::returning(same_id.clone()),
            &(),
        )
        .unwrap();
        assert_eq!(ops.len(), 1);

        let mut bad_kind = same_id.clone();
        bad_kind.kind = MediaKind::Video;
        let mut bad_fps = same_id.clone();
        bad_fps.fps = Rational::new(24, 1).unwrap();
        let mut bad_duration = same_id.clone();
        bad_duration.duration = TimeCode(199);
        let mut bad_resolution = same_id.clone();
        bad_resolution.resolution = Some((1280, 720));
        for (asset, field) in [
            (bad_kind, "kind"),
            (bad_fps, "fps"),
            (bad_duration, "duration"),
            (bad_resolution, "resolution"),
        ] {
            let error = plan(
                &doc,
                AssetId(1),
                &file,
                &StubAnalysis::returning(asset),
                &(),
            )
            .unwrap_err();
            assert!(error.contains(field), "{field}: {error}");
        }

        let mut unverified = same_id.clone();
        unverified.source_fingerprint = MediaSourceFingerprint::unknown();
        let mut wrong_path = same_id.clone();
        wrong_path.path = dir.path().join("other.mov");
        for bad in [unverified, wrong_path] {
            let error =
                plan(&doc, AssetId(1), &file, &StubAnalysis::returning(bad), &()).unwrap_err();
            assert!(error.contains("Could not verify"), "{error}");
        }

        let mut bad_hash = same_id.clone();
        bad_hash.source_fingerprint.content_sha256 = Some("AB".repeat(32));
        let error = plan(
            &doc,
            AssetId(1),
            &file,
            &StubAnalysis::returning(bad_hash),
            &(),
        )
        .unwrap_err();
        let expected_hash = OpError::InvalidSourceFingerprintHash { asset: AssetId(1) }.to_string();
        assert!(error.contains(&expected_hash), "{error}");

        let mut zero_len = same_id.clone();
        zero_len.source_fingerprint.byte_len = Some(0);
        let error = plan(
            &doc,
            AssetId(1),
            &file,
            &StubAnalysis::returning(zero_len),
            &(),
        )
        .unwrap_err();
        let expected_len =
            OpError::InvalidSourceFingerprintByteLength { asset: AssetId(1) }.to_string();
        assert!(error.contains(&expected_len), "{error}");

        let mut duplicate = doc.clone();
        duplicate.media_pool.push(base);
        assert!(
            plan(
                &duplicate,
                AssetId(1),
                &file,
                &StubAnalysis::returning(same_id.clone()),
                &(),
            )
            .is_err()
        );

        let tamper_path = canonical;
        let error = plan(
            &doc,
            AssetId(1),
            &file,
            &StubAnalysis::new(move |_| {
                fs::write(&tamper_path, b"abcdefg").unwrap();
                Ok(same_id)
            }),
            &(),
        )
        .unwrap_err();
        assert!(error.contains("Could not verify"), "{error}");
    }
}
