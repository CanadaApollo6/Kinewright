//! What a prepared change of the project's format does, for the preview, and
//! what the person is asked before one.

use kinewright_core::{Document, Operation, Rational, size_change};
use serde_json::{Value, json};

/// The most entries of one list. `total` counts them all.
const LISTED: usize = 100;

/// What the whole plan does to the project as it is now, by giving it the size
/// it ends with. `None` when that is the size it has. Clip and composite ids
/// are the project's; lengths are pixels, before and after.
pub(crate) fn preview(before: &Document, operations: &[Operation]) -> Option<Value> {
    let mut size = before.resolution;
    let mut keep_shapes = false;
    for operation in operations {
        if let Operation::SetProjectFormat {
            resolution,
            keep_shapes: keep,
            ..
        } = operation.edit()
            && *resolution != size
        {
            (size, keep_shapes) = (*resolution, *keep);
        }
    }
    if size == before.resolution {
        return None;
    }
    let change = size_change(before, size, keep_shapes);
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

/// The old and the new format, when the edits give a project with clips another
/// one. `None` too when they do not apply.
pub(crate) fn changed(before: &Document, operations: &[Operation]) -> Option<String> {
    let sets_format =
        |operation: &Operation| matches!(operation.edit(), Operation::SetProjectFormat { .. });
    if !operations.iter().any(sets_format) {
        return None;
    }
    let mut document = before.clone();
    let mut asks = false;
    for operation in operations {
        let format = (document.resolution, document.fps);
        let has_clips = sets_format(operation) && document.every_clip().next().is_some();
        operation.apply(&mut document).ok()?;
        asks |= has_clips && format != (document.resolution, document.fps);
    }
    let [old, new] = [before, &document].map(|document| label(document.resolution, document.fps));
    let changes = before.resolution != document.resolution || before.fps != document.fps;
    (asks && changes).then(|| format!("from {old} to {new}"))
}

fn label((width, height): (u32, u32), fps: Rational) -> String {
    let rate = f64::from(fps.numerator()) / f64::from(fps.denominator());
    let rate = format!("{rate:.3}");
    let rate = rate.trim_end_matches('0').trim_end_matches('.');
    format!("{width}x{height} at {rate} fps")
}

#[cfg(test)]
#[path = "project_format_tests.rs"]
mod tests;
