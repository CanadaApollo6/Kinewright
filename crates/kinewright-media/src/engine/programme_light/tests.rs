use super::super::{FfmpegMediaEngine, SessionMedia};
use crate::{
    OwnedExport, OwnedExportTarget,
    audio::simulated::SimulatedAudio,
    cc1_fixtures::{fallback_gpu, simple_document},
    decode::probe_path,
    owned_io::{CertifiedSource, ManifestFonts, PlaybackInputs, ReadAuthority},
    test_support::{TempDirectory, run_ffmpeg},
};
use kinewright_core::{
    Analysis, AssetId, ColorContext, ColorDescription, DeliveryEncodeDepth, DeliveryProfile,
    Document, Export, ExportCancellation, ExportSettings, MediaError, MediaSourceOrigin, TimeCode,
};
use std::sync::Arc;

fn engine_in(dir: &TempDirectory) -> Arc<FfmpegMediaEngine> {
    Arc::new(
        FfmpegMediaEngine::new_for_harness(
            fallback_gpu().context(),
            dir.path("engine"),
            Some(SimulatedAudio::paced()),
            Arc::default(),
            Arc::default(),
        )
        .unwrap(),
    )
}

fn fixture(dir: &TempDirectory) -> (Arc<FfmpegMediaEngine>, Arc<Document>, ExportSettings) {
    let engine = engine_in(dir);
    let path = dir.path("input.mp4");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=white:s=64x64:r=24",
            "-frames:v",
            "2",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
            "-color_primaries",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
        &path,
    );
    let mut doc = simple_document(probe_path(&path, AssetId(1)).unwrap(), (64, 64));
    assert_eq!(doc.duration, TimeCode(2));
    doc.color_context = ColorContext::hdr_rec2020();
    let mut job = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    job.delivery_color = ColorDescription::youtube_hlg();
    (engine, Arc::new(doc), job)
}

fn miss(media: &SessionMedia, doc: &Arc<Document>, settings: &ExportSettings) {
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(doc), settings)
            .unwrap(),
        None
    );
}

#[test]
fn both_delivery_lanes_survive_the_next_export() {
    let dir = TempDirectory::new("light-lanes");
    let (engine, doc, hlg) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    let sdr = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (tx, _rx) = crossbeam_channel::unbounded();
    miss(&media, &doc, &hlg);
    media
        .export(&dir.path("hlg.mp4"), hlg.clone(), tx.clone())
        .unwrap();
    miss(&media, &doc, &sdr);
    let report = media
        .export_document_reporting(Arc::clone(&doc), &dir.path("sdr.mp4"), sdr.clone(), tx)
        .unwrap();
    let original = report.programme_light.unwrap();
    assert!(original.complete);
    let hit = media
        .programme_light_for_document(Arc::clone(&doc), &hlg)
        .unwrap()
        .expect("complete HLG export");
    assert!((hit.max_cll_nits - 203.).abs() < 1.);
    assert_eq!(hit.frames_measured, 2);
    assert!(original.max_cll_nits < 100.);
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(&doc), &sdr)
            .unwrap()
            .as_ref(),
        Some(original.as_ref())
    );
}

