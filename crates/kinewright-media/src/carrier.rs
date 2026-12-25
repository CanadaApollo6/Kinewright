//! Layer parenting: what the parents of a layer do to its picture, in the form
//! the renderer takes. Core works it out in fixed point; see
//! `docs/MO3-COMPOSITE-SHOTS.md`, "Layer parenting".
#![allow(
    clippy::many_single_char_names,
    reason = "the four parts of a matrix and the two of a point"
)]

use kinewright_core::{Clip, Parents, Placement, TimeCode, Timeline};

/// Moves a layer once its own transform placed it, in clip space: from -1 to 1
/// across the frame, with y up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Carrier {
    /// `x = [0]*x + [1]*y + [2]` and `y = [3]*x + [4]*y + [5]`.
    pub rows: [f32; 6],
}

impl Carrier {
    const NOTHING: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    /// Closer to nothing than this moves no pixel of an 8K frame by a
    /// hundredth, so the layer keeps its exact samples.
    const NEGLIGIBLE: f64 = 1e-6;

    /// What the parents of `clip` do at a frame of their timeline. `None` when
    /// it has none, or when they leave it where it is.
    pub(crate) fn of(parents: &Parents<'_>, clip: &Clip, at: TimeCode) -> Option<Self> {
        let placement = parents.carrier(clip, at)?;
        Self::new(&placement, parents.timeline().resolution)
    }

    /// The same for one clip.
    pub(crate) fn on(timeline: Timeline<'_>, clip: &Clip, at: TimeCode) -> Option<Self> {
        let placement = timeline.carrier(clip, at)?;
        Self::new(&placement, timeline.resolution)
    }

    fn new(placement: &Placement, frame: (u32, u32)) -> Option<Self> {
        let [a, b, x, c, d, y] = placement.shares(frame);
        let rows = [a, -b, 2.0 * x, -c, d, -2.0 * y];
        let moves = (rows.iter().zip(Self::NOTHING))
            .any(|(part, nothing)| (part - nothing).abs() > Self::NEGLIGIBLE);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "the graphics card works in single precision"
        )]
        moves.then(|| Self {
            rows: rows.map(|part| part as f32),
        })
    }

    /// Shift the carried layer by shares of the frame, y down.
    #[must_use]
    pub(crate) fn shifted(mut self, [x, y]: [f32; 2]) -> Self {
        self.rows[2] += 2.0 * x;
        self.rows[5] -= 2.0 * y;
        self
    }
}

/// Take a point back to where the layer's own transform put it. `rows` are a
/// [`Carrier`]'s. A layer without an area has no such point.
pub(crate) fn uncarried(rows: [f32; 6], [x, y]: [f64; 2]) -> Option<[f64; 2]> {
    let [a, b, across, c, d, up] = rows.map(f64::from);
    let area = a * d - b * c;
    let (x, y) = (x - across, y - up);
    (area != 0.0).then(|| [(d * x - b * y) / area, (a * y - c * x) / area])
}

/// Where the parents take a point.
pub(crate) fn carried(rows: [f32; 6], [x, y]: [f64; 2]) -> [f64; 2] {
    let [a, b, across, c, d, up] = rows.map(f64::from);
    [a * x + b * y + across, c * x + d * y + up]
}
