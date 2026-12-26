//! MO3: what the timeline tools need to know about composite shots.
//!
//! Most of them work on one timeline, the main one. These helpers let each say
//! plainly where a shot is in the way instead of passing over it.

use std::collections::BTreeSet;

use kinewright_core::{ClipId, CompositeId, Document, MAIN_TIMELINE, TrackId};
use serde_json::{Map, Value};

pub(crate) use crate::orchestration::policy::shot_has_sound as has_sound;

/// How a composite shot is named to a person: its id and its name.
pub(crate) fn label(document: &Document, id: CompositeId) -> String {
    document
        .composite_name(id)
        .map_or_else(|| id.to_string(), |name| format!("{id} ({name:?})"))
}

/// Clips of this timeline that show a composite shot.
pub(crate) fn shown(document: &Document) -> Vec<(ClipId, CompositeId)> {
    document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter_map(|clip| Some((clip.id, clip.content.composite()?)))
        .collect()
}

/// Capabilities that read recordings, titles or cuts clip by clip on the main
/// timeline. What is inside a composite shot is not in their answer.
const MAIN_TIMELINE_READERS: [&str; 11] = [
    "get_timeline_transcript",
    "check_dialogue_cut",
    "get_timeline_silences",
    "get_timeline_scene_changes",
    "get_timeline_beats",
    "get_captions",
    "add_styled_captions",
    "get_cut_neighborhoods",
    "get_qa_report",
    "get_editorial_readiness",
    "plan_beat_pacing",
];

/// What to add to one of those answers when the timeline shows shots.
pub(crate) fn unread_note(tool: &str, document: &Document) -> Option<String> {
    if !MAIN_TIMELINE_READERS.contains(&tool) {
        return None;
    }
    let shown = shown(document);
    if shown.is_empty() {
        return None;
    }
    let clips = shown
        .iter()
        .map(|(clip, shot)| format!("clip {clip} (composite {shot})"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "Not included: what is inside composite shots, shown by {clips}. Open a shot with get_composite_shot."
    ))
}

/// Refuse a request about one clip or track when it is inside a shot, saying so.
///
/// It exists, so "does not exist" would send an agent looking for something it
/// already has. Clip ids and track ids are each unique across the project.
pub(crate) fn inside_shot(
    tool: &str,
    document: &Document,
    arguments: &Map<String, Value>,
) -> Option<String> {
    // These find a clip wherever it is.
    if document.composites.is_empty()
        || matches!(
            tool,
            "get_clip_info"
                | "plan_graphic_copy"
                | "plan_paste_clips"
                | "plan_speed_ramp"
                | "queue_transparent_export"
                | "convert_legacy_look"
                | "apply_edit_plan"
                | "prepare_edit_plan"
                | "invoke_capability"
        )
        || crate::schema::operation_tools().is_ok_and(|tools| {
            tools
                .iter()
                .any(|definition| definition.tool.name.as_ref() == tool)
        })
    {
        return None;
    }
    let mut named = Named::default();
    named.read(arguments);
    let clip = named.clips.into_iter().find_map(|clip| {
        let shot = document.timeline_of_clip(clip)?;
        (shot != MAIN_TIMELINE).then(|| (format!("clip {clip}"), shot))
    });
    let (what, shot) = clip.or_else(|| {
        named.tracks.into_iter().find_map(|id| {
            let shot = document
                .timelines()
                .find(|timeline| timeline.tracks.iter().any(|track| track.id == id))?
                .id;
            (shot != MAIN_TIMELINE).then(|| (format!("track {id}"), shot))
        })
    })?;
    Some(format!(
        "{what} is inside composite shot {}, and {tool} works on the main timeline only. Look inside the shot with get_composite_shot, and change it with in_composite operations in prepare_edit_plan.",
        label(document, shot)
    ))
}

/// Every clip and track id an argument object names, however deep.
#[derive(Default)]
struct Named {
    clips: BTreeSet<ClipId>,
    tracks: BTreeSet<TrackId>,
}

impl Named {
    fn read(&mut self, arguments: &Map<String, Value>) {
        // `clip`, `clip_id`, `dialogue_tracks`: the thing, alone or last.
        let names = |key: &str, thing: &str| {
            let key = key.strip_suffix('s').unwrap_or(key);
            let key = key.strip_suffix("_id").unwrap_or(key);
            key.strip_suffix(thing)
                .is_some_and(|before| before.is_empty() || before.ends_with('_'))
        };
        for (key, value) in arguments {
            if names(key, "clip") {
                self.clips.extend(numbers(value).into_iter().map(ClipId));
            } else if names(key, "track") {
                self.tracks.extend(numbers(value).into_iter().map(TrackId));
            }
            self.walk(value);
        }
    }

    fn walk(&mut self, value: &Value) {
        match value {
            Value::Object(fields) => self.read(fields),
            Value::Array(values) => values.iter().for_each(|value| self.walk(value)),
            _ => {}
        }
    }
}

/// An id, or a list of them.
fn numbers(value: &Value) -> Vec<u64> {
    match value {
        Value::Array(values) => values.iter().filter_map(Value::as_u64).collect(),
        value => value.as_u64().into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clips and tracks are found by whatever name a tool takes them, and other
    /// numbers are not taken for them.
    #[test]
    fn arguments_name_clips_and_tracks() {
        let arguments = serde_json::json!({
            "clip": 1, "clip_id": 2, "clip_ids": [3, 4], "to_clip": 5,
            "track": 11, "dialogue_tracks": [12, 13], "music_track_id": 14,
            "edits": [{"clips": [6]}],
            "clip_count": 90, "eclipse": 91, "soundtrack": 92, "at": 93,
        });
        let mut named = Named::default();
        named.read(arguments.as_object().unwrap());
        assert_eq!(named.clips, (1..=6).map(ClipId).collect());
        assert_eq!(named.tracks, (11..=14).map(TrackId).collect());
    }

    #[test]
    fn every_reader_named_here_is_a_capability() {
        let known = crate::schema::capability_tool_names().unwrap();
        for tool in super::MAIN_TIMELINE_READERS {
            assert!(known.iter().any(|name| name == tool), "{tool}");
        }
    }
}
