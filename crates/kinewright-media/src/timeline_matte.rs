//! MO5: which layers of a frame are shaped by another track, and by what.

use kinewright_core::{Clip, ClipId, MatteChannel, MediaError, TRACK_MATTE_DEPTH_MAX, TrackId};

use crate::timeline::{TimelineVisualLayer, TransitionRenderParams};

/// A layer and what shapes it.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineMattedLayer {
    /// The clip's own layer, never itself [`TimelineVisualLayer::Matted`].
    pub layer: Box<TimelineVisualLayer>,
    pub matte: TimelineMatte,
}

/// What a clip takes its shape from at one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineMatte {
    pub track: TrackId,
    pub channel: MatteChannel,
    pub invert: bool,
    /// What the track shows, its own matte included. `None` when it shows
    /// nothing, which is kept only for a clip that also moves the picture
    /// below it.
    pub source: Option<Box<TimelineVisualLayer>>,
}

impl TimelineVisualLayer {
    /// This layer without what shapes it.
    #[must_use]
    pub fn unmatted(&self) -> &Self {
        match self {
            Self::Matted(matted) => &matted.layer,
            layer => layer,
        }
    }

    /// Change the graphic while keeping the matte attached.
    pub(crate) fn unmatted_mut(&mut self) -> &mut Self {
        match self {
            Self::Matted(matted) => &mut matted.layer,
            layer => layer,
        }
    }

    /// The transition of the clip this layer was resolved from.
    pub(crate) fn transition(&self) -> TransitionRenderParams {
        match self {
            Self::Video(layer) => layer.transition,
            Self::Title(layer) => layer.transition,
            Self::Solid(layer) => layer.transition,
            Self::Adjustment(layer) => layer.transition,
            Self::Composite(layer) => layer.transition,
            Self::Matted(matted) => matted.layer.transition(),
            Self::Shape(layer) => layer.transition,
            Self::Particles(layer) => layer.transition,
            Self::Model(layer) => layer.transition,
        }
    }

    /// Whether the layer pushes what is below it across the frame, which it
    /// does wherever it is itself transparent too.
    fn moves_the_picture_below(&self) -> bool {
        self.transition().backdrop.is_some()
    }
}

/// Resolve one timeline's active clips, bottom to top, into its layers. A
/// track that one of them uses as its matte is not a layer of its own.
/// `resolve` gives a clip's layer before any matte. For a timing probe
/// `placement` names the clip whose position matters even if hidden.
pub(crate) fn shaped_layers(
    active: &[(TrackId, &Clip)],
    placement: Option<ClipId>,
    resolve: impl Fn(TrackId, &Clip) -> Result<TimelineVisualLayer, MediaError>,
) -> Result<Vec<TimelineVisualLayer>, MediaError> {
    let used = |track| {
        (active.iter()).any(|(_, clip)| clip.track_matte.is_some_and(|matte| matte.track == track))
    };
    let mut layers = Vec::new();
    for (track, clip) in active {
        if !used(*track) {
            layers.extend(shaped_layer(
                active,
                *track,
                clip,
                &resolve,
                0,
                placement == Some(clip.id),
            )?);
        }
    }
    Ok(layers)
}

/// One clip's layer, or `None` when an empty matte leaves nothing of it.
/// `depth` counts the mattes followed to reach it.
fn shaped_layer(
    active: &[(TrackId, &Clip)],
    track: TrackId,
    clip: &Clip,
    resolve: &impl Fn(TrackId, &Clip) -> Result<TimelineVisualLayer, MediaError>,
    depth: usize,
    keep_position: bool,
) -> Result<Option<TimelineVisualLayer>, MediaError> {
    let Some(matte) = clip.track_matte else {
        return resolve(track, clip).map(Some);
    };
    if depth >= TRACK_MATTE_DEPTH_MAX {
        return Err(MediaError::Backend(format!(
            "track {track} follows more than {TRACK_MATTE_DEPTH_MAX} mattes in a row"
        )));
    }
    let source = match active.iter().find(|(track, _)| *track == matte.track) {
        Some((track, clip)) => shaped_layer(active, *track, clip, resolve, depth + 1, false)?,
        None => None,
    };
    // An adjustment alone on a track has nothing to adjust, so it shows nothing.
    let source = source
        .filter(|source| !matches!(source.unmatted(), TimelineVisualLayer::Adjustment(_)))
        .map(Box::new);
    let layer = resolve(track, clip)?;
    if source.is_none() {
        if matte.invert || keep_position {
            return Ok(Some(layer));
        }
        if !layer.moves_the_picture_below() {
            return Ok(None);
        }
    }
    Ok(Some(TimelineVisualLayer::Matted(TimelineMattedLayer {
        layer: Box::new(layer),
        matte: TimelineMatte {
            track: matte.track,
            channel: matte.channel,
            invert: matte.invert,
            source,
        },
    })))
}
