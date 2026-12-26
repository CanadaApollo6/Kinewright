//! A legacy render opens files by path. A project fingerprint alone cannot
//! show whether the picture at that path changed before or after the render.
use std::collections::BTreeSet;

use kinewright_core::{
    AssetId, Document, ExportSettings, MediaError, ProbeEvent, ProbeObserver, ProgrammeLight,
    TimeCode,
};

use super::check_cancelled;
use crate::sha256::{FileStamp, open_regular_file, source_fingerprint_observed};

pub(super) fn source_binding(
    document: &Document,
    settings: &ExportSettings,
    assets: &BTreeSet<AssetId>,
) -> Result<Option<[u8; 32]>, MediaError> {
    if assets.is_empty() {
        return Ok(None);
    }
    let mut digest = kinewright_hash::Sha256::new();
    digest.update(b"legacy_visual_files_v1");
    for &id in assets {
        check_cancelled(settings)?;
        let Some(asset) = document
            .asset(id)
            .filter(|a| a.source_fingerprint.is_verified())
        else {
            return Ok(None);
        };
        let (file, _) = open_regular_file(&asset.path)?;
        let Ok(stamp) = FileStamp::read(&file) else {
            return Ok(None);
        };
        if !stamp.supports_digest_reuse() {
            return Ok(None);
        }
        digest.update(&id.0.to_le_bytes());
        digest.update(&serde_json::to_vec(&stamp).map_err(crate::decode::backend)?);
    }
    Ok(Some(digest.finalize()))
}

struct Reading<'a>(&'a ExportSettings);
impl ProbeObserver for Reading<'_> {
    fn observe(&self, _: ProbeEvent) -> bool {
        !self.0.cancellation.is_cancelled() && crate::locator::check().is_ok()
    }
}

/// Confirm that a full-programme report still describes the current local
/// recordings. Run off the UI thread under the project's legacy media grant.
/// This reads each visible source in full only on a potential cache hit.
///
/// # Errors
/// Returns an error for unreadable media, invalid settings or cancellation.
pub fn legacy_programme_light_matches(
    light: &ProgrammeLight,
    document: &Document,
    settings: &ExportSettings,
) -> Result<bool, MediaError> {
    check_cancelled(settings)?;
    let assets = settings.delivery_visual_assets(document, TimeCode::ZERO..document.duration)?;
    let before = source_binding(document, settings, &assets)?;
    if !light.is_complete_for(document, settings, before) {
        return Ok(false);
    }
    let reading = Reading(settings);
    for &id in &assets {
        let Some(asset) = document.asset(id) else {
            return Ok(false);
        };
        if source_fingerprint_observed(&asset.path, &reading)? != asset.source_fingerprint {
            return Ok(false);
        }
    }
    check_cancelled(settings)?;
    Ok(source_binding(document, settings, &assets)? == before)
}

#[cfg(test)]
mod tests {
    use crate::{
        cc1_fixtures::simple_document,
        decode::probe_path,
        export::{ExportChecks, Output},
        test_support::GeneratedMedia,
    };
    use kinewright_core::{
        AssetId, ColorContext, ColorDescription, DeliveryEncodeDepth, DeliveryProfile,
        ExportCancellation, TimeCode,
    };

    #[test]
    fn stored_fingerprints_cannot_vouch_for_the_current_recording() {
        crate::initialize_ffmpeg().unwrap();
        let file = GeneratedMedia::ffmpeg(
            "cc8-light-binding",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=black:s=64x64:r=24",
                "-frames:v",
                "2",
                "-c:v",
                "libx264",
                "-x264-params",
                "colorprim=bt709:transfer=bt709:colormatrix=bt709",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-colorspace",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
            ],
            "mp4",
        );
        let asset = probe_path(file.path(), AssetId(1)).unwrap();
        assert!(asset.source_fingerprint.is_verified());
        let mut doc = simple_document(asset, (64, 64));
        doc.color_context = ColorContext::hdr_rec2020();
        let mut job = DeliveryProfile::SourceMaster.export_settings(
            &doc,
            DeliveryEncodeDepth::Ten,
            ExportCancellation::default(),
        );
        job.delivery_color = ColorDescription::youtube_hlg();
        let mut light = Output::preflight(
            &doc,
            &ExportChecks::legacy(&job),
            TimeCode::ZERO..doc.duration,
        )
        .unwrap()
        .light
        .unwrap();
        assert_eq!(doc.duration, TimeCode(2));
        for _ in 0..2 {
            light.record_frame(4096, 0.0, 0.0, 0.0).unwrap();
        }
        assert!(light.complete);
        assert!(!light.is_complete_for(&doc, &job, None));
        assert!(super::legacy_programme_light_matches(&light, &doc, &job).unwrap());
        let mut cancelled = job.clone();
        cancelled.cancellation = ExportCancellation::default();
        cancelled.cancellation.cancel();
        assert!(matches!(
            super::legacy_programme_light_matches(&light, &doc, &cancelled),
            Err(kinewright_core::MediaError::Cancelled)
        ));
        let mut unknown = doc.clone();
        unknown.media_pool[0].source_fingerprint =
            kinewright_core::MediaSourceFingerprint::unknown();
        assert!(!super::legacy_programme_light_matches(&light, &unknown, &job).unwrap());
        let mut bytes = std::fs::read(file.path()).unwrap();
        bytes[0] ^= 1;
        std::fs::write(file.path(), &bytes).unwrap();
        assert!(!super::legacy_programme_light_matches(&light, &doc, &job).unwrap());
        // A new measurement bound to the new file stamp still cannot trust the
        // stale fingerprint in the project. Rechecking only the stamp would pass.
        let mut wrong = Output::preflight(
            &doc,
            &ExportChecks::legacy(&job),
            TimeCode::ZERO..doc.duration,
        )
        .unwrap()
        .light
        .unwrap();
        for _ in 0..2 {
            wrong.record_frame(4096, 0.0, 0.0, 0.0).unwrap();
        }
        assert!(!super::legacy_programme_light_matches(&wrong, &doc, &job).unwrap());
        bytes[0] ^= 1;
        std::fs::write(file.path(), bytes).unwrap();
        assert!(!super::legacy_programme_light_matches(&wrong, &doc, &job).unwrap());
    }
}
