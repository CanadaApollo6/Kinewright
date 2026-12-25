//! What a prepared change of the project's picture size does, for the preview.

use kinewright_core::{Document, Operation, apply_batch, size_change};
use serde_json::{Value, json};

/// The most entries of one list. `total` counts them all.
const LISTED: usize = 100;

/// `None` when no operation changes the size. Clip and composite ids are the
/// project's; lengths are pixels, before and after.
pub(crate) fn preview(before: &Document, operations: &[Operation]) -> Option<Value> {
    let (index, to, keep_shapes) =
        (operations.iter().enumerate()).find_map(|(index, operation)| match operation.edit() {
            Operation::SetProjectFormat {
                resolution,
                keep_shapes,
                ..
            } => Some((index, *resolution, *keep_shapes)),
            _ => None,
        })?;
    let mut document = before.clone();
    // An empty batch is an error.
    if index > 0 {
        apply_batch(&mut document, &operations[..index]).ok()?;
    }
    let change = size_change(&document, to, keep_shapes);
    let stretched = change.stretched.iter().map(|(_, clip)| json!(clip));
    let moved = change.placed.iter().map(|layer| {
        json!({
            "clip": layer.clip,
            "position": layer.position,
            "size": layer.size,
            "moves": layer.moves,
        })
    });
    let checks =
        (change.checks.iter()).map(|(_, clip, check)| json!({"clip": clip, "check": check}));
    let shapes = if keep_shapes {
        "cropped_or_fitted_clips"
    } else {
        "stretched_clips"
    };
    Some(json!({
        shapes: list(stretched),
        "moved_layers": list(moved),
        "to_check": list(checks),
        "titles_laid_out_again": change.titles,
        "resized_composites": list(change.shots.iter().map(|shot| json!(shot))),
        "kept_composites": list(change.other_shots.iter().map(|shot| json!(shot))),
    }))
}

fn list(entries: impl ExactSizeIterator<Item = Value>) -> Value {
    json!({"total": entries.len(), "listed": entries.take(LISTED).collect::<Vec<_>>()})
}
