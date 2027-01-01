use std::{os::unix::fs::MetadataExt, path::PathBuf};

use kinewright_core::{
    Analysis, ColorBitDepth, ColorMatrix, ColorPrimaries, ColorProvenance, ColorRange,
    ColorTransfer, ColorWhitePoint, Document, IncidentCode, IncidentEvidence, IncidentSubject,
    MediaAsset, MediaKind, Operation, PolicyClass, RecoveryKind, SourceColorIncident, Track,
    TrackId, TrackKind, check_format, classify_source, policy_class, policy_recovery,
};

fn color_recovery(asset: &MediaAsset) -> Option<Operation> {
    if !asset.hdr_source_metadata.is_empty() || asset.kind == MediaKind::Audio {
        return None;
    }
    let probed = &asset.color_description;
    let error = classify_source(probed).err()?;
    if asset.kind == MediaKind::Image {
        if probed.matrix != ColorMatrix::Rgb
            || probed.range != ColorRange::Full
            || probed.bit_depth != ColorBitDepth::Eight
            || probed.primaries != ColorPrimaries::Unknown
            || probed.transfer != ColorTransfer::Unknown
            || !matches!(
                probed.white_point,
                ColorWhitePoint::Unknown | ColorWhitePoint::D65
            )
        {
            return None;
        }
        let mut color_description = probed.clone();
        color_description.primaries = ColorPrimaries::Srgb;
        color_description.transfer = ColorTransfer::Srgb;
        color_description.white_point = ColorWhitePoint::D65;
        color_description.provenance = ColorProvenance::AgentAssumption;
        classify_source(&color_description).ok()?;
        return Some(Operation::SetAssetColorDescription {
            asset: asset.id,
            color_description,
        });
    }
    let code = IncidentCode::SourceColor(SourceColorIncident::from_source_error(&error));
    let evidence = IncidentEvidence::SourceColor {
        probed: probed.clone(),
        assumption: None,
    };
    if policy_class(code, &evidence) != PolicyClass::AutoApply {
        return None;
    }
    policy_recovery(code, IncidentSubject::Asset(asset.id), &evidence)
        .into_iter()
        .find_map(|action| match action.kind {
            RecoveryKind::Operation(operation) => Some(operation),
            RecoveryKind::Explain(_) => None,
        })
}

pub(super) fn plan(
    doc: &Document,
    paths: &[PathBuf],
    media: &dyn Analysis,
    observer: &dyn kinewright_core::ProbeObserver,
) -> Result<Vec<Operation>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut candidate = doc.clone();
    let mut operations = Vec::with_capacity(paths.len());
    let mut last_id = doc
        .media_pool
        .iter()
        .map(|asset| asset.id)
        .max()
        .unwrap_or_default();
    for selected in paths {
        if observer.cancelled() {
            return Err("Import cancelled".into());
        }
        if last_id.0 == u64::MAX {
            return Err("Too many media files".into());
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
        let asset = media
            .probe_observed(&path, observer)
            .map_err(|e| e.to_string())?;
        if stamp()? != before || asset.path != path || !asset.source_fingerprint.is_verified() {
            return Err(format!("Could not verify {name}"));
        }
        if asset.id <= last_id {
            return Err(format!("Could not add {name} to the project"));
        }
        last_id = asset.id;
        let recovery = color_recovery(&asset);
        for operation in std::iter::once(Operation::AddAsset { asset }).chain(recovery) {
            operation
                .apply_to_unpublished(&mut candidate)
                .map_err(|e| format!("{name}: {e}"))?;
            operations.push(operation);
        }
    }
    Ok(operations)
}

pub(super) fn project() -> Document {
    let track = |id, kind| Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    Document {
        tracks: vec![
            track(1, TrackKind::Video),
            track(2, TrackKind::Video),
            track(3, TrackKind::Audio),
            track(4, TrackKind::Audio),
        ],
        ..Document::default()
    }
}

