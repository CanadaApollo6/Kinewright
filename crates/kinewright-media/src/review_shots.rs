//! What the composite shots on the main timeline draw, for version review.
use std::collections::{BTreeMap, BTreeSet};
use std::mem::discriminant;
use std::ops::Range;
use std::slice;

use kinewright_core::{
    AssetId, ClipId, Document, MediaError, TimeCode, TitlePixelBounds, TrackKind,
    output_review::OverlayUnknown,
};

use crate::render::shot_raster;
use crate::review_shot_bounds::ShotOverlayPlacer;
use crate::review_stills::clips_with_mattes;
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
    /// A title or image card of which an empty track matte leaves nothing. It
    /// is listed only so that the review can say why it was not checked.
    HiddenByMatte,
    Shape,
    Particles,
    Model,
}

/// An unbroken stretch of project frames on which one clip inside a shot is
/// drawn. A clip that something covers is still drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShotPictureRun {
    /// The clip on the main timeline through the one drawn, inclusive.
    pub clip_path: Vec<ClipId>,
    pub project: Range<TimeCode>,
    pub picture: ShotPicture,
    /// The size its shot is drawn at, which a title is laid out for. It is
    /// neither the shot's own size nor that of the export.
    pub raster: (u32, u32),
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
/// also placed on it, and one that a track matte hides is listed too. Without
/// one, the main timeline is drawn at the project's own size.
///
/// # Errors
/// Returns what `charge` returns, or a media error when a frame cannot be
/// resolved.
pub fn shot_picture_runs<E: From<MediaError>>(
    document: &Document,
    export: Option<(u32, u32)>,
    mut charge: impl FnMut(usize) -> Result<(), E>,
) -> Result<Vec<ShotPictureRun>, E> {
    let main = (document.resolution, export.unwrap_or(document.resolution));
    let mut placer = export.map(|raster| ShotOverlayPlacer::new(document, raster));
    let with_mattes = clips_with_mattes(document);
    let bare = (placer.is_some() && !with_mattes.is_empty()).then(|| without_mattes(document));
    let mut runs: Vec<ShotPictureRun> = Vec::new();
    let mut latest: BTreeMap<Vec<ClipId>, usize> = BTreeMap::new();
    for frames in frames_with_shots(document)? {
        for at in (frames.start.0..frames.end.0).map(TimeCode) {
            charge(1 + document.tracks.len())?;
            let layers = visual_layers_at(document, at)?;
            let mut drawn = drawn_by(&layers, main);
            if let (Some(bare), Some(placer)) = (&bare, &placer) {
                charge(1 + document.tracks.len())?;
                let shown: BTreeSet<_> = drawn.iter().map(|(path, ..)| path.clone()).collect();
                let hidden = (drawn_by(&visual_layers_at(bare, at)?, main).into_iter())
                    .filter(|(path, it, _)| placer.is_graphic(it) && !shown.contains(path))
                    .map(|(path, _, raster)| (path, ShotPicture::HiddenByMatte, raster));
                drawn.extend(hidden);
            }
            charge(drawn.len())?;
            let next = TimeCode(at.0 + 1);
            for (clip_path, picture, raster) in drawn {
                let bounds = match &mut placer {
                    Some(placer) if !placer.is_graphic(&picture) => None,
                    Some(_)
                        if picture == ShotPicture::HiddenByMatte
                            || with_mattes.is_source(&clip_path) =>
                    {
                        Some(Err(OverlayUnknown::TrackMatte))
                    }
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
                    .filter(|run| discriminant(&run.picture) == discriminant(&picture))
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
                        raster,
                        placed: overlay.into_iter().collect(),
                    });
                }
            }
        }
    }
    Ok(runs)
}

