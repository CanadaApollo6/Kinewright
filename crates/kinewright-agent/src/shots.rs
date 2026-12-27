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

/// Those of them that only follow sound, which a model screen does not play.
const SOUND_READERS: [&str; 6] = [
    "get_timeline_transcript",
    "check_dialogue_cut",
    "get_timeline_silences",
    "get_timeline_beats",
    "add_styled_captions",
    "plan_beat_pacing",
];

/// What to add to one of those answers when the timeline shows shots.
pub(crate) fn unread_note(tool: &str, document: &Document) -> Option<String> {
    if !MAIN_TIMELINE_READERS.contains(&tool) {
        return None;
    }
    let clips = document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter_map(|clip| {
            if let Some(shot) = clip.content.composite() {
                return Some(format!("clip {} (composite {shot})", clip.id));
            }
            let screen = clip.content.model_screen()?;
            (!SOUND_READERS.contains(&tool)).then(|| {
                format!(
                    "clip {} (composite {} on a model screen)",
                    clip.id, screen.shot
                )
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    if clips.is_empty() {
        return None;
    }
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
                | "plan_camera_match"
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
pub(crate) mod tests {
    use super::*;
    use kinewright_core::{
        ModelAsset, ModelAssetId, ModelScreen, Operation, SolidColor, TimeCode, Track, TrackKind,
    };

    pub(crate) const PANEL: CompositeId = CompositeId(1);

    pub(crate) fn surface() -> String {
        format!("Display#{}", "a".repeat(32))
    }

    pub(crate) fn camera() -> String {
        format!("Dolly#{}", "c".repeat(32))
    }

    pub(crate) fn model_with_a_screen() -> ModelAsset {
        ModelAsset {
            id: ModelAssetId(1),
            title: "Monitor".into(),
            sha256: "b".repeat(64),
            source_path: "Monitor.glb".into(),
            byte_len: 24,
            triangles: 2,
            animation: None,
            ignored_extensions: vec![],
            parts: Some(vec![surface()]),
            cameras: Some(vec![camera()]),
        }
    }

    pub(crate) fn screen(shot: CompositeId) -> ModelScreen {
        ModelScreen {
            part: surface(),
            shot,
        }
    }

    /// The model's own camera, then one matched to footage.
    pub(crate) fn cameras() -> [kinewright_core::ModelCamera; 2] {
        use kinewright_core::{MatchedCamera, ModelCamera};
        [
            ModelCamera::File { key: camera() },
            ModelCamera::Matched(MatchedCamera {
                lens_um: 36_504,
                tilt_mdeg: 23_049,
                yaw_mdeg: -3_000,
                roll_mdeg: 8_049,
                center_x_ppm: 750_000,
                center_y_ppm: 500_000,
            }),
        ]
    }

    /// One model clip on the main timeline, and nothing else, shows the shot
    /// "panel". Returns the model clip and the solid inside the shot.
    pub(crate) fn screen_document() -> (Document, ClipId, ClipId) {
        let mut document = Document {
            model_assets: vec![model_with_a_screen()],
            ..Document::default()
        };
        let track = TrackId(1);
        let mut run = |operation: Operation| {
            kinewright_core::apply_batch(&mut document, &[operation]).unwrap();
            document.tracks[0].clips.first().map(|clip| clip.id)
        };
        run(Operation::AddTrack {
            track: Track {
                id: track,
                kind: TrackKind::Video,
                name: None,
                sync_lock: false,
                clips: vec![],
            },
        });
        let inner = run(Operation::AddSolidClip {
            track,
            timeline_start: TimeCode(0),
            duration: TimeCode(10),
            color: SolidColor { r: 1, g: 2, b: 3 },
        })
        .unwrap();
        let placed = run(Operation::MakeComposite {
            composite: PANEL,
            name: "panel".into(),
            clips: vec![inner],
        })
        .unwrap();
        run(Operation::DeleteClip { clip: placed });
        let model = run(Operation::AddModelClip {
            model_asset: ModelAssetId(1),
            track,
            timeline_start: TimeCode(0),
            duration: TimeCode(10),
            effects: vec![],
        })
        .unwrap();
        run(Operation::SetModelScreen {
            clip: model,
            screen: Some(screen(PANEL)),
        });
        (document, model, inner)
    }

    #[test]
    fn picture_readers_name_a_model_screen_and_sound_readers_do_not() {
        let (document, model, _) = screen_document();
        for tool in [
            "get_captions",
            "get_timeline_scene_changes",
            "get_qa_report",
        ] {
            let note = unread_note(tool, &document).unwrap_or_else(|| panic!("{tool}"));
            assert!(
                note.contains(&format!("clip {model} (composite 1 on a model screen)")),
                "{note}"
            );
        }
        for tool in [
            "get_timeline_transcript",
            "check_dialogue_cut",
            "get_timeline_silences",
            "get_timeline_beats",
            "add_styled_captions",
            "plan_beat_pacing",
        ] {
            assert_eq!(unread_note(tool, &document), None, "{tool}");
        }
        assert!(shown(&document).is_empty());
    }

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