#[test]
fn exact_job_and_grade_are_required_even_after_an_undo() {
    use kinewright_core::{
        DeliveryLane, Effect, EffectId, Operation, OutputTarget, ParamValue, Rational,
    };
    let dir = TempDirectory::new("light-binding");
    let (engine, mut doc, job) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    let (tx, _rx) = crossbeam_channel::unbounded();
    let mut report = media
        .export_document_reporting(Arc::clone(&doc), &dir.path("hlg.mp4"), job.clone(), tx)
        .unwrap()
        .programme_light
        .unwrap();
    let expected = report.as_ref().clone();
    report.max_cll_nits = 999.;
    report.frames_measured = 0;
    let mut changed = job.clone();
    changed.fps = Rational::new(25, 1).unwrap();
    miss(&media, &doc, &changed);
    changed = job.clone();
    changed.resolution.0 *= 2;
    miss(&media, &doc, &changed);
    changed = job.clone();
    changed.video_bitrate += 1;
    miss(&media, &doc, &changed);
    let mut target = OutputTarget::new(DeliveryLane::YoutubeHlg);
    target.target_peak_nits = Some(600);
    let mut other = Arc::clone(&doc);
    Arc::make_mut(&mut other)
        .color_context
        .management
        .outputs
        .insert(target.lane, target);
    miss(&media, &other, &job);
    other = Arc::clone(&doc);
    Arc::make_mut(&mut other).media_pool[0].source_fingerprint =
        kinewright_core::MediaSourceFingerprint::unknown();
    miss(&media, &other, &job);
    other = Arc::clone(&doc);
    Arc::make_mut(&mut other).duration = TimeCode(1);
    miss(&media, &other, &job);
    let clip = doc.tracks[0].clips[0].id;
    Operation::AddEffect {
        clip,
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "primary_correction".into(),
            parameters: [("exposure_milli_stops".into(), ParamValue::Integer(-1000))].into(),
            keyframes: std::collections::BTreeMap::new(),
        },
    }
    .apply(Arc::make_mut(&mut doc))
    .unwrap();
    miss(&media, &doc, &job);
    Operation::RemoveEffect {
        clip,
        effect: EffectId(1),
    }
    .apply(Arc::make_mut(&mut doc))
    .unwrap();
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(&doc), &job)
            .unwrap(),
        Some(expected)
    );
    let second = engine.legacy_media(
        MediaSourceOrigin::new_project().legacy_media().unwrap(),
        Arc::clone(&doc),
    );
    miss(&second, &doc, &job);
    let path = &doc.media_pool[0].path;
    let mut bytes = std::fs::read(path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(path, bytes).unwrap();
    miss(&media, &doc, &job);
    std::fs::remove_file(path).unwrap();
    assert!(
        media
            .programme_light_for_document(Arc::clone(&doc), &job)
            .is_err()
    );
    origin.revoke_legacy_media();
    assert!(matches!(
        media.programme_light_for_document(doc, &job),
        Err(kinewright_core::MediaError::MediaAdmissionRequired)
    ));
}

#[test]
fn cancelled_failed_and_ordinary_sdr_exports_do_not_publish() {
    let dir = TempDirectory::new("light-failure");
    let (engine, doc, job) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    let (tx, _rx) = crossbeam_channel::unbounded();
    let mut cancelled = job.clone();
    cancelled.cancellation = ExportCancellation::default();
    cancelled.cancellation.cancel();
    assert!(matches!(
        media.export(&dir.path("cancel.mp4"), cancelled.clone(), tx.clone()),
        Err(kinewright_core::MediaError::Cancelled)
    ));
    assert!(matches!(
        media.programme_light_for_document(Arc::clone(&doc), &cancelled),
        Err(kinewright_core::MediaError::Cancelled)
    ));
    let busy = dir.path("busy.mp4");
    std::fs::create_dir(&busy).unwrap();
    assert!(media.export(&busy, job.clone(), tx.clone()).is_err());
    miss(&media, &doc, &job);
    let mut plain = Arc::clone(&doc);
    Arc::make_mut(&mut plain).color_context = ColorContext::sdr_rec709();
    let sdr = DeliveryProfile::SourceMaster.export_settings(
        &plain,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let report = media
        .export_document_reporting(Arc::clone(&plain), &dir.path("plain.mp4"), sdr.clone(), tx)
        .unwrap();
    assert!(report.programme_light.is_none());
    miss(&media, &plain, &sdr);
    miss(&media, &doc, &sdr);
}

fn certified_source(
    path: &std::path::Path,
    stream: usize,
    origin: &MediaSourceOrigin,
) -> CertifiedSource {
    fn hash(bytes: &[u8]) -> [u8; 32] {
        let mut digest = kinewright_hash::Sha256::new();
        digest.update(bytes);
        digest.finalize()
    }
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.len() < crate::owned_io::CHUNK_BYTES);
    let digest = hash(&bytes);
    CertifiedSource::verify(
        std::fs::File::open(path).unwrap(),
        digest,
        bytes.len() as u64,
        hash(&digest),
        Arc::new([digest]),
        Arc::new(()),
        Arc::new(|_| Ok(Arc::new(()))),
    )
    .unwrap()
    .with_selected_streams(Some(stream), None)
    .unwrap()
    .with_read_authority(ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "source".into(),
        Arc::new(|| Ok(())),
    ))
    .unwrap()
}

fn admit(
    doc: &Arc<Document>,
    path: &std::path::Path,
    stream: usize,
    origin: &MediaSourceOrigin,
) -> Arc<PlaybackInputs> {
    admit_sources(
        doc,
        [(AssetId(1), certified_source(path, stream, origin))].into(),
    )
}

