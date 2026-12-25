//! What the composite shots on the main timeline draw, for version review.
use std::collections::BTreeMap;
use std::ops::Range;
use std::slice;

use kinewright_core::{
    AssetId, ClipId, Document, MediaError, TimeCode, TitlePixelBounds, TrackKind,
    output_review::OverlayUnknown,
};

use crate::review_shot_bounds::ShotOverlayPlacer;
use crate::timeline::{TimelineVisualLayer, visual_layers_at};

/// What one clip inside a shot draws. An adjustment draws nothing of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShotPicture {
    /// The source frames sampled, from the first to past the last.
    Media {
        asset: AssetId,
        source: Range<TimeCode>,
    },
    Title,
    Solid,
}

/// An unbroken stretch of project frames on which one clip inside a shot is
/// drawn. A clip that something covers is still drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShotPictureRun {
    /// The clip on the main timeline through the one drawn, inclusive.
    pub clip_path: Vec<ClipId>,
    pub project: Range<TimeCode>,
    pub picture: ShotPicture,
    /// Where a title or image card is seen on the output, from first frame to
    /// last. Frames that show none of it are left out. Empty for any other
    /// picture, and when no output raster was given.
    pub placed: Vec<ShotOverlayRun>,
}

/// Project frames on which a graphic inside a shot keeps the same place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShotOverlayRun {
    pub project: Range<TimeCode>,
    /// The output pixels it may touch, or why they cannot be known.
    pub bounds: Result<TitlePixelBounds, OverlayUnknown>,
}

/// Every stretch drawn inside a composite shot on the main timeline, ordered
/// by first frame and then bottom to top.
///
/// Each frame is resolved by [`visual_layers_at`], as an export resolves it,
/// so trims, speeds, frame rates, enable curves and the end of a shot's
/// contents need no second reading here. `charge` is told of the work before
/// each frame and may stop it. With the raster of an export, each graphic is
/// also placed on it.
///
/// # Errors
/// Returns what `charge` returns, or a media error when a frame cannot be
/// resolved.
pub fn shot_picture_runs<E: From<MediaError>>(
    document: &Document,
    export: Option<(u32, u32)>,
    mut charge: impl FnMut(usize) -> Result<(), E>,
) -> Result<Vec<ShotPictureRun>, E> {
    let mut placer = export.map(|raster| ShotOverlayPlacer::new(document, raster));
    let mut runs: Vec<ShotPictureRun> = Vec::new();
    let mut latest: BTreeMap<Vec<ClipId>, usize> = BTreeMap::new();
    for frames in frames_with_shots(document)? {
        for at in (frames.start.0..frames.end.0).map(TimeCode) {
            charge(1 + document.tracks.len())?;
            let mut drawn = Vec::new();
            let layers = visual_layers_at(document, at)?;
            for layer in &layers {
                collect_shots(layer, &mut drawn);
            }
            charge(drawn.len())?;
            let next = TimeCode(at.0 + 1);
            for (clip_path, picture) in drawn {
                let bounds = match &mut placer {
                    Some(placer) => {
                        charge(clip_path.len())?;
                        placer.place(&layers, &clip_path, at)
                    }
                    None => None,
                };
                let overlay = bounds.map(|bounds| ShotOverlayRun {
                    project: at..next,
                    bounds,
                });
                if let Some(run) = (latest.get(&clip_path))
                    .map(|&index| &mut runs[index])
                    .filter(|run| run.project.end == at)
                {
                    run.project.end = next;
                    extend(&mut run.placed, overlay);
                    if let (
                        ShotPicture::Media { source, .. },
                        ShotPicture::Media { source: frame, .. },
                    ) = (&mut run.picture, picture)
                    {
                        source.start = source.start.min(frame.start);
                        source.end = source.end.max(frame.end);
                    }
                } else {
                    latest.insert(clip_path.clone(), runs.len());
                    runs.push(ShotPictureRun {
                        clip_path,
                        project: at..next,
                        picture,
                        placed: overlay.into_iter().collect(),
                    });
                }
            }
        }
    }
    Ok(runs)
}

fn extend(runs: &mut Vec<ShotOverlayRun>, next: Option<ShotOverlayRun>) {
    let Some(next) = next else { return };
    match runs.last_mut() {
        Some(last) if last.bounds == next.bounds && last.project.end == next.project.start => {
            last.project.end = next.project.end;
        }
        _ => runs.push(next),
    }
}

/// The project frames under a clip that shows a shot, merged and in order.
fn frames_with_shots(document: &Document) -> Result<Vec<Range<TimeCode>>, MediaError> {
    let mut spans = Vec::new();
    let tracks = (document.tracks.iter()).filter(|track| track.kind == TrackKind::Video);
    for clip in tracks.flat_map(|track| &track.clips) {
        if clip.content.composite().is_some() && (clip.enabled || clip.enabled_curve.is_some()) {
            let end = (document.clip_duration(clip).ok())
                .and_then(|duration| clip.timeline_start.checked_add(duration))
                .ok_or_else(|| {
                    MediaError::Backend(format!("clip {} has no valid duration", clip.id))
                })?;
            spans.push(clip.timeline_start..end);
        }
    }
    spans.sort_unstable_by_key(|span| span.start);
    let mut merged: Vec<Range<TimeCode>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    Ok(merged)
}

