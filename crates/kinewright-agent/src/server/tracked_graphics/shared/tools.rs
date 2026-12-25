use serde_json::json;

use super::super::{
    CallToolResult, KinewrightMcp, McpError, error_text, plan, recovered_frames,
    revision_conflict_text, success_structured,
};
use super::{
    ClipId, Correction, Deserialize, Document, EffectId, JsonSchema, MotionTrack, Operation,
    Target, TimelineRevision, TrackGraphicArgs, TrackingProgress, attach, correct, detach,
    follower_current, lookup, remove, save, source_current, tracks,
};

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::server) enum Request {
    List,
    Inspect {
        name: String,
    },
    Save {
        name: String,
        tracking: TrackGraphicArgs,
    },
    Attach {
        expected_revision: TimelineRevision,
        name: String,
        clip: ClipId,
        target: Target,
        #[serde(default)]
        replace: bool,
    },
    Correct {
        expected_revision: TimelineRevision,
        name: String,
        corrections: Vec<Correction>,
    },
    Detach {
        expected_revision: TimelineRevision,
        name: String,
        clip: ClipId,
        effect: EffectId,
        #[serde(default)]
        window: Option<u8>,
    },
    Remove {
        expected_revision: TimelineRevision,
        name: String,
    },
}

fn details(name: &str, path: &MotionTrack) -> serde_json::Value {
    let frames = |matches: fn(&super::Sample) -> bool| {
        path.samples
            .iter()
            .filter(|s| matches(s))
            .map(|s| s.frame)
            .collect::<Vec<_>>()
    };
    json!({
        "name":name, "source_clip":path.source_clip, "motion":path.motion, "center":path.center,
        "box_size":path.box_size, "step_frames":path.step_frames, "corrections":path.corrections,
        "samples":path.samples, "held_frames":frames(|s|s.held),
        "recovered_frames":recovered_frames(&path.samples),
        "carried_pose_frames":frames(|s|s.pose_carried),
        "followers":path.followers.iter().map(|f|json!({"clip":f.clip,"effect":f.effect,"target":super::target(f)})).collect::<Vec<_>>()
    })
}

impl Request {
    fn revision(&self) -> Option<TimelineRevision> {
        match self {
            Self::List | Self::Inspect { .. } => None,
            Self::Save { tracking, .. } => Some(tracking.expected_revision),
            Self::Attach {
                expected_revision, ..
            }
            | Self::Correct {
                expected_revision, ..
            }
            | Self::Detach {
                expected_revision, ..
            }
            | Self::Remove {
                expected_revision, ..
            } => Some(*expected_revision),
        }
    }

    fn operations(
        &self,
        server: &KinewrightMcp,
        document: &Document,
        revision: TimelineRevision,
        progress: &TrackingProgress,
    ) -> Result<Vec<Operation>, String> {
        match self {
            Self::List | Self::Inspect { .. } => unreachable!(),
            Self::Save { name, tracking } => {
                super::check_save(document, name, tracking.graphic_clip, tracking.motion)?;
                let result = plan(
                    document,
                    revision,
                    server.analysis.as_ref(),
                    tracking,
                    progress,
                )?;
                save(document, revision, name, tracking, &result)
            }
            Self::Attach {
                name,
                clip,
                target,
                replace,
                ..
            } => attach(document, name, *clip, *target, *replace),
            Self::Correct {
                name, corrections, ..
            } => Ok(correct(
                document,
                server.analysis.as_ref(),
                name,
                corrections,
                progress,
            )?
            .operations),
            Self::Detach {
                name,
                clip,
                effect,
                window,
                ..
            } => {
                let link = lookup(document, name)?
                    .followers
                    .iter()
                    .find(|link| {
                        link.clip == *clip
                            && link.effect == *effect
                            && *window
                                == match link.target {
                                    super::MotionTarget::MatteWindow { window }
                                    | super::MotionTarget::MaskWindow { window } => Some(window),
                                    _ => None,
                                }
                    })
                    .ok_or(
                        "No such follower. Inspect this track for clip, effect and window IDs.",
                    )?;
                detach(document, name, link)
            }
            Self::Remove { name, .. } => remove(document, name),
        }
    }
}

impl KinewrightMcp {
    pub(in crate::server) fn motion_track(
        &self,
        request: &Request,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        match request {
            Request::List => {
                let paths: Vec<_> = tracks(&document)
                    .map(|(name, path)| {
                        json!({
                            "name": name,
                            "source_clip": path.source_clip,
                            "motion": path.motion,
                            "first_frame": path.samples.first().map(|s| s.frame),
                            "last_frame": path.samples.last().map(|s| s.frame),
                            "followers": path.followers.len(),
                            "source_current": source_current(&document, path),
                        })
                    })
                    .collect();
                return Ok(success_structured(
                    format!("{} saved motion tracks.", paths.len()),
                    json!({"timeline_revision":revision,"tracks":paths}),
                ));
            }
            Request::Inspect { name } => {
                let path = match lookup(&document, name) {
                    Ok(path) => path,
                    Err(error) => return Ok(error_text(error)),
                };
                let mut body = details(name, path);
                body["timeline_revision"] = json!(revision);
                body["source_current"] = json!(source_current(&document, path));
                for (i, link) in path.followers.iter().enumerate() {
                    body["followers"][i]["current"] = json!(follower_current(&document, link));
                }
                return Ok(success_structured(
                    format!(
                        "Motion track ‘{name}’ has {} followers.",
                        path.followers.len()
                    ),
                    body,
                ));
            }
            _ => {}
        }
        if let Some(expected) = request.revision()
            && expected != revision
        {
            return Ok(revision_conflict_text(expected, revision));
        }
        let progress = TrackingProgress::default();
        let operations = match request.operations(self, &document, revision, &progress) {
            Ok(ops) => ops,
            Err(error) => return Ok(error_text(error)),
        };
        let (current, _) = self.snapshot()?;
        if current != revision {
            return Ok(revision_conflict_text(revision, current));
        }
        if let Err(error) = progress.check_cancelled() {
            return Ok(error_text(error));
        }
        let Some(Operation::SetMotionTrack { name, track }) = operations.last() else {
            return Ok(error_text("Missing motion track update."));
        };
        let mut body = track.as_ref().map_or_else(
            || json!({"name":name,"removed":true}),
            |path| details(name, path),
        );
        let prepared = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        body["timeline_revision"] = json!(revision);
        body["prepared_edit_plan"] =
            json!({"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview});
        Ok(success_structured(
            format!(
                "Prepared motion track edit {}. Review affected followers, held and recovered frames and carried poses before committing.",
                prepared.id
            ),
            body,
        ))
    }
}
