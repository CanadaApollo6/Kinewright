use kinewright_core::{
    AssetId, ClipId, Document, Effect, EffectId, MediaAsset, MediaKind, Operation, ParamValue,
    TimeCode, TrackId, TrackKind, effect_descriptor, scale_to_frame_fit,
};

pub(super) fn plan(doc: &Document, asset: AssetId) -> Result<(Vec<Operation>, ClipId), String> {
    let asset = doc.asset(asset).ok_or("Missing asset")?;
    let first = doc.next_clip_id().map_err(|e| e.to_string())?;
    let at = doc.duration;
    let track = |kind| {
        doc.tracks
            .iter()
            .find(|t| t.kind == kind)
            .map(|t| t.id)
            .ok_or(match kind {
                TrackKind::Video => "No video track",
                TrackKind::Audio => "No audio track",
            })
    };
    let add = |track| Operation::AddClip {
        track,
        asset: asset.id,
        at,
        source: TimeCode::ZERO..asset.duration,
    };
    let operations = match asset.kind {
        MediaKind::Video => vec![add(track(TrackKind::Video)?)],
        MediaKind::Audio => vec![add(track(TrackKind::Audio)?)],
        MediaKind::AudioVideo => {
            let second = first
                .0
                .checked_add(1)
                .map(ClipId)
                .ok_or("Clip id space is exhausted")?;
            vec![
                add(track(TrackKind::Video)?),
                add(track(TrackKind::Audio)?),
                Operation::LinkClips {
                    clips: vec![first, second],
                },
            ]
        }
        MediaKind::Image => return still(doc, asset, track(TrackKind::Video)?),
    };
    Ok((operations, first))
}

pub(super) fn still(
    doc: &Document,
    asset: &MediaAsset,
    track: TrackId,
) -> Result<(Vec<Operation>, ClipId), String> {
    let first = doc.next_clip_id().map_err(|e| e.to_string())?;
    let denominator = doc.fps.denominator().max(1);
    let nominal = doc.fps.numerator().saturating_add(denominator / 2) / denominator;
    let operations = vec![
        Operation::AddFreezeFrame {
            track,
            asset: asset.id,
            at: doc.duration,
            source_frame: TimeCode::ZERO,
            duration: TimeCode(5 * i64::from(nominal.max(1))),
        },
        Operation::AddEffect {
            clip: first,
            effect: fit(doc, asset)?,
        },
    ];
    Ok((operations, first))
}

fn fit(doc: &Document, asset: &MediaAsset) -> Result<Effect, String> {
    let (x, y, fine) =
        scale_to_frame_fit(asset.resolution.unwrap_or(doc.resolution), doc.resolution);
    let transform = effect_descriptor("transform").ok_or("Missing transform effect")?;
    let parameters = transform
        .parameters
        .iter()
        .map(|p| {
            let value = match p.name {
                "scale_x_percent" => x,
                "scale_y_percent" => y,
                "scale_fine_hundredths" => fine,
                _ => p.neutral,
            };
            (p.name.to_owned(), ParamValue::Integer(value))
        })
        .collect();
    Ok(Effect {
        id: EffectId(1),
        name: transform.name.to_owned(),
        parameters,
        enabled: true,
        enabled_curve: None,
        keyframes: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cut::tests::linked, timeline::Timeline};
    use kinewright_core::{ClipContent, Command, LinkId};
    use kinewright_project::{
        bundle::BundleWriteAdmission, load_document, serialize_project_document,
    };
    use std::fs;

    #[test]
    fn linked_append_saves_both_streams_and_undo_removes_both() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Rush.kinewright");
        let mut doc = linked();
        doc.tracks.reverse();
        fs::write(&path, serialize_project_document(&doc).unwrap()).unwrap();
        let source = BundleWriteAdmission::read(&path).unwrap();
        let original = source.legacy_document().unwrap();
        let mut timeline = Timeline::new(source, original.clone().into());
        timeline.append(AssetId(1)).unwrap();
        assert_eq!(timeline.selected(), 4);
        timeline.save().unwrap();
        let saved = timeline.path().unwrap().to_owned();
        let (edited, _, _) = load_document(&saved).unwrap();
        assert_eq!(edited.duration, TimeCode(470));
        let audio = &edited.tracks[0].clips[1];
        let video = &edited.tracks[1].clips[1];
        for clip in [video, audio] {
            assert_eq!(clip.timeline_start, TimeCode(70));
            assert_eq!(clip.source_range, TimeCode::ZERO..TimeCode(200));
        }
        assert!(video.picture_only && !audio.picture_only);
        assert!(video.link.is_some() && video.link == audio.link);
        assert_ne!(video.link, edited.tracks[1].clips[0].link);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &original);
        assert_eq!(timeline.selected(), 0);
    }

    #[test]
    fn single_streams_and_fitted_still_follow_the_current_project_end() {
        let mut doc = linked();
        doc.resolution = (100, 100);
        for (id, kind) in [
            (2, MediaKind::Video),
            (3, MediaKind::Audio),
            (4, MediaKind::Image),
        ] {
            doc.media_pool.push(MediaAsset {
                id: AssetId(id),
                kind,
                duration: TimeCode(1),
                resolution: Some((100, 50)),
                ..doc.media_pool[0].clone()
            });
        }
        let mut timeline = Timeline::new(Default::default(), doc.into());
        for id in [2, 3, 4] {
            timeline.append(AssetId(id)).unwrap();
        }
        let doc = timeline.document();
        assert_eq!(doc.tracks[0].clips[1].timeline_start, TimeCode(70));
        assert_eq!(doc.tracks[1].clips[1].timeline_start, TimeCode(72));
        let still = &doc.tracks[0].clips[2];
        assert!(matches!(still.content, ClipContent::Freeze(_)));
        assert_eq!(still.timeline_start, TimeCode(74));
        assert_eq!(doc.duration, TimeCode(374));
        assert_eq!(
            still.effects[0].static_integer_parameter("scale_y_percent"),
            Some(50)
        );
    }

    #[test]
    fn missing_media_or_tracks_and_failed_link_leave_the_edit_untouched() {
        let mut missing_track = linked();
        missing_track.tracks.pop();
        missing_track.tracks[0].clips[0].link = None;
        let mut exhausted = linked();
        for track in &mut exhausted.tracks {
            track.clips[0].link = Some(LinkId(u64::MAX));
        }
        for (doc, id) in [(linked(), 99), (missing_track, 1), (exhausted, 1)] {
            doc.validate().unwrap();
            let mut timeline = Timeline::new(Default::default(), doc.into());
            timeline.select(1);
            assert!(timeline.append(AssetId(id)).is_err());
            assert_eq!(timeline.selected(), 1);
            assert!(!timeline.dirty() && !timeline.can_undo());
        }
    }
}
