//! Where the parents of layers take them, in the old frame and the new one.

use std::collections::BTreeMap;

use super::{Affine, keep_shapes, pixels, shape, view_effects};
use crate::{Clip, CompositeId, Document, Parents, Placement, TimeCode};

/// Only a change to a parent's fit needs another copy of its effects.
pub(super) fn refitted(document: &Document, to: (u32, u32), keep: bool) -> Option<Document> {
    if !keep || !document.every_clip().any(|clip| clip.parent.is_some()) {
        return None;
    }
    let mut after = document.clone();
    keep_shapes(&mut after, to);
    Some(after)
}

pub(super) type Carriers<'a> = [Parents<'a>; 2];

/// Keep both chains available at every frame of an animated shape.
pub(super) fn carried<'a>(
    document: &'a Document,
    after: &'a Document,
    to: (u32, u32),
) -> BTreeMap<CompositeId, Carriers<'a>> {
    let mut found = BTreeMap::new();
    for (old, mut new) in document.timelines().zip(after.timelines()) {
        if old.resolution == document.resolution {
            new.resolution = to;
        }
        let clips = || old.video_clips().filter(|clip| clip.parent.is_some());
        if clips().next().is_some() {
            found.insert(
                old.id,
                [old, new].map(|timeline| Parents::of(timeline, clips())),
            );
        }
    }
    found
}

/// Shifts and pivots in the chain are shares of the frame. Keys replace
/// the stored value, including when every key is neutral.
pub(super) fn uses_resized_side(clip: &Clip, [width, height]: [bool; 2]) -> bool {
    if let Some(link) = &clip.parent {
        let [x, y] = link.offset.shift;
        if (width && x != 0) || (height && y != 0) {
            return true;
        }
    }
    view_effects(clip, "transform").any(|effect| {
        let uses = |name: &str, neutral| match effect.keyframes.get(name) {
            Some(curve) => curve.keyframes.iter().any(|key| key.value != neutral),
            None => effect.static_integer_parameter(name).unwrap_or(neutral) != neutral,
        };
        (width
            && (uses("x_percent", 0)
                || uses("x_basis_points", 0)
                || uses("anchor_x_basis_points", 5_000)))
            || (height
                && (uses("y_percent", 0)
                    || uses("y_basis_points", 0)
                    || uses("anchor_y_basis_points", 5_000)))
    })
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

pub(super) fn carrier_at(parents: &Parents<'_>, clip: &Clip, local: TimeCode) -> Affine {
    let at = TimeCode(clip.timeline_start.0.saturating_add(local.0));
    parents.carrier(clip, at).map_or(Affine::NOTHING, |by| {
        Affine::carrier(&by, parents.timeline().resolution)
    })
}
