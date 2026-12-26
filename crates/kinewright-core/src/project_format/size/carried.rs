//! Where the parents of layers take them, in the old frame and the new one.

use std::collections::BTreeMap;

use super::{Affine, Key, keep_shapes, pixels, shape};
use crate::{Document, Parents, Placement, TimeCode, TrackKind};

/// A layer that follows another one, or that has an offset.
pub(super) struct Carried {
    /// What its parents do at its first frame, in pixels from the middle of
    /// the old and the new frame.
    pub by: [Affine; 2],
    /// Whether the keys of a parent move it from there.
    pub moves: bool,
}

/// Every carried layer. Nothing is copied when there are none.
pub(super) fn carried(document: &Document, to: (u32, u32), keep: bool) -> BTreeMap<Key, Carried> {
    let mut found = BTreeMap::new();
    let mut links = (document.every_clip()).filter(|clip| clip.parent.is_some());
    if links.next().is_none() {
        return found;
    }
    let mut after = document.clone();
    if keep {
        keep_shapes(&mut after, to);
    }
    for shot in &mut after.composites {
        if shot.resolution == document.resolution {
            shot.resolution = to;
        }
    }
    after.resolution = to;
    for (old, new) in document.timelines().zip(after.timelines()) {
        let clips = || {
            (old.tracks.iter())
                .filter(|track| track.kind == TrackKind::Video)
                .flat_map(|track| &track.clips)
                .filter(|clip| clip.parent.is_some())
        };
        // The links are the same in both.
        let parents = [old, new].map(|timeline| Parents::of(timeline, clips()));
        for clip in clips() {
            let by = [old, new].map(|timeline| timeline.resolution);
            let by = [0, 1].map(|size| {
                (parents[size].carrier(clip, clip.timeline_start))
                    .map_or(Affine::NOTHING, |carrier| {
                        Affine::carrier(&carrier, by[size])
                    })
            });
            let moves = parents[0].above(clip).any(super::moves);
            found.insert((old.id, clip.id), Carried { by, moves });
        }
    }
    found
}

impl Affine {
    pub(super) const NOTHING: Self = Self {
        turn: [[1.0, 0.0], [0.0, 1.0]],
        at: [0.0; 2],
    };

    /// From pixels to pixels, both from the middle of the frame.
    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    pub(super) fn carrier(placement: &Placement, frame: (u32, u32)) -> Self {
        let [a, b, x, c, d, y] = placement.shares(frame);
        let [width, height] = pixels(frame);
        let shape = shape(frame);
        Self {
            turn: [[a, b * shape], [c / shape, d]],
            at: [x * width, y * height],
        }
    }
}

/// Where a layer is at its first frame, for [`super::layer_places`].
pub(super) fn first_frame(parents: &Parents<'_>, clip: &crate::Clip, frame: (u32, u32)) -> Affine {
    let at: TimeCode = clip.timeline_start;
    (parents.carrier(clip, at)).map_or(Affine::NOTHING, |by| Affine::carrier(&by, frame))
}