fn admit_sources(
    doc: &Arc<Document>,
    sources: std::collections::BTreeMap<AssetId, CertifiedSource>,
) -> Arc<PlaybackInputs> {
    let lease = MediaSourceOrigin::new_project().legacy_media().unwrap();
    let binding = format!("lease-{}", lease.identity());
    Arc::new(
        PlaybackInputs::admit(
            Arc::clone(doc),
            sources,
            Arc::default(),
            Arc::new(()),
            ManifestFonts::bind([]),
        )
        .unwrap()
        .with_read_authority(ReadAuthority::new(lease, binding, Arc::new(|| Ok(()))))
        .unwrap(),
    )
}

fn owned_target(destination: &std::path::Path) -> OwnedExportTarget<'_> {
    OwnedExportTarget {
        destination,
        staging_bytes: 1 << 20,
        reserve_staging: &|_| Ok(Arc::new(())),
        reserve_working: &|_| Ok(Arc::new(())),
        commit: &|install| install(),
    }
}

#[test]
fn certified_miss_skips_unrelated_recordings_but_a_hit_requires_every_source() {
    let dir = TempDirectory::new("light-certified-miss");
    let (engine, mut doc, hlg) = fixture(&dir);
    let visible = doc.media_pool[0].path.clone();
    let unused = dir.path("unused.mp4");
    std::fs::copy(&visible, &unused).unwrap();
    Arc::make_mut(&mut doc)
        .media_pool
        .push(probe_path(&unused, AssetId(2)).unwrap());
    let sdr = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let origin = MediaSourceOrigin::new_project();
    let inputs = admit_sources(
        &doc,
        [
            (
                AssetId(1),
                certified_source(&visible, 0, &MediaSourceOrigin::new_project()),
            ),
            (AssetId(2), certified_source(&unused, 0, &origin)),
        ]
        .into(),
    );
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let output = dir.path("certified-hlg.mp4");
    let target = owned_target(&output);
    let OwnedExport::Clean(receipt) = engine
        .export_owned_document(&inputs, target, &hlg, &tx)
        .unwrap()
    else {
        panic!("unexpected cleanup")
    };
    let separate = engine_in(&dir).certified_media(Arc::clone(&inputs));
    miss(&separate, &doc, &hlg);
    let media = engine.certified_media(inputs);
    assert!(matches!(
        media.export(&dir.path("ordinary.mp4"), hlg.clone(), tx),
        Err(MediaError::OwnedMediaOperationUnavailable)
    ));
    let lookup = || media.programme_light_for_document(Arc::clone(&doc), &hlg);
    assert_eq!(
        lookup().unwrap().unwrap(),
        *receipt.report.programme_light.unwrap()
    );
    std::fs::write(&unused, b"changed after export").unwrap();
    media
        .working_proof_for_document(Arc::clone(&doc), TimeCode::ZERO)
        .unwrap();
    assert!(matches!(lookup(), Err(MediaError::Backend(_))));
    miss(&media, &doc, &sdr);

    origin.revoke_legacy_media();
    assert!(matches!(lookup(), Err(MediaError::MediaAdmissionRequired)));
    miss(&media, &doc, &sdr);
    sdr.cancellation.cancel();
    assert!(matches!(
        media.programme_light_for_document(doc, &sdr),
        Err(MediaError::Cancelled)
    ));
}

#[test]
fn certified_hits_recheck_the_descriptor_stream_and_read_grants_without_opening_locators() {
    let dir = TempDirectory::new("light-certified");
    let (engine, mut doc, job) = fixture(&dir);
    let path = doc.media_pool[0].path.clone();
    Arc::make_mut(&mut doc).media_pool[0].path = dir.path("never-open-this.mp4");
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let origin = MediaSourceOrigin::new_project();
    let inputs = admit(&doc, &path, 0, &origin);
    let weak = Arc::downgrade(&inputs);
    let (tx, _rx) = crossbeam_channel::unbounded();
    let output = dir.path("studio.mp4");
    let target = owned_target(&output);
    let rejected = OwnedExportTarget {
        commit: &|_| Err(kinewright_core::MediaError::Cancelled),
        ..target
    };
    assert!(
        engine
            .export_owned_document(&inputs, rejected, &job, &tx)
            .is_err()
    );
    let media = engine.certified_media(Arc::clone(&inputs));
    miss(&media, &doc, &job);
    let OwnedExport::Clean(receipt) = engine
        .export_owned_document(&inputs, target, &job, &tx)
        .unwrap()
    else {
        panic!("unexpected cleanup")
    };
    let expected = receipt.report.programme_light.as_deref().unwrap();
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(&doc), &job)
            .unwrap()
            .as_ref(),
        Some(expected)
    );
    drop(inputs);
    drop(media);
    assert!(weak.upgrade().is_none());
    let reopened = engine.certified_media(admit(&doc, &path, 0, &origin));
    assert_eq!(
        reopened
            .programme_light_for_document(Arc::clone(&doc), &job)
            .unwrap()
            .as_ref(),
        Some(expected)
    );
    check_renewal(&engine, &doc, &job, &path, &origin, expected);
    let mut other_job = job.clone();
    other_job.video_bitrate += 1;
    miss(&reopened, &doc, &other_job);
    miss(
        &engine.certified_media(admit(&doc, &path, 1, &origin)),
        &doc,
        &job,
    );
    let duplicate = dir.path("copy.mp4");
    std::fs::copy(&path, &duplicate).unwrap();
    miss(
        &engine.certified_media(admit(&doc, &duplicate, 0, &origin)),
        &doc,
        &job,
    );
    let other = MediaSourceOrigin::new_project();
    let other_media = engine.certified_media(admit(&doc, &path, 0, &other));
    origin.revoke_legacy_media();
    assert!(matches!(
        reopened.programme_light_for_document(Arc::clone(&doc), &job),
        Err(kinewright_core::MediaError::MediaAdmissionRequired)
    ));
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(!matches!(
        other_media.programme_light_for_document(doc, &job),
        Ok(Some(_))
    ));
}