/// The project with no track matte, where every layer is one of its own.
fn without_mattes(document: &Document) -> Document {
    let mut bare = document.clone();
    let shots = bare.composites.iter_mut().flat_map(|shot| &mut shot.tracks);
    for clip in (bare.tracks.iter_mut().chain(shots)).flat_map(|track| &mut track.clips) {
        clip.track_matte = None;
    }
    bare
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
        if clip.content.pictured_shot().is_some() && (clip.enabled || clip.enabled_curve.is_some())
        {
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

/// The clips on the way to one drawn, what it draws and the raster it does so at.
type Drawn = (Vec<ClipId>, ShotPicture, (u32, u32));

/// The size a timeline was made at and the size it is drawn at.
type Rasters = ((u32, u32), (u32, u32));

/// What the shots among one frame's main timeline layers draw, each clip once
/// even where its track shapes several others.
fn drawn_by(layers: &[TimelineVisualLayer], rasters: Rasters) -> Vec<Drawn> {
    let mut drawn = Vec::new();
    for layer in layers {
        collect_shots(layer, rasters, &mut drawn);
    }
    let mut seen = BTreeSet::new();
    drawn.retain(|(path, ..)| seen.insert(path.clone()));
    drawn
}

/// What the shots in one main timeline layer draw, those that only shape it
/// included.
fn collect_shots(layer: &TimelineVisualLayer, rasters: Rasters, drawn: &mut Vec<Drawn>) {
    match layer {
        TimelineVisualLayer::Matted(matted) => {
            collect_shots(&matted.layer, rasters, drawn);
            if let Some(source) = &matted.matte.source {
                collect_shots(source, rasters, drawn);
            }
        }
        _ => collect_picture(layer, rasters, &mut Vec::new(), drawn),
    }
}

fn collect_picture(
    layer: &TimelineVisualLayer,
    (authored, output): Rasters,
    path: &mut Vec<ClipId>,
    drawn: &mut Vec<Drawn>,
) {
    let (size, children) = match layer {
        TimelineVisualLayer::Composite(shot) => (shot.resolution, &shot.layers),
        TimelineVisualLayer::Model(model) => {
            let Some(screen) = &model.screen else { return };
            (screen.resolution, &screen.layers)
        }
        _ => return,
    };
    path.push(layer.clip());
    collect(
        children,
        (size, shot_raster(size, authored, output)),
        path,
        drawn,
    );
    path.pop();
}

fn collect(
    layers: &[TimelineVisualLayer],
    rasters: Rasters,
    clip_path: &mut Vec<ClipId>,
    drawn: &mut Vec<Drawn>,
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
            TimelineVisualLayer::Shape(shape) => (shape.clip, ShotPicture::Shape),
            TimelineVisualLayer::Model(model) => {
                // The object draws its own geometry even when the screen is black.
                collect_picture(layer, rasters, clip_path, drawn);
                (model.clip, ShotPicture::Model)
            }
            TimelineVisualLayer::Particles(field) => (field.clip, ShotPicture::Particles),
            TimelineVisualLayer::Adjustment(_) => continue,
            TimelineVisualLayer::Composite(_) => {
                collect_picture(layer, rasters, clip_path, drawn);
                continue;
            }
            // What shapes a layer is seen through it: title letters filled
            // with footage are text on the output.
            TimelineVisualLayer::Matted(matted) => {
                collect(slice::from_ref(&matted.layer), rasters, clip_path, drawn);
                if let Some(source) = &matted.matte.source {
                    collect(slice::from_ref(source), rasters, clip_path, drawn);
                }
                continue;
            }
        };
        let path = clip_path.iter().copied().chain([clip]).collect();
        drawn.push((path, picture, rasters.1));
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
                hdr_source_metadata: Vec::new(),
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
                raster: (64, 64),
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

    /// One track shapes two clips, for three frames and for five. Its title is
    /// one picture on each frame, and the one whose matte is empty is listed
    /// only for a review that places graphics.
    #[test]
    fn a_matte_is_listed_once_and_what_it_hides_when_asked() {
        let title = |text: &str| {
            ClipContent::Title(kinewright_core::Title {
                text: text.into(),
                ..kinewright_core::Title::default()
            })
        };
        let solid = ClipContent::Solid(kinewright_core::SolidColor { r: 9, g: 9, b: 9 });
        let shaped = |clip: Clip, track| Clip {
            track_matte: Some(kinewright_core::TrackMatte {
                track: TrackId(track),
                channel: kinewright_core::MatteChannel::Alpha,
                invert: false,
            }),
            ..clip
        };
        let fps = Rational::new(24, 1).unwrap();
        let shown = placed(1, ClipContent::Composite(CompositeId(1)), 0..8, 0);
        let document = Document {
            tracks: vec![on_track(1, shown)],
            composites: vec![CompositeShot {
                id: CompositeId(1),
                name: "Letters".into(),
                template_fields: kinewright_core::TemplateFields::All,
                tracks: vec![
                    on_track(2, placed(2, title("LETTERS"), 0..8, 0)),
                    on_track(3, shaped(placed(3, solid.clone(), 0..3, 0), 2)),
                    on_track(4, shaped(placed(4, solid.clone(), 0..5, 0), 2)),
                    on_track(5, shaped(placed(5, title("Shaped"), 0..8, 0), 6)),
                    on_track(6, placed(6, solid, 0..2, 2)),
                ],
                markers: Vec::new(),
                audio_mix: kinewright_core::AudioMix::default(),
                fps,
                resolution: (64, 64),
                duration: TimeCode(8),
            }],
            duration: TimeCode(8),
            fps,
            resolution: (64, 64),
            ..Document::default()
        };
        document.validate().unwrap();
        let runs = |export| {
            let runs = shot_picture_runs(&document, export, |_| Ok::<_, MediaError>(())).unwrap();
            let titles = runs
                .into_iter()
                .filter(|run| run.picture != ShotPicture::Solid);
            titles
                .map(|run| {
                    let clip = run.clip_path.last().unwrap().0;
                    let frames = run.project.start.0..run.project.end.0;
                    for placed in &run.placed {
                        if clip == 2 || run.picture == ShotPicture::HiddenByMatte {
                            assert_eq!(placed.bounds, Err(OverlayUnknown::TrackMatte));
                        } else {
                            assert!(placed.bounds.is_ok(), "{run:?}");
                        }
                    }
                    assert_eq!(run.placed.is_empty(), export.is_none());
                    (clip, frames, run.picture == ShotPicture::HiddenByMatte)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(None), [(2, 0..8, false), (5, 2..4, false)]);
        assert_eq!(
            runs(Some((64, 64))),
            [
                (2, 0..8, false),
                (5, 0..2, true),
                (5, 2..4, false),
                (5, 4..8, true)
            ]
        );
    }
}