/// What the shots in one main timeline layer draw, those that only shape it
/// included.
fn collect_shots(layer: &TimelineVisualLayer, drawn: &mut Vec<(Vec<ClipId>, ShotPicture)>) {
    match layer {
        TimelineVisualLayer::Composite(shot) => {
            collect(&shot.layers, &mut vec![shot.clip], drawn);
        }
        TimelineVisualLayer::Matted(matted) => {
            collect_shots(&matted.layer, drawn);
            if let Some(source) = &matted.matte.source {
                collect_shots(source, drawn);
            }
        }
        _ => {}
    }
}

fn collect(
    layers: &[TimelineVisualLayer],
    clip_path: &mut Vec<ClipId>,
    drawn: &mut Vec<(Vec<ClipId>, ShotPicture)>,
) {
    for layer in layers {
        let (clip, picture) = match layer {
            TimelineVisualLayer::Video(video) => {
                let at = video.source.source_at;
                let picture = ShotPicture::Media {
                    asset: video.source.asset,
                    source: at..TimeCode(at.0.saturating_add(1)),
                };
                (video.source.clip, picture)
            }
            TimelineVisualLayer::Title(title) => (title.clip, ShotPicture::Title),
            TimelineVisualLayer::Solid(solid) => (solid.clip, ShotPicture::Solid),
            TimelineVisualLayer::Adjustment(_) => continue,
            TimelineVisualLayer::Composite(shot) => {
                clip_path.push(shot.clip);
                collect(&shot.layers, clip_path, drawn);
                clip_path.pop();
                continue;
            }
            // What shapes a layer is seen through it: title letters filled
            // with footage are text on the output.
            TimelineVisualLayer::Matted(matted) => {
                collect(slice::from_ref(&matted.layer), clip_path, drawn);
                if let Some(source) = &matted.matte.source {
                    collect(slice::from_ref(source), clip_path, drawn);
                }
                continue;
            }
        };
        let path = clip_path.iter().copied().chain([clip]).collect();
        drawn.push((path, picture));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mo2_fixtures::clip;
    use kinewright_core::{
        BlendMode, Clip, ClipContent, CompositeId, CompositeShot, MediaAsset, MediaKind, Rational,
        Track, TrackId,
    };

    fn on_track(id: u64, clip: Clip) -> Track {
        Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }
    }

    fn placed(id: u64, content: ClipContent, source: Range<i64>, at: i64) -> Clip {
        Clip {
            asset: AssetId(u64::from(content.is_media())),
            source_range: TimeCode(source.start)..TimeCode(source.end),
            timeline_start: TimeCode(at),
            ..clip(id, content, BlendMode::Normal, vec![])
        }
    }

    /// A 15 fps shot in a 30 fps timeline: every other source frame is drawn,
    /// for two frames each, and not after the shot's contents end.
    #[test]
    fn runs_follow_the_shot_clock_and_stop_with_its_contents() {
        let fps = Rational::new(30, 1).unwrap();
        let mut document = Document {
            tracks: vec![on_track(
                1,
                placed(1, ClipContent::Composite(CompositeId(1)), 0..15, 0),
            )],
            composites: vec![CompositeShot {
                id: CompositeId(1),
                name: "Slow".into(),
                template_fields: kinewright_core::TemplateFields::All,
                tracks: vec![on_track(2, placed(2, ClipContent::Media, 0..20, 2))],
                markers: Vec::new(),
                audio_mix: kinewright_core::AudioMix::default(),
                fps: Rational::new(15, 1).unwrap(),
                resolution: (64, 64),
                duration: TimeCode(12),
            }],
            duration: TimeCode(30),
            fps,
            resolution: (64, 64),
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "unused-review-source.mov".into(),
                name: "Review source".into(),
                duration: TimeCode(300),
                fps,
                kind: MediaKind::AudioVideo,
                resolution: Some((64, 64)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                assumed_from: None,
            }],
            ..Document::default()
        };
        document.validate().unwrap();
        let runs = |document: &Document| {
            shot_picture_runs(document, None, |_| Ok::<_, MediaError>(())).unwrap()
        };
        assert_eq!(
            runs(&document),
            [ShotPictureRun {
                clip_path: vec![ClipId(1), ClipId(2)],
                project: TimeCode(4)..TimeCode(24),
                picture: ShotPicture::Media {
                    asset: AssetId(1),
                    source: TimeCode(0)..TimeCode(19),
                },
                placed: Vec::new(),
            }]
        );
        assert!(
            shot_picture_runs(&document, None, |_| Err(MediaError::Cancelled)).is_err(),
            "the caller can stop the walk"
        );
        document.composites[0].tracks[0].clips[0].enabled = false;
        assert!(runs(&document).is_empty());
    }
}
