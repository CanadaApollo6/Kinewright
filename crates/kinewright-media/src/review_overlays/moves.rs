//! What a title shows while its letters are on their way.
//!
//! A frame with letters on their way has a place of its own, and may show very
//! little. It is compared with the frame the title should draw, like any other,
//! but it is no extreme of where the overlay stands. Faint letters can
//! expose an early or late cue when the picture gives enough contrast.
use std::collections::{BTreeMap, BTreeSet};

use kinewright_core::{
    Clip, ClipContent, ClipId, Document, Title, output_review::ReviewExpectations, title_drawing,
};

use super::{
    BoundaryProbe, FrameBoundsRun, TitlePixelBounds, Unscheduled, bounds_area,
    output_frame_to_project_at,
};
use crate::{render::boundary_layer, review_shot_bounds::ShotOverlayPlacer};

/// The least of an overlay a frame must show to be sure to measure it.
pub(super) const ENOUGH: f32 = 0.5;

/// How much of an overlay one frame shows, from 0 to 1.
#[derive(Clone, Copy)]
pub(super) struct Shown {
    pub score: f32,
    /// Approximate opening, used only to choose a timing reference.
    pub mask_area: f32,
    /// Whether letters are on their way.
    pub moving: bool,
    /// The moving letters would draw here if the matte track were present.
    pub ink_behind_gap: bool,
}

impl Shown {
    pub(super) const FULL: Self = Self {
        score: 1.0,
        mask_area: 1.0,
        moving: false,
        ink_behind_gap: false,
    };

    /// What a title shows by itself, evaluated at a frame.
    pub(super) fn of(title: &Title, raster: (u32, u32)) -> Self {
        let drawing = has_moves(title)
            .then(|| title_drawing(title, raster))
            .flatten();
        drawing.map_or(Self::FULL, |drawing| Self {
            score: drawing.shown,
            moving: drawing.moving,
            ..Self::FULL
        })
    }
}

fn has_moves(title: &Title) -> bool {
    (title.lettering.as_ref()).is_some_and(|held| held.entrance.is_some() || held.exit.is_some())
}

/// The frames with letters on their way and how much each shows.
pub(super) fn moving_frames<E>(
    clip: &Clip,
    frames: &BTreeSet<u64>,
    shown: impl Fn(u64) -> Result<Shown, E>,
) -> Result<BTreeMap<u64, Shown>, E> {
    let mut moving = BTreeMap::new();
    if matches!(&clip.content, ClipContent::Title(title) if has_moves(title)) {
        for &frame in frames {
            let shown = shown(frame)?;
            if shown.moving {
                moving.insert(frame, shown);
            }
        }
    }
    Ok(moving)
}

/// The groups of frames of which one each must be measured: the extremes of
/// where the overlay stands, and every stretch with letters on their way.
pub(super) fn extreme_buckets(
    runs: &[FrameBoundsRun],
    moving: &BTreeMap<u64, Shown>,
) -> Vec<BTreeSet<u64>> {
    if moving.is_empty() {
        return super::compute_extreme_buckets(runs);
    }
    let still: Vec<_> = runs
        .iter()
        .flat_map(|run| {
            let frames = run.frames.clone().filter(|it| !moving.contains_key(it));
            frames.map(|frame| FrameBoundsRun {
                frames: frame..frame + 1,
                bounds: run.bounds,
            })
        })
        .collect();
    let mut buckets = super::compute_extreme_buckets(&still);
    let mut stretch = BTreeSet::new();
    let mut last = None;
    for (&frame, view) in moving {
        if last.is_some_and(|last| last + 1 != frame) {
            buckets.push(std::mem::take(&mut stretch));
        }
        last = Some(frame);
        if view.score >= ENOUGH {
            stretch.insert(frame);
        }
    }
    buckets.push(stretch);
    buckets.retain(|bucket| !bucket.is_empty());
    buckets
}

/// The letters may be missing on the first or last frame but the whole
/// title can move too. Look for readable letters at that position.
pub(super) fn placed_at_edge(
    document: &Document,
    expectations: &ReviewExpectations,
    (clip, through): (&Clip, &[ClipId]),
    best: u64,
    edge: u64,
) -> Result<Option<TitlePixelBounds>, Unscheduled> {
    if through.is_empty()
        && clip.parent.is_none()
        && clip.transition_in.is_none()
        && clip
            .effects
            .iter()
            .all(|effect| effect.keyframes.is_empty() && effect.enabled_curve.is_none())
    {
        return Ok(None);
    }
    let path = [through, &[clip.id]].concat();
    let at = |frame| output_frame_to_project_at(frame, expectations, document);
    let placement_at = at(edge)?;
    let Some(layer) = boundary_layer(document, &path, (at(best)?, placement_at))
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    ShotOverlayPlacer::new(document, expectations.raster)
        .place(&[layer], &path, placement_at)
        .transpose()
        .map_err(|why| why.words().into())
}

/// Where to look outside a cue for a title whose letters are on their way on
/// its first or last frame: for that frame, when enough of it shows, and for
/// the frame that shows the most.
pub(super) fn push_probes(
    probes: &mut Vec<BoundaryProbe>,
    outside_frame: u64,
    (best, best_bounds): (u64, TitlePixelBounds),
    (edge, edge_bounds): (u64, TitlePixelBounds),
    min_support_pixels: usize,
) {
    let mut push = |frame, bounds| {
        probes.push(BoundaryProbe {
            schedule_index: 0,
            faint_edge: false,
            outside_frame,
            visibility_in_cue_frame: frame,
            placement_in_cue_frame: frame,
            bounds,
        });
    };
    if edge != best && bounds_area(edge_bounds) >= min_support_pixels {
        push(edge, edge_bounds);
    }
    push(best, best_bounds);
}