#[test]
fn frame_estimates_even_over_the_entire_timeline_do_not_populate_the_cache() {
    use kinewright_core::{DeliveryLane, ProgrammeLight, hdr_qc};
    let dir = TempDirectory::new("light-estimates");
    let (engine, doc, job) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    for at in 0..doc.duration.0 {
        let proof = media
            .working_proof_for_document(Arc::clone(&doc), TimeCode(at))
            .unwrap();
        let request = hdr_qc::Request::new(DeliveryLane::YoutubeHlg, DeliveryEncodeDepth::Ten, at);
        let estimate = hdr_qc::measure(&proof, &doc.color_context, &request)
            .unwrap()
            .light_estimate;
        assert_eq!(estimate.pixel_count, 64 * 64);
        assert!(
            serde_json::from_value::<ProgrammeLight>(serde_json::to_value(estimate).unwrap())
                .is_err()
        );
    }
    miss(&media, &doc, &job);
}

#[test]
fn repeat_exports_refresh_one_entry_and_the_oldest_distinct_job_expires() {
    let dir = TempDirectory::new("light-eviction");
    let (engine, doc, first) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    let (tx, _rx) = crossbeam_channel::unbounded();
    let mut job = first.clone();
    for (index, offset) in [0, 1, 2, 2, 3, 4].into_iter().enumerate() {
        job.video_bitrate = first.video_bitrate + offset;
        media
            .export(
                &dir.path(&format!("job-{index}.mp4")),
                job.clone(),
                tx.clone(),
            )
            .unwrap();
        assert!(
            media
                .programme_light_for_document(Arc::clone(&doc), &job)
                .unwrap()
                .is_some()
        );
        let oldest = media
            .programme_light_for_document(Arc::clone(&doc), &first)
            .unwrap();
        assert_eq!(oldest.is_some(), offset < 4);
    }
}

fn check_renewal(
    engine: &Arc<FfmpegMediaEngine>,
    doc: &Arc<Document>,
    job: &ExportSettings,
    path: &std::path::Path,
    origin: &MediaSourceOrigin,
    expected: &kinewright_core::ProgrammeLight,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let inputs = admit(doc, path, 0, origin);
    let lease = inputs.read_authority.as_ref().unwrap().local_grant();
    let mut inputs = Arc::into_inner(inputs).unwrap();
    let available = Arc::new(AtomicBool::new(true));
    let live = Arc::clone(&available);
    inputs = inputs
        .with_read_authority(crate::owned_io::ReadAuthority::new(
            lease,
            "renewed".into(),
            Arc::new(move || {
                if live.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    Err(kinewright_core::MediaError::MediaReadTemporarilyUnavailable)
                }
            }),
        ))
        .unwrap();
    let renewed = engine.certified_media(Arc::new(inputs));
    available.store(false, Ordering::Relaxed);
    assert!(matches!(
        renewed.programme_light_for_document(Arc::clone(doc), job),
        Err(kinewright_core::MediaError::MediaReadTemporarilyUnavailable)
    ));
    let mut other = job.clone();
    other.video_bitrate += 1;
    miss(&renewed, doc, &other);
    available.store(true, Ordering::Relaxed);
    assert_eq!(
        renewed
            .programme_light_for_document(Arc::clone(doc), job)
            .unwrap()
            .as_ref(),
        Some(expected)
    );
}
