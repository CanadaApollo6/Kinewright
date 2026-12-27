//! The picture size and frame rate of the whole project.
//!
//! Layers keep their share of the frame, so a new size moves them with it.
//! [`size_change`] says what a size does before it is chosen.

mod size;

pub use size::{FormatCheck, PlacedLayer, SizeChange, layer_places, size_change};
pub(crate) use size::{clips_that_grow, largest_crop};

use std::collections::BTreeSet;

use crate::{CompositeId, Document, MAIN_TIMELINE, OpError, Rational};

/// The shortest and longest side a project can be given. Longer sides are more
/// than a graphics device must be able to draw.
pub const PROJECT_SIDE_RANGE: std::ops::RangeInclusive<u32> = 16..=8_192;
/// The highest frame rate a project can be given.
pub const PROJECT_MAX_FPS: u32 = 240;

/// What in the project counts frames at its rate, so that the rate cannot
/// change. `None` when nothing does. Mixer keys need no line of their own: they
/// lie before the end of the last clip.
#[must_use]
pub fn frame_rate_use(document: &Document) -> Option<&'static str> {
    let clips_on = |main: bool| {
        (document.timelines())
            .filter(|timeline| (timeline.id == MAIN_TIMELINE) == main)
            .any(|timeline| timeline.tracks.iter().any(|track| !track.clips.is_empty()))
    };
    if clips_on(true) {
        Some("clips on the timeline")
    } else if clips_on(false) {
        Some("clips in composite shots")
    } else if document
        .timelines()
        .any(|timeline| !timeline.markers.is_empty())
    {
        Some("markers")
    } else if !document.motion_tracks.is_empty() {
        Some("motion tracks")
    } else if !document.catalog.sync_groups.is_empty() {
        Some("synced cameras")
    } else {
        None
    }
}

fn check_size((width, height): (u32, u32)) -> Result<(), OpError> {
    let legal = |side: u32| PROJECT_SIDE_RANGE.contains(&side) && side.is_multiple_of(2);
    if legal(width) && legal(height) {
        Ok(())
    } else {
        Err(OpError::UnsupportedProjectSize { width, height })
    }
}

fn check_rate(fps: Rational) -> Result<(), OpError> {
    let (numerator, denominator) = (u64::from(fps.numerator()), u64::from(fps.denominator()));
    let legal = fps.is_valid()
        && numerator >= denominator
        && numerator <= denominator * u64::from(PROJECT_MAX_FPS);
    if legal {
        Ok(())
    } else {
        Err(OpError::UnsupportedProjectRate)
    }
}

/// Why the project cannot be given this format, without changing anything. The
/// parts that stay as they are can always stay. [`Operation::SetProjectFormat`]
/// asks the same.
///
/// # Errors
///
/// Returns the refusal the operation would give.
///
/// [`Operation::SetProjectFormat`]: crate::Operation::SetProjectFormat
pub fn check_format(
    document: &Document,
    resolution: (u32, u32),
    fps: Rational,
) -> Result<(), OpError> {
    let main = (document.timelines())
        .find(|timeline| timeline.id == MAIN_TIMELINE)
        .unwrap_or_else(|| document.timeline());
    if resolution != main.resolution {
        check_size(resolution)?;
    }
    if fps != main.fps {
        check_rate(fps)?;
        if let Some(holds) = frame_rate_use(document) {
            return Err(OpError::ProjectRateInUse(holds));
        }
    }
    Ok(())
}

/// One size decision for the preview, parent placement, crops and undo reservation.
pub(crate) struct Resize {
    from: (u32, u32),
    to: (u32, u32),
    screens: BTreeSet<CompositeId>,
}

impl Resize {
    pub(crate) fn new(document: &Document, to: (u32, u32)) -> Self {
        let from = document
            .timelines()
            .find(|t| t.id == MAIN_TIMELINE)
            .map_or(document.resolution, |t| t.resolution);
        Self {
            from,
            to,
            screens: screen_only_shots(document),
        }
    }

    fn size(&self, id: CompositeId, current: (u32, u32)) -> (u32, u32) {
        if current == self.from && !self.screens.contains(&id) {
            self.to
        } else {
            current
        }
    }
}

/// The main timeline and unused shots follow the project as usual. Walk
/// ordinary video placements from those roots. Any picture left over can
/// only be reached through a model screen, whose shape the model fixes.
fn screen_only_shots(document: &Document) -> BTreeSet<CompositeId> {
    if document.model_assets.is_empty() {
        return BTreeSet::new();
    }
    let mut shown: BTreeSet<_> = document
        .timelines()
        .flat_map(|timeline| timeline.video_clips())
        .filter_map(|clip| clip.content.pictured_shot())
        .collect();
    // Each pass reaches at least one more level, regardless of storage order.
    loop {
        let before = shown.len();
        for timeline in document.timelines() {
            if !shown.contains(&timeline.id) {
                for id in timeline
                    .video_clips()
                    .filter_map(|clip| clip.content.composite())
                {
                    shown.remove(&id);
                }
            }
        }
        if shown.len() == before {
            return shown;
        }
    }
}

/// Give the project a size and a rate, whichever timeline `document` is at.
pub(crate) fn set(
    document: &mut Document,
    resolution: (u32, u32),
    fps: Rational,
    keep_shapes: bool,
) -> Result<(), OpError> {
    let open = document.enter(MAIN_TIMELINE)?;
    check_format(document, resolution, fps)?;
    let old = (document.resolution, document.fps);
    if resolution != old.0 {
        let resize = Resize::new(document, resolution);
        if keep_shapes {
            size::keep_shapes(document, &resize);
        }
        for shot in &mut document.composites {
            shot.resolution = resize.size(shot.id, shot.resolution);
        }
        document.resolution = resolution;
    }
    if fps != old.1 {
        for shot in &mut document.composites {
            if shot.fps == old.1 {
                shot.fps = fps;
            }
        }
        document.fps = fps;
    }
    document.enter(open)?;
    Ok(())
}

#[cfg(test)]
mod matte_tests;
#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod tests;
