//! What a prepared change of the project's format does, for the preview, and
//! what the person is asked before one.

use std::collections::{BTreeMap, BTreeSet};

use kinewright_core::{ClipId, CompositeId, Document, Operation, PlacedLayer, Rational};
use kinewright_core::{FormatCheck, layer_places, size_change};
use serde_json::{Value, json};

/// The most entries of one list. `total` counts them all.
const LISTED: usize = 100;

/// What the new picture sizes of a plan do, each to the project as the steps
/// before it leave it. `None` when no step changes the size. A clip is listed
/// once for each thing that happens to it. Clip and composite ids are the
/// project's; lengths are pixels, before the first change that moves the layer
/// and after the last one while it is there.
pub(crate) fn preview(before: &Document, operations: &[Operation]) -> Option<Value> {
    let last = operations.iter().rposition(sets_format)?;
    let mut document = before.clone();
    let mut done = Done::default();
    for operation in &operations[..=last] {
        let resolution = document.resolution;
        if let Operation::SetProjectFormat {
            resolution: to,
            keep_shapes,
            ..
        } = operation.edit()
            && *to != resolution
        {
            done.resize(&document, *to, *keep_shapes);
        }
        operation.apply_to_unpublished(&mut document).ok()?;
        if document.resolution != resolution {
            done.settle(&document);
        }
    }
    done.sizes.then(|| done.told())
}

fn sets_format(operation: &Operation) -> bool {
    matches!(operation.edit(), Operation::SetProjectFormat { .. })
}

/// Entries in the order they came, each once.
struct Once<T>(Vec<T>, BTreeSet<T>);

impl<T> Default for Once<T> {
    fn default() -> Self {
        Self(Vec::new(), BTreeSet::new())
    }
}

impl<T: Copy + Ord> Once<T> {
    fn extend(&mut self, entries: impl IntoIterator<Item = T>) {
        let new = entries.into_iter().filter(|entry| self.1.insert(*entry));
        self.0.extend(new);
    }
}

/// What the changes of size so far did.
#[derive(Default)]
struct Done {
    sizes: bool,
    /// `None` until a step does that to clips.
    kept: Option<Once<ClipId>>,
    stretched: Option<Once<ClipId>>,
    moved: Vec<PlacedLayer>,
    /// Where each clip is in `moved`.
    places: BTreeMap<ClipId, usize>,
    checks: Once<(ClipId, FormatCheck)>,
    titles: BTreeSet<ClipId>,
    resized: Once<CompositeId>,
    others: Once<CompositeId>,
}

impl Done {
    fn resize(&mut self, document: &Document, to: (u32, u32), keep_shapes: bool) {
        let change = size_change(document, to, keep_shapes);
        self.sizes = true;
        let shapes = if keep_shapes {
            &mut self.kept
        } else {
            &mut self.stretched
        };
        let clips = change.stretched.into_iter().map(|(_, clip)| clip);
        shapes.get_or_insert_default().extend(clips);
        for layer in change.placed {
            if let Some(&place) = self.places.get(&layer.clip) {
                self.moved[place].moves |= layer.moves;
            } else {
                self.places.insert(layer.clip, self.moved.len());
                self.moved.push(layer);
            }
        }
        self.checks
            .extend((change.checks.into_iter()).map(|(_, clip, check)| (clip, check)));
        self.titles
            .extend(change.titles.into_iter().map(|(_, clip)| clip));
        self.resized.extend(change.shots);
        self.others.extend(change.other_shots);
    }

    /// Take where the moved layers are after a change. It may not list one that
    /// it leaves in place or makes fill the frame.
    fn settle(&mut self, document: &Document) {
        let moved = self.places.keys().copied().collect();
        for (clip, (position, size)) in layer_places(document, &moved) {
            let layer = &mut self.moved[self.places[&clip]];
            (layer.position[1], layer.size[1]) = (position, size);
        }
    }

    fn told(self) -> Value {
        let moved: Vec<_> = (self.moved.iter())
            .filter(|layer| {
                layer.position[0] != layer.position[1] || layer.size[0] != layer.size[1]
            })
            .map(|layer| {
                json!({
                    "clip": layer.clip,
                    "position": layer.position,
                    "size": layer.size,
                    "moves": layer.moves,
                })
            })
            .collect();
        let checks =
            (self.checks.0.iter()).map(|(clip, check)| json!({"clip": clip, "check": check}));
        let resized = &self.resized.1;
        let kept: Vec<_> = (self.others.0.iter())
            .filter(|shot| !resized.contains(shot))
            .collect();
        let mut told = json!({
            "moved_layers": list(moved.into_iter()),
            "to_check": list(checks),
            "titles_laid_out_again": self.titles.len(),
            "resized_composites": list(self.resized.0.iter().map(|shot| json!(shot))),
            "kept_composites": list(kept.iter().map(|shot| json!(shot))),
        });
        for (shapes, clips) in [
            ("cropped_or_fitted_clips", self.kept),
            ("stretched_clips", self.stretched),
        ] {
            if let Some(clips) = clips {
                told[shapes] = list(clips.0.iter().map(|clip| json!(clip)));
            }
        }
        told
    }
}

fn list(entries: impl ExactSizeIterator<Item = Value>) -> Value {
    json!({"total": entries.len(), "listed": entries.take(LISTED).collect::<Vec<_>>()})
}

/// The old and the new format, when any of the edits changes the one of a
/// project with clips. What it did to them stays when a later edit changes it
/// back. `None` too when the edits do not apply: Core applies them the same
/// way, and refuses them all.
pub(crate) fn changed(before: &Document, operations: &[Operation]) -> Option<String> {
    if !operations.iter().any(sets_format) {
        return None;
    }
    let old = (before.resolution, before.fps);
    let mut document = before.clone();
    let mut away = None;
    let mut asks = false;
    for operation in operations {
        let format = (document.resolution, document.fps);
        let has_clips = sets_format(operation) && document.every_clip().next().is_some();
        operation.apply_to_unpublished(&mut document).ok()?;
        let new = (document.resolution, document.fps);
        asks |= has_clips && format != new;
        if new != old {
            away.get_or_insert(new);
        }
    }
    let new = (document.resolution, document.fps);
    let (to, back) = if new == old {
        (away?, " and back")
    } else {
        (new, "")
    };
    asks.then(|| format!("from {} to {}{back}", label(old), label(to)))
}

fn label(((width, height), fps): ((u32, u32), Rational)) -> String {
    let rate = f64::from(fps.numerator()) / f64::from(fps.denominator());
    let rate = format!("{rate:.3}");
    let rate = rate.trim_end_matches('0').trim_end_matches('.');
    format!("{width}x{height} at {rate} fps")
}

#[cfg(test)]
#[path = "project_format_tests.rs"]
mod tests;