pub(super) fn first_video_format(doc: &Document, operations: &[Operation]) -> Option<Operation> {
    let moving =
        |asset: &MediaAsset| matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo);
    if kinewright_core::frame_rate_use(doc).is_some() || doc.media_pool.iter().any(moving) {
        return None;
    }
    let video = operations.iter().find_map(|op| match op {
        Operation::AddAsset { asset } if moving(asset) => Some(asset),
        _ => None,
    })?;
    let even = |side: u32| {
        side.saturating_add(side % 2)
            .max(*kinewright_core::PROJECT_SIDE_RANGE.start())
    };
    let resolution = video
        .resolution
        .map(|(w, h)| (even(w), even(h)))
        .filter(|&size| check_format(doc, size, doc.fps).is_ok())
        .unwrap_or(doc.resolution);
    let fps = if check_format(doc, doc.resolution, video.fps).is_ok() {
        video.fps
    } else {
        doc.fps
    };
    if (resolution, fps) == (doc.resolution, doc.fps) {
        return None;
    }
    Some(Operation::SetProjectFormat {
        resolution,
        fps,
        keep_shapes: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{RefusedMedia, TimeCode};

    #[test]
    fn import_only_fills_compatible_video_tags_and_preserves_the_probe() {
        let mut doc = crate::cut::tests::linked();
        let asset = &mut doc.media_pool[0];
        asset.color_description = doc.color_context.delivery.clone();
        assert!(color_recovery(asset).is_none());
        asset.color_description.primaries = ColorPrimaries::Unknown;
        asset.color_description.transfer = ColorTransfer::Unknown;
        let original = asset.color_description.clone();
        let recovery = color_recovery(asset).unwrap();
        asset.color_description.primaries = ColorPrimaries::Bt2020;
        assert!(color_recovery(asset).is_none());
        asset.color_description = original.clone();
        recovery.apply_to_unpublished(&mut doc).unwrap();
        assert!(classify_source(&doc.media_pool[0].color_description).is_ok());
        assert_eq!(doc.media_pool[0].assumed_from.as_ref(), Some(&original));
    }

    #[test]
    fn only_untagged_full_range_rgb_stills_default_to_srgb() {
        let mut doc = project();
        doc.media_pool = crate::cut::tests::linked().media_pool;
        let asset = &mut doc.media_pool[0];
        asset.kind = MediaKind::Image;
        asset.color_description = kinewright_core::ColorDescription {
            matrix: ColorMatrix::Rgb,
            range: ColorRange::Full,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 6000,
            provenance: ColorProvenance::StreamMetadata,
            ..Default::default()
        };
        let original = asset.color_description.clone();
        let op = color_recovery(asset).unwrap();
        asset.color_description.primaries = ColorPrimaries::DisplayP3;
        assert!(color_recovery(asset).is_none());
        asset.color_description = original.clone();
        asset.color_description.range = ColorRange::Limited;
        assert!(color_recovery(asset).is_none());
        asset.color_description = original.clone();
        op.apply_to_unpublished(&mut doc).unwrap();
        assert_eq!(
            doc.media_pool[0].color_description.transfer,
            ColorTransfer::Srgb
        );
        assert_eq!(doc.media_pool[0].assumed_from.as_ref(), Some(&original));
    }

    #[test]
    fn fresh_sequence_has_two_empty_tracks_of_each_kind() {
        let doc = project();
        assert_eq!(doc.duration, TimeCode::ZERO);
        assert!(doc.media_pool.is_empty());
        for kind in [TrackKind::Video, TrackKind::Audio] {
            assert_eq!(
                doc.tracks.iter().filter(|track| track.kind == kind).count(),
                2
            );
        }
        assert!(
            doc.tracks
                .iter()
                .all(|track| track.sync_lock && track.clips.is_empty())
        );
        assert!(plan(&doc, &[], &RefusedMedia, &()).unwrap().is_empty());
    }

    #[test]
    fn refuses_directories_before_probing_and_respects_media_admission() {
        let dir = tempfile::tempdir().unwrap();
        let doc = project();
        let directory = plan(&doc, &[dir.path().into()], &RefusedMedia, &()).unwrap_err();
        let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let denied = plan(&doc, &[file.path().into()], &RefusedMedia, &()).unwrap_err();
        assert_ne!(directory, denied);
        assert_eq!(
            denied,
            kinewright_core::MediaError::MediaAdmissionRequired.to_string()
        );
    }
}
