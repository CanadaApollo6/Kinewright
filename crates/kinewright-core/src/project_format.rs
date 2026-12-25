//! The picture size and frame rate of the whole project.
//!
//! Layers keep their share of the frame, so a new size moves them with it.
//! [`size_change`] says what a size does before it is chosen.

mod size;

pub use size::{FormatCheck, PlacedLayer, SizeChange, size_change};
pub(crate) use size::{clips_that_grow, largest_crop};

use crate::{Document, MAIN_TIMELINE, OpError, Rational};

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
    let has_clips = |tracks: &[crate::Track]| tracks.iter().any(|track| !track.clips.is_empty());
    if has_clips(&document.tracks) {
        Some("clips on the timeline")
    } else if (document.composites.iter()).any(|shot| has_clips(&shot.tracks)) {
        Some("clips in composite shots")
    } else if document
        .timelines()
        .any(|timeline| !timeline.markers.is_empty())
    {
        Some("markers")
    } else if !document.motion_tracks.is_empty() {
        Some("motion tracks")
    } else if !document.catalog.sync_groups.is_empty() {
        Some("synchronized angles")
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

/// Give the project a size and a rate, whichever timeline `document` is at.
pub(crate) fn set(
    document: &mut Document,
    resolution: (u32, u32),
    fps: Rational,
    keep_shapes: bool,
) -> Result<(), OpError> {
    let open = document.enter(MAIN_TIMELINE)?;
    let old = (document.resolution, document.fps);
    if resolution != old.0 {
        check_size(resolution)?;
        if keep_shapes {
            size::keep_shapes(document, resolution);
        }
        for shot in &mut document.composites {
            if shot.resolution == old.0 {
                shot.resolution = resolution;
            }
        }
        document.resolution = resolution;
    }
    if fps != old.1 {
        check_rate(fps)?;
        if let Some(holds) = frame_rate_use(document) {
            return Err(OpError::ProjectRateInUse(holds));
        }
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
