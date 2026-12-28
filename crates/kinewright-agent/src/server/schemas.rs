//! MCP tool argument schemas, capability search/open helpers, and descriptor builders.

use super::{
    AUDIO_QC_DESCRIPTION, AUDIO_REPAIR_DESCRIPTION, AnalysisKind, AnalyzeColorShotArgs, AssetId,
    AudioBusId, AudioQcArgs, AudioRepairArgs, BTreeMap, BTreeSet, BeatMontageCadenceContract,
    COLOR_QC_DESCRIPTION, CallToolResult, CapabilityDescriptor, CapabilityKind, CaptionMotion,
    CaptionPreset, ClipId, ColorContextArgs, ColorCurvesPlanArgs, ColorNodeKind, ColorQcArgs,
    ColorWheelsPlanArgs, CompositeId, DeliveryAspect, DeliveryEncodeDepth, DeliveryProfile,
    Deserialize, EffectId, ExportJobId, IncidentOutcome, JsonSchema, LutNodePlanArgs,
    MATTE_TRACK_DEAD_ZONE_BASIS_POINTS, MATTE_TRACK_MAX_STEP_BASIS_POINTS, MATTE_TRACKING_BOUNDARY,
    MediaCacheFamily, MediaKind, MotionPlanArgs, Operation, PathBuf, PlanShotMatchArgs,
    PreparedPlanId, PrimaryCorrectionPlanArgs, RenderColorProofArgs, SecondaryCorrectionPlanArgs,
    SpeakerAngleAssignment, SyncGroupId, ThreePointMode, TimeCode, TimelineRevision, TitlePosition,
    Tool, ToolAnnotations, TrackId, TranscriptCursor, VideoScopesV2Args, capabilities,
    color_curves_request_summary, color_wheels_parameter_summary, dialogue_dispatch, error_text,
    interchange, is_invocable_capability, lut_node_parameter_summary, matte_legend_reference,
    primary_parameter_summary, schema_object, search_capabilities, success_structured,
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MotionRequest {
    #[serde(flatten)]
    pub plan: MotionPlanArgs,
    /// Optional clip-local [start, end) frame interval. Keys hold beyond both ends.
    pub range: Option<[TimeCode; 2]>,
    /// Amplitude from 1 to 200 percent. Omit for fade, spin or pip.
    pub strength_percent: Option<u16>,
    /// Repeatable variation for wiggle only.
    pub wiggle_seed: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CapabilitySearchArgs {
    /// One optional case-insensitive query matched against names and one-line summaries.
    #[serde(default)]
    pub(super) query: Option<String>,
    /// Additional independent queries to run in the same call. Results are de-duplicated.
    #[serde(default)]
    pub(super) queries: Vec<String>,
    /// Optional capability kinds. Omit or send an empty list to search every kind.
    #[serde(default)]
    pub(super) kinds: Vec<CapabilityKind>,
    /// Maximum combined results. Defaults to 12 and is clamped to 1..=100.
    #[serde(default)]
    pub(super) limit: Option<u8>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CapabilityArgs {
    /// Exact name from the user request or search results; no search required.
    #[serde(default)]
    pub(super) name: Option<String>,
    /// Additional exact capability names to open in this same call.
    #[serde(default)]
    pub(super) names: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct InvokeCapabilityArgs {
    /// Exact non-edit capability name opened with `get_capability`.
    pub(super) name: String,
    /// Arguments matching the schema returned by `get_capability`.
    pub(super) arguments: serde_json::Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct PrepareEditPlanArgs {
    /// Exact revision returned by `get_timeline_state` before planning.
    pub(super) expected_revision: TimelineRevision,
    /// Ordered compact operations such as `{"op":"split_clip","clip":1,"at":30}`.
    pub(super) operations: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CommitEditPlanArgs {
    /// Opaque server-local id returned by `prepare_edit_plan`.
    pub(super) plan_id: PreparedPlanId,
    /// The same exact revision used to prepare the plan.
    pub(super) expected_revision: TimelineRevision,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct DiscardEditPlanArgs {
    /// Opaque server-local id returned by `prepare_edit_plan`.
    pub(super) plan_id: PreparedPlanId,
}

// IN1 §6.2 rule 5. The field doc comments below are normative bytes: they are
// measured into `get_incidents`' 527 B input schema and therefore into the
// registry pin, and `expected_revision`'s comment stays on *two* source lines
// because schemars joins them with a literal `\n` that is one of the 527
// (IN1 §6.7 rule 34). This comment is deliberately not a doc comment: schemars
// would publish it as the schema's own `description` and move the pin.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetIncidentsArgs {
    /// Only incidents observed at this exact revision are returned; omit to
    /// read every open incident at the current revision.
    #[serde(default)]
    pub(super) expected_revision: Option<u64>,
    /// Include incidents already resolved, including ones restored from earlier sessions.
    #[serde(default)]
    pub(super) include_resolved: bool,
}

// IN1 §6.3 rule 14. The four field doc comments below are normative bytes too
// -- 204 B of the measured 809 B input schema. Not a doc comment, for the
// reason `GetIncidentsArgs` carries.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ResolveIncidentArgs {
    /// Exact incident id returned by `get_incidents`.
    pub(super) incident_id: u64,
    /// The same exact revision the incident was observed at.
    pub(super) expected_revision: u64,
    /// Outcome the caller already produced through the ordinary edit path.
    pub(super) outcome: ResolveIncidentOutcome,
    /// Optional note recorded beside the outcome.
    #[serde(default)]
    pub(super) note: Option<String>,
}

// IN2 §4.1 rule 3: the `propose_fix` input schema, normative, and **two**
// fields. The branch's own applied-operation list is the proposal, so there is
// nothing to pass and no revision to gate: the session's happy path commits an
// edit plan on its branch first, which advances the branch core's revision, and
// a gate against that revision would refuse every proposal the workflow
// produces. The two field doc comments below are normative bytes of the
// measured input schema, for the reason `GetIncidentsArgs` carries; this
// comment is deliberately not a doc comment.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeFixArgs {
    /// The incident this proposal is for, from `get_incidents`.
    pub(super) incident_id: u64,
    /// One sentence a person can act on. Truncated to 240 bytes of JSON.
    pub(super) explanation: String,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum ResolveIncidentOutcome {
    Applied,
    Reverted,
    Explained,
}

impl ResolveIncidentOutcome {
    // The core outcome this wire value records. `Approved` and `Rejected` are
    // not IN1 outcomes; they arrive with IN2, which owns the typed broker
    // (IN1 §6.3 rule 17).
    pub(super) const fn outcome(self) -> IncidentOutcome {
        match self {
            Self::Applied => IncidentOutcome::Applied,
            Self::Reverted => IncidentOutcome::Reverted,
            Self::Explained => IncidentOutcome::Explained,
        }
    }

    // The stable wire spelling, used in the refusal and success text.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Reverted => "reverted",
            Self::Explained => "explained",
        }
    }
}

pub(super) fn search_capability_queries(
    tools: &[Tool],
    args: &CapabilitySearchArgs,
) -> Vec<CapabilityDescriptor> {
    let limit = usize::from(args.limit.unwrap_or(12)).clamp(1, 100);
    let queries = args
        .query
        .iter()
        .chain(&args.queries)
        .map(String::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .collect::<Vec<_>>();
    if queries.is_empty() {
        return search_capabilities(tools, None, &args.kinds, limit);
    }
    let mut found = Vec::new();
    let mut names = BTreeSet::new();
    for query in queries {
        for capability in search_capabilities(tools, Some(query), &args.kinds, 100) {
            if names.insert(capability.name.clone()) {
                found.push(capability);
                if found.len() == limit {
                    return found;
                }
            }
        }
    }
    found
}

pub(super) fn open_capabilities(tools: &[Tool], args: CapabilityArgs) -> CallToolResult {
    let mut requested = Vec::new();
    if let Some(name) = args.name {
        requested.push(name);
    }
    requested.extend(args.names);
    let mut seen = BTreeSet::new();
    requested = requested
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && seen.insert(name.clone()))
        .collect();
    if requested.is_empty() {
        return error_text("get_capability requires name or names");
    }
    if requested.len() > 16 {
        return error_text("get_capability accepts at most 16 names per call");
    }

    let descriptors = capabilities(tools)
        .into_iter()
        .map(|descriptor| (descriptor.name.clone(), descriptor))
        .collect::<BTreeMap<_, _>>();
    let unknown = requested
        .iter()
        .filter(|name| !descriptors.contains_key(name.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        return error_text(format!(
            "unknown Kinewright capabilities: {}",
            unknown.join(", ")
        ));
    }

    let opened = requested
        .iter()
        .map(|name| {
            let descriptor = &descriptors[name];
            let tool = tools
                .iter()
                .find(|tool| tool.name == name.as_str())
                .expect("a descriptor is built from a matching tool");
            let mut opened = serde_json::json!({
                "capability": descriptor,
                "input_schema": tool.input_schema,
                "invocation": if is_invocable_capability(name) || crate::dialogue_tools::TOOL_NAMES.contains(&name.as_str()) {
                    "invoke_capability"
                } else {
                    "prepare_edit_plan"
                }
            });
            if tool.name == "cut_dialogue" {
                opened["guide"] = crate::dialogue_tools::GUIDE.into();
            } else if tool.name == "get_script_takes" {
                opened["guide"] = super::script_takes::GUIDE.into();
            } else if tool.name == "get_review_range" {
                opened["guide"] = super::review_range::GUIDE.into();
            }
            opened
        })
        .collect::<Vec<_>>();
    if opened.len() == 1 {
        return success_structured(
            format!("opened capability {}", requested[0]),
            opened
                .into_iter()
                .next()
                .expect("one capability was opened"),
        );
    }
    success_structured(
        format!("opened {} capabilities in one batch", opened.len()),
        serde_json::json!({"capabilities": opened}),
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ClipInfoArgs {
    /// Stable clip id shown by `get_timeline_state`.
    pub(super) clip_id: ClipId,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CompositeShotArgs {
    /// Composite shot id, as listed by `get_timeline_state`.
    pub(super) composite: CompositeId,
    /// Also render this frame of the shot on its own, counted in the shot's
    /// own frames from 0.
    #[serde(default)]
    pub(super) timecode: Option<TimeCode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct FrameAtArgs {
    /// Exact project frame to render.
    pub(super) timecode: TimeCode,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct VideoScopesArgs {
    /// Exact project frame to measure after all compositing and effects.
    pub(super) timecode: TimeCode,
    /// Histogram bin count. Defaults to 64 and is clamped to 16..=128.
    #[serde(default)]
    pub(super) bins: Option<u8>,
    /// Maximum compositor width. Defaults to 512 and is clamped to 32..=1024.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TrackMaskArgs {
    /// Stable media clip id containing the mask effect.
    pub(super) clip_id: ClipId,
    /// Stable mask effect id on the clip.
    pub(super) effect_id: EffectId,
    /// Which window to follow, `0..=3`. Required when the mask holds windows.
    #[serde(default)]
    pub(super) window_index: Option<u8>,
    /// First clip-local frame to track. Defaults to zero.
    #[serde(default)]
    pub(super) start_local_frame: Option<TimeCode>,
    /// Exclusive clip-local end frame. Defaults to the clip duration.
    #[serde(default)]
    pub(super) end_local_frame: Option<TimeCode>,
    /// Distance between tracked keyframes. Defaults to 5; valid range 1..=120.
    #[serde(default)]
    pub(super) step_frames: Option<i64>,
    /// Search radius around the previous center as a *composited-frame*
    /// percentage, not a layer percentage. Defaults to 10.
    #[serde(default)]
    pub(super) search_radius_percent: Option<u8>,
    /// Analysis render width. Defaults to 256; valid range 64..=512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

/// Arguments for the read-only CC5 matte inspector (CC5 §4.2).
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct InspectGradeMatteArgs {
    /// Exact timeline revision returned by the preceding inspection. When
    /// supplied, a stale snapshot fails closed.
    #[serde(default)]
    pub(super) expected_revision: Option<TimelineRevision>,
    /// Stable visual media clip id carrying the correction node.
    pub(super) clip_id: ClipId,
    /// Stable matte-carrying colour node id on that clip.
    pub(super) effect_id: EffectId,
    /// Exact project frame to measure.
    #[serde(alias = "frame")]
    pub(super) timecode: TimeCode,
    /// Attach the coverage PNG. Defaults to true.
    #[serde(default)]
    pub(super) include_image: Option<bool>,
}

/// Arguments for the CC5 matte window tracker (CC5 §5.2).
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TrackMatteWindowArgs {
    /// Exact timeline revision returned by the preceding inspection.
    #[serde(default)]
    pub(super) expected_revision: Option<TimelineRevision>,
    /// Stable visual media clip id carrying the correction node.
    pub(super) clip_id: ClipId,
    /// Stable matte-carrying colour node id on that clip.
    pub(super) effect_id: EffectId,
    /// Which of the node's up-to-four windows to track, `0..=3`.
    pub(super) window_index: u8,
    /// First clip-local frame to track. Defaults to zero.
    #[serde(default)]
    pub(super) start_local_frame: Option<TimeCode>,
    /// Exclusive clip-local end frame. Defaults to the clip duration.
    #[serde(default)]
    pub(super) end_local_frame: Option<TimeCode>,
    /// Distance between tracked keyframes. Defaults to 5; valid range 1..=120.
    #[serde(default)]
    pub(super) step_frames: Option<i64>,
    /// Search radius around the previous center as a *composited-frame*
    /// percentage, not a layer percentage. Defaults to 10; valid range 1..=25.
    #[serde(default)]
    pub(super) search_radius_percent: Option<u8>,
    /// Analysis render width. Defaults to 256; valid range 64..=512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
    /// Samples below this confidence are dropped and reported. Defaults to
    /// 5000; fewer than two survivors fails with `tracking_confidence_too_low`.
    #[serde(default)]
    pub(super) minimum_confidence_basis_points: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct StoryboardArgs {
    /// Optional half-open range in exact project frames. Omit for the full timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Number of uniformly sampled cells. Defaults to 9 and is capped at 16.
    #[serde(default)]
    pub(super) frame_count: Option<u8>,
    /// Maximum width of each rendered cell. Defaults to 320 and is capped at 512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct DeliveryStoryboardArgs {
    pub(super) aspect: DeliveryAspect,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_x_percent: u8,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_y_percent: u8,
    #[serde(flatten)]
    pub(super) storyboard: StoryboardArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct EditorialReadinessArgs {
    /// Stable delivery contract to verify and preview.
    pub(super) profile: DeliveryProfile,
    /// Require transcript-safe silence clearance. Disable only when preserving
    /// continuous program audio or when dead-air editing is outside the brief.
    #[serde(default = "crate::schema::default_true")]
    pub(super) check_silence: bool,
    /// Minimum transcript-safe cuttable silence in source frames. Defaults to 20.
    #[serde(default)]
    pub(super) min_silence_source_frames: Option<TimeCode>,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_x_percent: u8,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_y_percent: u8,
    #[serde(flatten)]
    pub(super) storyboard: StoryboardArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TrackReframeArgs {
    /// Stable media clip id containing the reframe effect.
    pub(super) clip_id: ClipId,
    /// Stable reframe effect id on the clip.
    pub(super) effect_id: EffectId,
    /// Width of the initial subject template as a *layer* percentage, in
    /// 1..=75. The composite template is size x layer scale, and that product
    /// must also be in 1..=75 at every sampled frame.
    pub(super) subject_width_percent: u8,
    /// Height of the initial subject template as a *layer* percentage, in
    /// 1..=75. The composite template is size x layer scale, and that product
    /// must also be in 1..=75 at every sampled frame.
    pub(super) subject_height_percent: u8,
    /// Horizontal center of the subject template as a *layer* percentage,
    /// forward-mapped through the clip's layer transform to seed the search on
    /// the composite. Defaults to the stored `focus_x_basis_points`, else
    /// `focus_x_percent`, else 50.
    #[serde(default)]
    pub(super) initial_subject_x_percent: Option<u8>,
    /// Vertical center of the subject template as a *layer* percentage,
    /// forward-mapped through the clip's layer transform to seed the search on
    /// the composite. Defaults to the stored `focus_y_basis_points`, else
    /// `focus_y_percent`, else 50.
    #[serde(default)]
    pub(super) initial_subject_y_percent: Option<u8>,
    /// Smallest editable horizontal focus emitted by the tracker. Defaults to zero.
    #[serde(default)]
    pub(super) minimum_focus_x_percent: Option<u8>,
    /// Largest editable horizontal focus emitted by the tracker. Defaults to 100.
    #[serde(default)]
    pub(super) maximum_focus_x_percent: Option<u8>,
    /// Smallest editable vertical focus emitted by the tracker. Defaults to zero.
    #[serde(default)]
    pub(super) minimum_focus_y_percent: Option<u8>,
    /// Largest editable vertical focus emitted by the tracker. Defaults to 100.
    #[serde(default)]
    pub(super) maximum_focus_y_percent: Option<u8>,
    /// Subject motion tolerated before the virtual camera follows. Defaults to 6%; valid range 0..=25.
    #[serde(default)]
    pub(super) focus_dead_zone_percent: Option<u8>,
    /// Largest virtual-camera move between samples. Defaults to 2%; valid range 1..=25.
    #[serde(default)]
    pub(super) maximum_focus_step_percent: Option<u8>,
    /// First clip-local frame to track. Defaults to zero.
    #[serde(default)]
    pub(super) start_local_frame: Option<TimeCode>,
    /// Exclusive clip-local end frame. Defaults to the clip duration.
    #[serde(default)]
    pub(super) end_local_frame: Option<TimeCode>,
    /// Distance between editable focus keyframes. Defaults to 5; valid range 1..=120.
    #[serde(default)]
    pub(super) step_frames: Option<i64>,
    /// Search radius around the prior subject center as a *composited-frame*
    /// percentage, not a layer percentage. Defaults to 10.
    #[serde(default)]
    pub(super) search_radius_percent: Option<u8>,
    /// Analysis render width. Defaults to 256; valid range 64..=512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct AudioNormalizationPlanArgs {
    /// Source tracks to route through one deterministic delivery bus.
    pub(super) track_ids: Vec<TrackId>,
    /// Target integrated loudness in hundredths of LUFS. Defaults to -1600.
    #[serde(default = "default_target_lufs_hundredths")]
    pub(super) target_lufs_hundredths: i32,
    /// Maximum decoded sample peak in hundredths of dBFS. Defaults to -100.
    #[serde(default = "default_maximum_sample_peak_dbfs_hundredths")]
    pub(super) maximum_sample_peak_dbfs_hundredths: i32,
    /// Accepted measured loudness error in hundredths of LU. Defaults to 100.
    #[serde(default = "default_loudness_tolerance_hundredths")]
    pub(super) tolerance_hundredths: u16,
}

/// AU4 §6.1: arguments for `plan_audio_ducking`.
///
/// `deny_unknown_fields` closes the schema: a misspelled `depth_tenth_db` must
/// refuse rather than silently duck by the default 12 dB.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AudioDuckingPlanArgs {
    /// The music track whose gain automation this plan replaces.
    pub(super) music_track: TrackId,
    /// The dialogue tracks whose spoken spans define the duck windows.
    pub(super) dialogue_tracks: Vec<TrackId>,
    /// How far under the parked fader the music sits while dialogue plays, in
    /// tenths of a decibel; negative. Defaults to -120.
    #[serde(default)]
    pub(super) depth_tenth_db: Option<i32>,
    /// Ramp down into each window, in milliseconds. Defaults to 150.
    #[serde(default)]
    pub(super) attack_milliseconds: Option<u32>,
    /// Ramp back up out of each window, in milliseconds. Defaults to 400.
    #[serde(default)]
    pub(super) release_milliseconds: Option<u32>,
    /// How long the floor is held past the last spoken frame, in
    /// milliseconds. Defaults to 200.
    #[serde(default)]
    pub(super) hold_milliseconds: Option<u32>,
    /// Optional half-open project-frame window. It restricts which dialogue
    /// spans are considered and clamps the emitted curve; it never restricts
    /// the measurement, and a window straddling its end keeps the music on the
    /// floor to the end of the project, because a curve holds its last value.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Replace an existing gain curve on the music track instead of refusing.
    #[serde(default)]
    pub(super) replace: bool,
}

/// AU4 §6.2: arguments for `plan_clip_fades`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ClipFadesPlanArgs {
    /// Tracks to consider. Omit for every track in the document.
    #[serde(default)]
    pub(super) tracks: Option<Vec<TrackId>>,
    /// Head/tail true-peak level above which a fade is proposed, in
    /// hundredths of dBFS. Defaults to -4000.
    #[serde(default)]
    pub(super) threshold_dbfs_hundredths: Option<i32>,
    /// Proposed fade length in milliseconds. Defaults to 20.
    #[serde(default)]
    pub(super) fade_milliseconds: Option<u32>,
}

/// AU5 §5.5 rule 102: arguments for `plan_room_tone_fill`.
///
/// `deny_unknown_fields` so a misspelled knob is refused by name rather than
/// silently defaulted (B7), and every default is a **named const** rather than
/// a serde default, so the value a caller reads in the description is the
/// value the planner uses.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RoomToneFillPlanArgs {
    /// The audio track whose leading and interior gaps are filled.
    pub(super) track: TrackId,
    /// Optional half-open project-frame window. It restricts which gaps are
    /// considered and clamps what is proposed inside them.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// The room-tone asset to tile. Defaults to the project's sole registered
    /// room-tone asset; a project with none is refused by name.
    #[serde(default)]
    pub(super) asset_id: Option<AssetId>,
    /// Skip a gap shorter than this many project frames. Defaults to 1.
    #[serde(default)]
    pub(super) minimum_gap_frames: Option<i64>,
    /// Skip a gap needing more than this many butt-joined tiles. Defaults to
    /// 64, which is also the ceiling.
    #[serde(default)]
    pub(super) maximum_tiles: Option<u32>,
}

/// AU5 §5.6 rule 105: arguments for `plan_dialogue_repair`.
///
/// Every default is a **named const**, and every value on the wire is an
/// integer or a boolean.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DialogueRepairPlanArgs {
    /// The audio tracks to repair. They must all route to the same bus, or to
    /// none.
    pub(super) tracks: Vec<TrackId>,
    /// Optional half-open project-frame window the before/after measurement is
    /// taken over. Omit to measure the whole timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Include the STFT broadband denoiser. Defaults to true.
    #[serde(default)]
    pub(super) denoise: Option<bool>,
    /// Include the mains hum cascade. Defaults to true.
    #[serde(default)]
    pub(super) hum: Option<bool>,
    /// Include the de-clicker. Defaults to true.
    #[serde(default)]
    pub(super) declick: Option<bool>,
    /// The denoiser's maximum attenuation, in tenth dB. Defaults to 120.
    #[serde(default)]
    pub(super) reduction_tenth_db: Option<i32>,
    /// The mains frequency to notch, 50 or 60. Defaults to whichever of the
    /// two measured hum excesses is larger.
    #[serde(default)]
    pub(super) hum_fundamental_hertz: Option<i64>,
    /// The measured signal-to-noise gain the chain must clear, in hundredths
    /// of a dB. Defaults to 100.
    #[serde(default)]
    pub(super) minimum_snr_gain_db_hundredths: Option<i32>,
    /// Rebuild a repair prefix that is already on the bus instead of refusing.
    #[serde(default)]
    pub(super) replace: bool,
}

/// AU5 §5.8 rule 114: arguments for `capture_room_tone`, on
/// [`ImportLutAssetArgs`]' exact shape.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureRoomToneArgs {
    /// Revision returned by `get_timeline_state`. This capability applies its
    /// own operation, so the gate is mandatory.
    pub(super) expected_revision: TimelineRevision,
    /// The pooled asset to capture from. Its raw source is decoded, never the
    /// mix path.
    pub(super) asset_id: AssetId,
    /// Inclusive first source frame of the captured range.
    pub(super) source_start_frame: TimeCode,
    /// Exclusive last source frame of the captured range.
    pub(super) source_end_frame: TimeCode,
    /// Optional name for the registered asset. Defaults to
    /// `"Room tone — <source asset name>"`.
    #[serde(default)]
    pub(super) name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct DeliveryConformanceArgs {
    /// Stable delivery contract returned by `get_delivery_profiles`.
    pub(super) profile: DeliveryProfile,
    /// Explicit horizontal focal point used when the profile changes aspect ratio.
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_x_percent: u8,
    /// Explicit vertical focal point used when the profile changes aspect ratio.
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_y_percent: u8,
    /// HDR timelines only. Defaults to `sdr_from_hdr`. Preview is invalid.
    #[serde(default)]
    pub(super) delivery_lane: Option<kinewright_core::DeliveryLane>,
    /// Defaults to eight for SDR. `YouTube` HLG requires ten and selects it when omitted.
    #[serde(default)]
    pub(super) delivery_bit_depth: Option<DeliveryEncodeDepth>,
}

// AU6 §13: `deny_unknown_fields` matches the AU5 planners, so a misspelled
// `normalize_loudness` or an invented raster knob is refused rather than ignored.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct QueueExportArgs {
    /// Exact branch revision whose immutable snapshot should be rendered.
    pub(super) expected_revision: TimelineRevision,
    /// Destination media file. Parent directories must already exist.
    pub(super) output_path: PathBuf,
    /// Stable delivery contract returned by `get_delivery_profiles`.
    pub(super) profile: DeliveryProfile,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_x_percent: u8,
    #[serde(default = "default_delivery_focus")]
    pub(super) focus_y_percent: u8,
    /// Explicit permission to replace a regular destination file. Always requires human confirmation.
    #[serde(default)]
    pub(super) overwrite: bool,
    /// CC6 §6.5: decode the finished encode and compare it against a freshly
    /// rendered delivery reference, recording tags, luma and RGB differences,
    /// PSNR, and decoded legality on the job record. Defaults to true. A
    /// verification is a measurement: it never fails the job and never moves,
    /// renames, or deletes the output, so it needs no confirmation gate.
    #[serde(default = "crate::schema::default_true")]
    pub(super) verify: bool,
    /// HDR timelines only. Defaults to `sdr_from_hdr`. Preview is invalid.
    #[serde(default)]
    pub(super) delivery_lane: Option<kinewright_core::DeliveryLane>,
    /// Defaults to eight for SDR. `YouTube` HLG requires ten and selects it when omitted.
    #[serde(default)]
    pub(super) delivery_bit_depth: Option<DeliveryEncodeDepth>,
    /// AU3 §5.6: bring the finished master to the profile's loudness target
    /// (`get_delivery_profiles`) under a true-peak limiter before encoding.
    /// Defaults to false. A job parameter, not a document edit; the source is
    /// untouched, so no confirmation gate.
    #[serde(default)]
    pub(super) normalize_loudness: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ExportJobArgs {
    pub(super) job_id: ExportJobId,
}

pub(super) const fn default_delivery_focus() -> u8 {
    50
}

pub(super) const fn default_target_lufs_hundredths() -> i32 {
    -1_600
}

pub(super) const fn default_maximum_sample_peak_dbfs_hundredths() -> i32 {
    -100
}

pub(super) const fn default_loudness_tolerance_hundredths() -> u16 {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ImportMediaArgs {
    /// Exact revision returned by `get_timeline_state` before planning this import.
    pub(super) expected_revision: TimelineRevision,
    /// Absolute or working-directory-relative path on the user's machine.
    pub(super) path: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct RelinkMediaArgs {
    /// Exact revision returned by `get_media_status` or `get_timeline_state`.
    pub(super) expected_revision: TimelineRevision,
    /// Stable asset id whose path should be replaced.
    pub(super) asset_id: AssetId,
    /// Replacement path on the user's machine. The media layer probes and hashes it before Core sees it.
    pub(super) path: PathBuf,
    /// Required for legacy assets whose persisted source fingerprint is unknown.
    #[serde(default)]
    pub(super) allow_unverified_source: bool,
}

/// Arguments for CC4 §8 `import_lut_asset`, the only mutating media action
/// CC4 adds.
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ImportLutAssetArgs {
    /// Exact revision returned by `get_timeline_state` or `list_look_assets`.
    pub(super) expected_revision: TimelineRevision,
    /// Path to a 3D `.cube` file on the user's machine. The media layer
    /// parses, hashes, and copies it into the project store before Core sees
    /// the record; the path itself is never opened by the renderer.
    pub(super) path: PathBuf,
    /// Working primaries the cube was authored for. Defaults to sdr709.
    #[serde(default)]
    pub(super) authored_space: kinewright_core::WorkingSpace,
    /// Optional display title. Defaults to the file's `TITLE` keyword, or its
    /// file stem when the file declares none.
    #[serde(default)]
    pub(super) title: Option<String>,
}

/// Arguments for CC4 §9 `convert_legacy_look`, the only agent path from a
/// legacy compatibility stage to a managed `creative_look`.
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ConvertLegacyLookArgs {
    /// Exact revision returned by `get_timeline_state` or `get_color_context`.
    pub(super) expected_revision: TimelineRevision,
    /// Clip carrying the legacy `look_lut` or `cube_lut`.
    pub(super) clip_id: ClipId,
    /// The legacy effect id to convert in place. `get_color_context`'s
    /// `legacy_look_conversions` lists every convertible node.
    pub(super) effect_id: EffectId,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct ClearMediaCacheArgs {
    /// One owned cache family. Generated proxies are represented but unsupported in M41.
    pub(super) family: MediaCacheFamily,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SourceInfoArgs {
    /// Stable asset id shown by `get_timeline_state` or `search_media`.
    pub(super) asset_id: AssetId,
    /// Optional source-monitor in mark in exact asset frames.
    #[serde(default)]
    pub(super) source_in: Option<TimeCode>,
    /// Optional source-monitor out mark in exact asset frames.
    #[serde(default)]
    pub(super) source_out: Option<TimeCode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SourceProgramEditArgs {
    /// Exact revision returned by `get_timeline_state` before planning.
    pub(super) expected_revision: TimelineRevision,
    /// Stable source asset id shown by `get_timeline_state`, `search_media`, or `get_source_info`.
    #[serde(alias = "asset_id")]
    pub(super) asset: AssetId,
    /// Optional source-monitor In mark in exact asset frames.
    #[serde(default)]
    pub(super) source_in: Option<TimeCode>,
    /// Optional source-monitor Out mark in exact asset frames.
    #[serde(default)]
    pub(super) source_out: Option<TimeCode>,
    /// Optional record/timeline In mark in exact project frames.
    #[serde(default)]
    pub(super) timeline_in: Option<TimeCode>,
    /// Optional record/timeline Out mark in exact project frames.
    #[serde(default)]
    pub(super) timeline_out: Option<TimeCode>,
    /// Insert opens time at the record point; overwrite replaces only selected destinations.
    pub(super) mode: ThreePointMode,
    /// Explicit destination for the source video's component. Omit to disable video patching.
    #[serde(default)]
    pub(super) video_track: Option<TrackId>,
    /// Explicit destination for the source audio component. Omit to disable audio patching.
    #[serde(default)]
    pub(super) audio_track: Option<TrackId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReviewOutput {
    Mp4,
    FramesAndAudio,
    Motion,
    CompareMotion,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewRangeArgs {
    pub(super) expected_revision: TimelineRevision,
    /// Half-open frame interval on the source or program clock.
    pub(super) range: TranscriptRangeArgs,
    /// Omit for the current timeline. Cannot be combined with `plan_id`.
    pub(super) asset_id: Option<AssetId>,
    /// Audition an existing prepared edit without committing or discarding it.
    pub(super) plan_id: Option<PreparedPlanId>,
    /// Frames of context on each side, clipped at the media boundaries.
    pub(super) handle_frames: Option<u32>,
    /// `motion` gives every frame and a WAV (48 frames). `compare_motion` requires
    /// `plan_id` and gives both cuts (24 frames each). Limits include handles.
    /// Use `frames_and_audio` for an overview. On Codex, `mp4` returns this overview instead of embedded video.
    pub(super) format: ReviewOutput,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SourceStoryboardArgs {
    /// Stable video asset id shown by `get_timeline_state`, `get_source_info`, or `search_media`.
    pub(super) asset_id: AssetId,
    /// Optional half-open source-frame range. Omit for the full source asset.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Number of uniformly sampled cells. Defaults to 9 and is capped at 16.
    #[serde(default)]
    pub(super) frame_count: Option<u8>,
    /// Maximum width of each rendered cell. Defaults to 320 and is capped at 512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CutNeighborhoodsArgs {
    /// Stable video track id shown by `get_timeline_state`.
    pub(super) track_id: TrackId,
    /// Number of exact outgoing frames before each cut. Defaults to 1; valid range 1..=6.
    #[serde(default)]
    pub(super) frames_before: Option<u8>,
    /// Number of exact incoming frames starting at each cut. Defaults to 3; valid range 1..=6.
    #[serde(default)]
    pub(super) frames_after: Option<u8>,
    /// First contiguous media cut to inspect. Defaults to zero.
    #[serde(default)]
    pub(super) cut_offset: Option<usize>,
    /// Maximum contiguous media cuts to inspect. Defaults to 12; valid range 1..=12.
    #[serde(default)]
    pub(super) cut_count: Option<u8>,
    /// Largest allowed mean pixel change between adjacent incoming frames,
    /// in basis points of full RGB range. Defaults to 1200. A larger change
    /// within the first incoming frames is reported as a likely dirty handle
    /// or baked source cut, while the intentional outgoing-to-incoming cut is
    /// measured but never rejected by this threshold.
    #[serde(default)]
    pub(super) maximum_secondary_change_basis_points: Option<u16>,
    /// Maximum width of each rendered cell. Defaults to 160 and is capped at 512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShotBoardCandidateSelection {
    /// Return a consecutive page of eligible candidates. This is the
    /// only mode that accepts an offset.
    Page,
    /// Sample eligible candidates across the full inspected range. For two or
    /// more returned candidates this always includes the first and last.
    #[default]
    Coverage,
}

impl ShotBoardCandidateSelection {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Coverage => "coverage",
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SourceShotBoardArgs {
    /// Stable video asset id shown by `get_timeline_state`, `get_source_info`, or `search_media`.
    pub(super) asset_id: AssetId,
    /// Optional half-open source-frame range. Omit for the full source asset.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Candidate selection strategy. `coverage` (the default) deterministically
    /// spreads up to `candidate_count` eligible candidates across the complete
    /// source range. `page` returns a consecutive offset page and is the only
    /// strategy that accepts `candidate_offset`.
    #[serde(default)]
    pub(super) candidate_selection: Option<ShotBoardCandidateSelection>,
    /// First eligible scene-derived candidate to return. Defaults to zero;
    /// this offset is applied after `minimum_duration_frames` filtering. Only
    /// valid with `candidate_selection: "page"`.
    #[serde(default)]
    pub(super) candidate_offset: Option<usize>,
    /// Optional inclusive minimum scene duration in source frames. Candidates
    /// shorter than this are filtered before pagination; their original
    /// candidate index and id remain stable in the returned manifest.
    #[serde(default)]
    pub(super) minimum_duration_frames: Option<TimeCode>,
    /// Minimum scene-boundary confidence in basis points (0..=10000).
    /// Defaults to 1000 (10%). Raise this for motion-heavy footage when weak
    /// frame differences over-segment a continuous shot.
    #[serde(default)]
    pub(super) minimum_confidence_basis_points: Option<u16>,
    /// Number of scene-derived candidates to return. Defaults to 6 and is capped at 12.
    #[serde(default)]
    pub(super) candidate_count: Option<u8>,
    /// Maximum width of each rendered evidence cell. Defaults to 320 and is capped at 512.
    #[serde(default)]
    pub(super) max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct MediaSearchArgs {
    /// Case-insensitive text matched against asset name, path, cached words,
    /// and cached speaker labels.
    #[serde(default)]
    pub(super) query: Option<String>,
    /// Case-insensitive exact diarization label from cached transcript words.
    #[serde(default)]
    pub(super) speaker: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<MediaKind>,
    #[serde(default)]
    pub(super) min_width: Option<u32>,
    #[serde(default)]
    pub(super) min_height: Option<u32>,
    #[serde(default)]
    pub(super) min_duration_frames: Option<TimeCode>,
    /// Require at least this many cached scene boundaries.
    #[serde(default)]
    pub(super) min_scene_count: Option<usize>,
    /// Require at least this many cached beat onsets.
    #[serde(default)]
    pub(super) min_beat_count: Option<usize>,
    /// Require a ready cached transcript when true, or no ready transcript when false.
    #[serde(default)]
    pub(super) has_transcript: Option<bool>,
    /// Maximum hits to return. Defaults to 25 and is capped at 100.
    #[serde(default)]
    pub(super) limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TranscriptArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    #[serde(flatten)]
    pub(super) page: TranscriptPageArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TranscriptPageArgs {
    /// Optional half-open window in source frames. Includes words overlapping the window.
    pub(super) source_range: Option<TranscriptRangeArgs>,
    /// Pass `next_cursor` with the same assets and range. Restart if the results changed.
    pub(super) cursor: Option<TranscriptCursor>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SilencesArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    /// Optional minimum silence duration in exact source frames. Defaults to 6.
    #[serde(default)]
    pub(super) min_duration_frames: Option<TimeCode>,
}

/// AU1 §6.2: an optional half-open project-frame window for `get_audio_levels`.
/// Omitting both bounds measures the whole timeline.
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct AudioLevelsArgs {
    /// Optional inclusive first project frame. Defaults to 0 when only
    /// `end_frame` is given, and to the whole timeline when both are omitted.
    #[serde(default)]
    pub(super) start_frame: Option<TimeCode>,
    /// Optional exclusive last project frame. Defaults to the timeline
    /// duration when only `start_frame` is given.
    #[serde(default)]
    pub(super) end_frame: Option<TimeCode>,
}

/// AU2 §6.2: the range and mix point of one third-octave spectrum
/// measurement. Omitting both bounds measures the whole timeline; omitting
/// both `track` and `bus` measures the master.
#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct AudioSpectrumArgs {
    /// Optional inclusive first project frame. Defaults to 0 when only
    /// `end_frame` is given, and to the whole timeline when both are omitted.
    #[serde(default)]
    pub(super) start_frame: Option<TimeCode>,
    /// Optional exclusive last project frame. Defaults to the timeline
    /// duration when only `start_frame` is given.
    #[serde(default)]
    pub(super) end_frame: Option<TimeCode>,
    /// Measure this track's post-track-stage stem instead of the master.
    #[serde(default)]
    pub(super) track: Option<TrackId>,
    /// Measure this bus's post-chain stem instead of the master.
    #[serde(default)]
    pub(super) bus: Option<AudioBusId>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SceneChangesArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    /// Optional confidence threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_confidence: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct BeatsArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TimelineBeatsArgs {
    /// Optional half-open range in exact project frames. Omit for the full timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct MusicStructureArgs {
    /// Audio-capable media asset whose mapped timeline beats should be analyzed.
    pub(super) music_asset_id: AssetId,
    /// Optional half-open project-frame range. Omit for the full timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
    /// Optional meter hypothesis in beats per bar. Defaults to the core heuristic default.
    #[serde(default)]
    pub(super) meter_beats: Option<u8>,
    /// Optional phrase hypothesis in bars. Defaults to the core heuristic default.
    #[serde(default)]
    pub(super) phrase_bars: Option<u8>,
    /// Return only inferred bar and phrase candidates, omitting ordinary beat candidates.
    /// The structured response reports total, returned, and omitted candidate counts.
    #[serde(default)]
    pub(super) structural_only: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct BeatPacingPlanArgs {
    /// Existing media clip to split at the selected musical onsets.
    pub(super) clip_id: ClipId,
    /// Optional half-open subrange in exact project frames. Defaults to the clip range.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
    /// Minimum distance between selected onsets in project frames. Defaults to 6.
    #[serde(default)]
    pub(super) minimum_spacing_frames: Option<TimeCode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct BeatMontageSelectArgs {
    /// Video-capable source asset selected by the editing model.
    pub(super) asset_id: AssetId,
    /// Exact half-open source-frame envelope allowed for this shot.
    pub(super) source_range: TranscriptRangeArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct BeatMontageAnchorRepairArgs {
    /// Inclusive maximum project-frame movement allowed for every preferred anchor.
    /// Must be non-negative; the planner never broadens this bound.
    pub(super) maximum_movement_frames: TimeCode,
    /// Optional strictly increasing zero-based preferred-anchor indices that must remain exact.
    #[serde(default)]
    pub(super) locked_anchor_indices: Vec<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct BeatMontagePlanArgs {
    /// Existing video track that receives the ordered hard-cut montage.
    pub(super) target_track_id: TrackId,
    /// Audio-capable timeline asset whose mapped beats provide cut anchors.
    pub(super) music_asset_id: AssetId,
    /// Exact half-open project range the montage must fill.
    pub(super) timeline_range: TranscriptRangeArgs,
    /// Model-selected shots in final story order. The planner does not reorder or replace them.
    pub(super) selects: Vec<BeatMontageSelectArgs>,
    /// Optional exact project-frame cut anchors chosen from music analysis.
    /// When present, there must be exactly one fewer anchor than `selects`.
    /// They remain strict unless `anchor_repair` explicitly opts into bounded repair.
    #[serde(default)]
    pub(super) cut_anchor_frames: Option<Vec<TimeCode>>,
    /// Optional bounded repair for explicit preferred anchors. Valid only with
    /// `cut_anchor_frames`; omit it to preserve strict exact-anchor behavior.
    #[serde(default)]
    pub(super) anchor_repair: Option<BeatMontageAnchorRepairArgs>,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
    /// Shortest permitted shot in exact project frames. Defaults to 20.
    #[serde(default)]
    pub(super) minimum_shot_frames: Option<TimeCode>,
    /// Longest permitted shot in exact project frames. Defaults to 120.
    #[serde(default)]
    pub(super) maximum_shot_frames: Option<TimeCode>,
    /// Optional observable cadence contract for the resolved project-frame shot durations.
    /// When present, the planner rejects the prepared plan unless it satisfies the
    /// requested number of duration buckets and similar-run limit.
    #[serde(default)]
    pub(super) cadence: Option<BeatMontageCadenceContract>,
    /// Three-point collision policy. Overwrite is the predictable default.
    #[serde(default = "default_three_point_overwrite")]
    pub(super) mode: ThreePointMode,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct DialogueAssemblyPlanArgs {
    /// Existing media track that receives the gapless assembly.
    pub(super) target_track_id: TrackId,
    /// Ordered audio/video asset ids whose spoken content should be preserved.
    pub(super) asset_ids: Vec<AssetId>,
    /// Optional source-frame envelope for each ordered asset. When present, its length must match `asset_ids`. Cleanup never includes media outside an envelope.
    #[serde(default)]
    pub(super) source_ranges: Option<Vec<TranscriptRangeArgs>>,
    /// Project-frame insertion point. Defaults to zero.
    #[serde(default)]
    pub(super) timeline_start: Option<TimeCode>,
    /// Raw detector spans at least this long are safely removed. Defaults to 20 source frames.
    #[serde(default)]
    pub(super) minimum_silence_source_frames: Option<TimeCode>,
    /// Remove conservative recognized hesitation words such as um and uh. Defaults to true.
    #[serde(default)]
    pub(super) remove_fillers: Option<bool>,
    /// Total detector silence retained across each internal cut for natural pacing. Defaults to zero.
    #[serde(default)]
    pub(super) retained_pause_source_frames: Option<TimeCode>,
    /// Extra source frames removed on each side of a recognized filler boundary. Defaults to zero.
    #[serde(default)]
    pub(super) filler_padding_source_frames: Option<TimeCode>,
    /// Maximum acoustic pause retained between non-filler words bracketing a removed filler run. Longer pauses are trimmed to this cap; shorter natural pauses are preserved.
    #[serde(default)]
    pub(super) maximum_filler_bridge_pause_source_frames: Option<TimeCode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct MusicFitPlanArgs {
    /// Existing audio-capable target track.
    pub(super) track_id: TrackId,
    /// Audio-capable media asset with beat analysis.
    pub(super) asset_id: AssetId,
    /// Exact half-open project range the straight music edit must fill.
    pub(super) timeline_range: TranscriptRangeArgs,
    /// Optional preferred source position. The nearest eligible beat with enough remaining source wins.
    #[serde(default)]
    pub(super) preferred_source_start: Option<TimeCode>,
    /// Optional preferred half-open source end. Supply this together with
    /// `maximum_end_drift_frames` to choose a beat-anchored start whose exact
    /// real-time out point is closest to this endpoint.
    #[serde(default)]
    pub(super) preferred_source_end: Option<TimeCode>,
    /// Inclusive non-negative source-frame tolerance for
    /// `preferred_source_end`. Required whenever that endpoint is supplied;
    /// the planner fails rather than silently broadening it.
    #[serde(default)]
    pub(super) maximum_end_drift_frames: Option<TimeCode>,
    /// Optional onset-strength threshold from 0 through 100 percent. Defaults to 10.
    #[serde(default)]
    pub(super) min_strength: Option<f64>,
    /// Three-point collision policy. Overwrite is the predictable default for fitting a music bed.
    #[serde(default = "default_three_point_overwrite")]
    pub(super) mode: ThreePointMode,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct SpeakerMulticamPlanArgs {
    /// Existing sync group containing the named camera angles.
    pub(super) sync_group_id: SyncGroupId,
    /// Existing video track that will receive overwrite edits.
    pub(super) target_track_id: TrackId,
    /// Sync-group member whose ready diarized transcript supplies speaker timing.
    pub(super) reference_asset_id: AssetId,
    /// Half-open interval in sync-group project frames.
    pub(super) group_range: TranscriptRangeArgs,
    /// Project-frame position corresponding to `group_range.start`.
    pub(super) record_start: TimeCode,
    /// Merge same-angle words across gaps no larger than this. Defaults to 3 frames.
    #[serde(default)]
    pub(super) maximum_word_gap_frames: Option<TimeCode>,
    /// Suppress rapid shots shorter than this. Defaults to 5 frames.
    #[serde(default)]
    pub(super) minimum_shot_frames: Option<TimeCode>,
    /// Explicit diarization-label to sync-angle assignments.
    pub(super) assignments: Vec<SpeakerAngleAssignment>,
}

pub(super) const fn default_three_point_overwrite() -> ThreePointMode {
    ThreePointMode::Overwrite
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct AnalysisStatusArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct RequestAnalysisArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    /// Analysis families to queue. Omit or pass an empty array to request all four.
    #[serde(default)]
    pub(super) kinds: Vec<AnalysisKind>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CancelAnalysisArgs {
    /// Stable asset id shown by `get_timeline_state`.
    pub(super) asset_id: AssetId,
    /// Analysis family whose queued or running job should be cancelled.
    pub(super) kind: AnalysisKind,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct StyledCaptionsArgs {
    /// Exact revision returned by `get_timeline_state` before planning captions.
    pub(super) expected_revision: TimelineRevision,
    /// Stable declarative style shared by preview and export.
    pub(super) preset: CaptionPreset,
    /// Renderer-native motion composition. Defaults to none.
    #[serde(default)]
    pub(super) motion: CaptionMotion,
    /// Text contract for the delivered captions. Verbatim is the default and
    /// means every audible word must be represented. Edited-readable permits
    /// intentional omissions or rewrites and requires `script`.
    #[serde(default)]
    pub(super) intent: CaptionIntent,
    /// Optional authored wording. In verbatim mode this is a corrected exact
    /// transcript; in edited-readable mode it is the explicit delivery copy.
    /// Punctuation becomes a hard cue-grouping boundary while generated
    /// transcript timing remains unchanged.
    #[serde(default)]
    pub(super) script: Option<String>,
    /// Explicit caption placement. Omit for automatic subject-safe placement.
    #[serde(default)]
    pub(super) position: Option<TitlePosition>,
    /// Optional vertical subject center from 0 (top) to 100 (bottom). Automatic
    /// placement uses the opposite safe region and defaults to lower third when
    /// no subject position is supplied.
    #[serde(default)]
    pub(super) subject_y_percent: Option<u8>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum CaptionIntent {
    #[default]
    Verbatim,
    EditedReadable,
}

pub(super) fn caption_position(
    explicit: Option<TitlePosition>,
    subject_y_percent: Option<u8>,
) -> Result<TitlePosition, &'static str> {
    if subject_y_percent.is_some_and(|value| value > 100) {
        return Err("caption subject_y_percent must be between 0 and 100");
    }
    Ok(explicit.unwrap_or_else(|| {
        if subject_y_percent.is_some_and(|subject_y| subject_y >= 60) {
            TitlePosition::Top
        } else {
            TitlePosition::LowerThird
        }
    }))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CaptionListArgs {
    /// Optional half-open project-frame range. Omit for every generated caption.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Zero-based caption offset. Defaults to zero.
    #[serde(default)]
    pub(super) offset: Option<usize>,
    /// Page size. Defaults to 50 and is capped at 200.
    #[serde(default)]
    pub(super) limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CaptionCorrection {
    /// Generated caption clip id returned by `get_captions`.
    pub(super) clip_id: ClipId,
    /// Complete replacement caption text.
    pub(super) text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct CaptionCorrectionPlanArgs {
    /// Exact revision returned by `get_captions`.
    pub(super) expected_revision: TimelineRevision,
    /// Atomic caption text replacements. Clip ids must be unique.
    pub(super) corrections: Vec<CaptionCorrection>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TimelineDerivedArgs {
    /// Optional half-open range in exact project frames. Omit for the full timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TimelineSilencesArgs {
    /// Optional half-open range in exact project frames. Omit for the full timeline.
    #[serde(default)]
    pub(super) range: Option<TranscriptRangeArgs>,
    /// Minimum transcript-safe cuttable span in source frames. Defaults to 6.
    #[serde(default)]
    pub(super) min_duration_frames: Option<TimeCode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct EditPlanArgs {
    /// Exact revision returned by `get_timeline_state` before planning this batch.
    pub(super) expected_revision: TimelineRevision,
    /// Ordered operations. Each item uses the generated Operation schema and sees prior effects.
    pub(super) operations: Vec<PlanOperation>,
}

/// Keep the complete Operation schema for persisted history. Only advertise
/// operations the raw plan path can accept, including inside a shot.
fn edit_plan_schema() -> std::sync::Arc<rmcp::model::JsonObject> {
    let mut schema = schema_object::<EditPlanArgs>();
    let root = std::sync::Arc::make_mut(&mut schema);
    let mut definitions = root.remove("$defs").expect("edit plan schema definitions");
    crate::schema::restrict_clip_inputs(&mut definitions);
    let variants = definitions["Operation"]["oneOf"]
        .as_array_mut()
        .expect("Operation variants");
    variants.retain(|variant| {
        variant["properties"]
            .as_object()
            .expect("tagged Operation")
            .keys()
            .all(|name| crate::schema::allowed_in_plan(name))
    });
    let used =
        crate::schema::used_definitions(&serde_json::Value::Object(root.clone()), &definitions);
    root.insert("$defs".into(), used);
    schema
}

/// The generated schema remains the authoritative `Operation` schema, while
/// decoding also accepts the compact `{"op":"split_clip", ...}` shape that
/// coding agents naturally emit.
#[derive(Debug, Clone, JsonSchema)]
pub(super) struct PlanOperation(pub(super) Operation);

impl<'de> Deserialize<'de> for PlanOperation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        decode_plan_operation_value(value)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

pub(super) use crate::runtime::decode_plan_operation_object as decode_plan_operation_value;

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TranscriptRangeArgs {
    pub(super) start: TimeCode,
    pub(super) end: TimeCode,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct TranscriptsArgs {
    /// Stable asset ids to inspect together, in response order. Maximum 32.
    pub(super) asset_ids: Vec<AssetId>,
    #[serde(flatten)]
    pub(super) page: TranscriptPageArgs,
}

/// The read-only inspector annotations, shared by the compact authority
/// and the full registry so the two cannot drift apart.
pub(super) fn read_only_annotations() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(true)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

/// The shared descriptor authority for the 7 compact tools.
///
/// Each constructor below is the single home of its tool's name,
/// description bytes, input schema, and annotations: `inspector_tools()`
/// calls them at their registry positions, and `served_tools()` serves them
/// directly without building the other 134 descriptors. Served order is the
/// filtered registry order. Descriptions are `&'static str` and
/// `schema_object` returns `Arc<JsonObject>`, so a cached `Tool` clones
/// cheaply.
pub(super) fn compact_get_timeline_state_tool() -> Tool {
    Tool::new(
        "get_timeline_state",
        "Return the compact live project state and its exact timeline_revision. Every mutation must send that revision as expected_revision; inspect again after a conflict.",
        schema_object::<EmptyArgs>(),
    )
    .with_annotations(read_only_annotations())
}

pub(super) fn compact_search_capabilities_tool() -> Tool {
    Tool::new(
        "search_capabilities",
        "Search only unnamed editing, perception, proof, or delivery needs. Skip exact names in the user request; batch independent terms.",
        schema_object::<CapabilitySearchArgs>(),
    )
    .with_annotations(read_only_annotations())
}

pub(super) fn compact_get_capability_tool() -> Tool {
    Tool::new(
        "get_capability",
        "Open schemas for exact names from the user request or search results. Batch all workflow names; no prior search is required.",
        schema_object::<CapabilityArgs>(),
    )
    .with_annotations(read_only_annotations())
}

pub(super) fn compact_invoke_capability_tool() -> Tool {
    Tool::new(
        "invoke_capability",
        "Invoke one discovered non-edit capability with arguments matching the schema returned by get_capability. Timeline edit operations must use prepare_edit_plan and commit_edit_plan.",
        schema_object::<InvokeCapabilityArgs>(),
    )
    .with_annotations(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(false),
    )
}

pub(super) fn compact_prepare_edit_plan_tool() -> Tool {
    Tool::new(
        "prepare_edit_plan",
        "Decode and atomically validate ordered compact edit operations against one exact timeline revision. Returns an opaque plan id and deterministic before/after preview without changing the timeline.",
        schema_object::<PrepareEditPlanArgs>(),
    )
    .with_annotations(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
    )
}

pub(super) fn compact_commit_edit_plan_tool() -> Tool {
    Tool::new(
        "commit_edit_plan",
        "Commit one previously prepared plan as a single revision-gated undo entry. Stale, missing, invalid, or unconfirmed destructive plans are rejected.",
        schema_object::<CommitEditPlanArgs>(),
    )
    .with_annotations(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(false),
    )
}

pub(super) fn compact_discard_edit_plan_tool() -> Tool {
    Tool::new(
        "discard_edit_plan",
        "Discard one opaque prepared plan without changing the timeline.",
        schema_object::<DiscardEditPlanArgs>(),
    )
    .with_annotations(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    )
}

#[allow(clippy::too_many_lines)]
pub(super) fn inspector_tools() -> Vec<Tool> {
    let read_only = read_only_annotations;
    let [inspect_interchange, get_import_report] = interchange::tools();
    vec![
        // IN1 §6.4 rule 20: both descriptions are normative bytes, measured at
        // 530 B and 365 B, with self-contained first sentences because
        // `first_sentence` is what `search_capabilities` and `get_capability`
        // publish.
        Tool::new(
            "get_incidents",
            "Return the open incidents for this project at one exact timeline revision, each with its stable code, severity, subject, observed and allowed values, the probed source description, and the typed recovery actions its policy class allows. An incident of class auto_apply has already been applied by the application; revert it by sending its probed description back through set_asset_color_description. Pass expected_revision to gate the read, include_resolved to see resolved incidents including ones restored from earlier sessions.",
            schema_object::<GetIncidentsArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "resolve_incident",
            "Record the outcome of one incident at the exact revision it was observed at, after applying or reverting its recovery through the ordinary edit path. Outcomes are applied, reverted, or explained; the server verifies the document matches the claimed outcome and refuses with a typed code when it does not. This records an outcome and never edits the document itself.",
            schema_object::<ResolveIncidentArgs>(),
        )
        // IN1 §6.3 rule 13: `destructive(false)` is deliberate. The destructive
        // list that drives the confirmation broker does not contain
        // `SetAssetColorDescription`, so `destructive(true)` would advertise a
        // broker gate that does not exist.
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        // IN2 §4.1 rule 2: registered directly after `resolve_incident`, the
        // placement IN1 §6.1 used for `get_incidents`. Registry-only, so the
        // served quad does not move; the registry sextuple does.
        Tool::new(
            "propose_fix",
            "Record a typed fix for one incident this session is investigating: this session's branch, exactly as you have edited it, becomes the proposal. Commit your edits to the branch through prepare_edit_plan and commit_edit_plan first, then call this once with one sentence a person can act on. It records a proposal and never edits the live project and never resolves the incident; the person approves or rejects it on the incident card. At most eight branch operations, none of them destructive, and an explanation of at most 240 bytes of JSON.",
            schema_object::<ProposeFixArgs>(),
        )
        // The proposal is a record, not an edit: nothing it writes reaches the
        // live document, so `destructive(true)` would advertise a broker gate
        // that does not exist, exactly as IN1 §6.3 rule 13 argued for
        // `resolve_incident`.
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        // Compact authority: the served `get_timeline_state` descriptor lives
        // in `compact_get_timeline_state_tool`, called here at its registry
        // position so the full registry and the served surface cannot drift.
        compact_get_timeline_state_tool(),
        inspect_interchange,
        get_import_report,
        Tool::new(
            "get_color_context",
            "Return the project working, monitoring, and delivery colour descriptions, source metadata, managed-profile status, ordered CC1 stages, and legacy-stage warnings at the exact timeline revision. Each clip carries its ordered managed colour-node stack across all five node kinds - technical_lut, primary_correction, color_wheels, color_curves, creative_look - with role, color_stage, stage_index, bypass, active, inactive_reason, and resolved values; LUT nodes add lut_asset_id, lut_title, lut_sha256, lut_size, lut_kind, lut_provenance, lut_availability, lut_store_path, mix_basis_points, input_encoding, and may_be_active. legacy_look_conversions lists every legacy look_lut/cube_lut with status ready, needs_import, or unconvertible, the exact operations, and a recovery_action naming convert_legacy_look. The default status matches the executed application D65 profile assumption; use raw_only for unassumed classifier evidence. Metadata remains unchanged. Use render_color_proof for an isolated mapped BEFORE/AFTER frame.",
            schema_object::<ColorContextArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_primary_correction",
            format!(
                "Validate an exact integer CC1 primary-correction request against the current revision, visual clip type, and Core descriptor, then return unapplied AddEffect/SetEffectParam operations. A clip that already carries a primary_correction node is corrected in place instead of stacking a second node. This is evidence-only and never mutates the document. Controls: {}.",
                primary_parameter_summary()
            ),
            schema_object::<PrimaryCorrectionPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_color_wheels",
            format!(
                "Validate an exact integer CC3 color_wheels (ASC CDL slope/offset/power) request against the current revision, visual clip type, and Core descriptor, then return unapplied AddEffect/SetEffectParam operations. A clip that already carries a color_wheels node is corrected in place unless append=true stacks another. This is evidence-only and never mutates the document. Controls: {}.",
                color_wheels_parameter_summary()
            ),
            schema_object::<ColorWheelsPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_secondary_correction",
            format!(
                "Validate a CC5 secondary request - up to four geometric windows, an HSL qualifier, combine, invert, and mix - against the current revision, visual clip type, and Core descriptor, then return the exact unapplied matte_* operations plus predicted_coverage measured on a scratch document. Target one stored node with target_effect_id, or a kind with node_kind; an existing node of that kind is matted in place unless append=true. technical_lut carries no matte (CC5 §2.1). Optional sample_roi returns measured hue/saturation/luma evidence, and derive_qualifier_from_sample proposes a qualifier from it by the pinned formula. This is evidence-only and never mutates the document. {}",
                matte_legend_reference()
            ),
            schema_object::<SecondaryCorrectionPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_color_curves",
            format!(
                "Validate a CC3 color_curves request against the current revision, visual clip type, and Core descriptor, then return unapplied AddEffect/SetEffectParam operations. A clip that already carries a color_curves node is edited in place unless append=true stacks another, and curves omitted from the request keep their current points. This is evidence-only and never mutates the document. {}",
                color_curves_request_summary()
            ),
            schema_object::<ColorCurvesPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_technical_lut",
            format!(
                "Validate a CC4 technical_lut (input transform) request against the current revision, visual clip type, Core descriptor, and the project LUT asset table, then return one unapplied InsertEffect at a computed insert_index, or SetEffectParam operations when the clip already carries a technical_lut. The index is the first position satisfying the CC4 stage order (technical, then correction, then creative), so an ordering rejection is unreachable. Evidence-only: nothing is applied. Controls: {}.",
                lut_node_parameter_summary(ColorNodeKind::TechnicalLut)
            ),
            schema_object::<LutNodePlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_creative_look",
            format!(
                "Validate a CC4 creative_look request against the current revision, visual clip type, Core descriptor, and the project LUT asset table, then return one unapplied InsertEffect at a computed insert_index, or SetEffectParam operations when the clip already carries a creative_look (append=true stacks another). The index is the first position satisfying the CC4 stage order, so an ordering rejection is unreachable. Evidence-only: nothing is applied. Controls: {}.",
                lut_node_parameter_summary(ColorNodeKind::CreativeLook)
            ),
            schema_object::<LutNodePlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "list_look_assets",
            "Return the timeline revision, the built-in generated look catalogue (name, title, size, pinned sha256), and every project LUT asset with its id, title, sha256, kind, size, byte length, authored space, provenance, live availability, expected store path, and the clip/effect ids referencing it. Compact: no samples. Availability is runtime state and is never persisted; it reports unknown_no_store until the project is saved.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "import_lut_asset",
            "Import a 3D .cube into the saved project's LUT store after confirmation. Register an undoable AddLutAsset at the expected revision. Reuse requires matching bytes and authored_space. Refusal leaves files and document unchanged. Unsaved projects return project_not_saved.",
            schema_object::<ImportLutAssetArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(true),
        ),
        Tool::new(
            "convert_legacy_look",
            "Replace one legacy look_lut or cube_lut with an equivalent managed creative_look at its exact vector position, at the expected revision, as one journaled and undoable batch. A look_lut resolves its preset_token to the built-in generated asset (0 identity, 1 warm, 2 cool, 3 monochrome, 4 bleach_bypass) and registers it, reusing an SDR record with the same content hash; a cube_lut's external path is imported into the project LUT store first, which asks for confirmation before reading or writing any byte and needs a saved project. This is the only path that can submit the [AddLutAsset, ConvertLegacyLook] batch: AddLutAsset is refused on every plan path. The result is deliberately not bit-identical to the legacy stage, which clamped to [0, 1] in display space and mixed intensity in the encoded domain, so conversion is never automatic. Call get_color_context first: legacy_look_conversions lists every convertible node with its status and recovery_action.",
            schema_object::<ConvertLegacyLookArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        Tool::new(
            "render_color_proof",
            "Render an isolated managed-compositor CC1 BEFORE/AFTER proof at one exact project frame. The revision-bound integer primary correction is evidence-only: the live document is never mutated, and the response includes the mapped PNG cells, exact unapplied operations, resolved parameters, source/profile metadata, and objective deltas. Send effect_id (with no parameters) to proof a stored managed colour node instead: the BEFORE cell is the same composite with that node removed, and look_comparison selects before, after, or bypass for the AFTER cell.",
            schema_object::<RenderColorProofArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_media_status",
            "Return the exact timeline revision, every asset path and persisted fingerprint, current filesystem availability, derived-analysis lifecycle, and the honest in-memory preview contract. Availability is dynamic and is never persisted into the project.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_cache_status",
            "Return typed inventory for every owned media-cache family, including disk roots, file counts, bytes, repopulation notes, and the explicitly unsupported generated-proxy family.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "clear_media_cache",
            "Clear exactly one owned media-cache family as a non-Core side effect. This never deletes project state or source media; unsupported generated proxies return a typed unsupported result.",
            schema_object::<ClearMediaCacheArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "relink_media",
            "Probe and hash a replacement path and apply an undoable relink at the expected revision. Match kind, frame rate, duration, resolution and any known fingerprint. For an estimated interchange asset with an unknown fingerprint, match frame rate and cover every clip with compatible media. An unknown fingerprint requires allow_unverified_source.",
            schema_object::<RelinkMediaArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(true),
        ),
        // Compact authority: the six served dispatcher descriptors live in
        // their `compact_*_tool` constructors, called here at their registry
        // positions so the full registry and the served surface cannot drift.
        compact_search_capabilities_tool(),
        compact_get_capability_tool(),
        compact_invoke_capability_tool(),
        compact_prepare_edit_plan_tool(),
        compact_commit_edit_plan_tool(),
        compact_discard_edit_plan_tool(),
        Tool::new(
            "get_silences",
            "Return cached windowed-RMS silence spans for one asset in exact source frames and seconds, or background analysis status. For safe cutting, reported spans are clamped against cached transcribed words plus a 100 ms fps-aware margin; when no transcript is cached, the existing fixed 100 ms margin is used. Cached detector spans remain unchanged.",
            schema_object::<SilencesArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_timeline_silences",
            "Return cached silence spans mapped through clips to exact project frames and seconds, filtered by a caller-selected final cuttable duration. Transcript protection and the 100 ms fps-aware margin are applied before the duration gate.",
            schema_object::<TimelineSilencesArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_audio_levels",
            "Measure per-track, per-bus, and master loudness through the mix, including each track's gain, pan, mute, and solo state. Loudness and sample peak are reported in hundredths of a unit, and read `none` for a stem that decoded silent, which is what a muted or solo-suppressed track reports. The master also reports its momentary and short-term maxima, loudness range, and true peak, `none` where the programme is too short to measure one. Omit both frame bounds to measure the whole timeline; give either bound to measure a half-open project-frame window; a range shorter than one 400 ms gating block is refused. This capability is read-only and produces no edit operations.",
            schema_object::<AudioLevelsArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_audio_spectrum",
            "Measure the third-octave spectrum of one mix point through the real mix path: 31 ISO nominal bands from 20 Hz to 20 kHz, reported in hundredths of a dBFS, where a full-scale sine inside one band reads 0. Measure the master by default, or one track's post-track-stage stem, or one bus's post-chain stem. The five bands below 63 Hz are narrower than the analysis window and are flagged window_limited. The range must cover at least 24576 sample frames (512 ms at 48 kHz). Omit both frame bounds to measure the whole timeline. Use it to justify an EQ move before proposing one. This capability is read-only and produces no edit operations.",
            schema_object::<AudioSpectrumArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_audio_qc",
            AUDIO_QC_DESCRIPTION,
            schema_object::<AudioQcArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_audio_repair",
            AUDIO_REPAIR_DESCRIPTION,
            schema_object::<AudioRepairArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_scene_changes",
            "Return cached proxy-resolution scene boundaries and confidence scores for one asset.",
            schema_object::<SceneChangesArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_timeline_scene_changes",
            "Return cached scene boundaries mapped through clips to exact project frames and seconds.",
            schema_object::<TimelineDerivedArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_beats",
            "Return cached rhythmic onsets, strength scores, and estimated tempo for one asset in exact source frames, or queue deterministic background analysis.",
            schema_object::<BeatsArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_timeline_beats",
            "Return rhythmic onsets mapped through clips to exact project frames, with structured data suitable for beat-aware cutting.",
            schema_object::<TimelineBeatsArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_music_structure",
            "Infer a compact beat/bar/phrase hypothesis from one audio asset's mapped timeline beats. Results are heuristic candidates, not guaranteed music theory; this read-only capability produces no edit operations and never changes the timeline.",
            schema_object::<MusicStructureArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_dialogue_assembly",
            "Build and validate an exact, gapless AddClip plan from ordered dialogue assets using ready transcripts and raw silence analysis. It removes qualifying detector spans and optional conservative filler words without model-side frame arithmetic, then returns an opaque plan id ready for commit_edit_plan.",
            schema_object::<DialogueAssemblyPlanArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "plan_beat_pacing",
            "Build and validate a deterministic, revision-gated SplitClip plan from fully analyzed timeline beats. Selected beats are inspectable in ascending order and operations are safely ordered newest-first; inspect the returned prepared_edit_plan preview, then commit its opaque plan id.",
            schema_object::<BeatPacingPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_beat_montage",
            "Build a source-feasible hard-cut montage timed to one analyzed music asset. The model owns every shot choice and the final order; the planner only selects beat boundaries that satisfy the supplied source envelopes and duration constraints, with no hidden transition, retime, or semantic replacement. Explicit anchors remain exact unless anchor_repair opts into a non-negative maximum movement bound and optional locked indices; requested, resolved, and per-anchor movement evidence is returned for review. When a bounded repair is infeasible but the same selects and cadence have a global solution, the structured error returns the nearest valid schedule and an exact retry patch instead of forcing repeated guesses. An optional cadence contract validates rounded shot-duration buckets and similar runs before the prepared plan is stored. Returns an inspectable plan and opaque prepared_edit_plan preview without mutating the timeline.",
            schema_object::<BeatMontagePlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_music_fit",
            "Build one exact-duration real-time ThreePointEdit for an audio asset and project range. By default it starts on the eligible beat nearest preferred_source_start. Supplying both preferred_source_end and a non-negative maximum_end_drift_frames instead selects among eligible beat starts by endpoint distance first, then start preference and strength; it fails closed if no bounded endpoint fit exists. The plan returns exact endpoint evidence and never loops or time-stretches music.",
            schema_object::<MusicFitPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_speaker_multicam",
            "Build and validate a revision-gated multicam overwrite plan from real diarization labels, explicit speaker-to-angle assignments, and an existing sync group. Missing or ambiguous speaker data is returned as an error; inspect the returned prepared_edit_plan preview, then commit its opaque plan id.",
            schema_object::<SpeakerMulticamPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_audio_ducking",
            "Build one revision-gated music-under-dialogue gain ride that REPLACES the music track's whole gain automation, keyed relative to that track's parked fader so an already-trimmed music level survives, refused by name when a gain curve already exists unless replace is true, and reporting measured as null with a stated reason - while still committing the curve - when no flat window reaches the 400 ms loudness gating block. Dialogue windows come from the selected dialogue tracks' silence analysis and any ready diarized transcript, merged in project frames and extended by hold_milliseconds; each merged window gets four linear keys, at attack before its start, at its start, at its end, and at release after its end. An optional range restricts which dialogue spans are considered and clamps the emitted curve; it never restricts the measurement. It emits exactly one SetTrackAutomation on gain_tenth_db, raises no confirmation because it removes nothing, and mutates nothing until commit_edit_plan.",
            schema_object::<AudioDuckingPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_audio_normalization",
            "Measure the rendered timeline mix, build compressor/gain/true-peak-limiter processing with lossy-codec peak headroom for selected source tracks, render and remeasure the candidate in memory, and return a revision-gated plan only when it meets the requested LUFS target and sample-peak ceiling, on a bus that declares 5 ms of lookahead so a running playback stops and re-cues once when the plan is committed.",
            schema_object::<AudioNormalizationPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_clip_fades",
            "Propose short audio fade-in and fade-out frame counts on media clips whose head or tail window reads above threshold_dbfs_hundredths, emitting set_clip_audio only - never adding a curve, never overwriting a fade that is already non-zero - and skipping any clip that holds no whole window with a per-clip reason in structured content instead of failing the whole plan. The window is the proposed fade itself, clamped to 1000 ms - the audio the ramp would act on - and the decision reads the track stem's RMS level in dBFS over it, measured in one short-window pass per track rather than one render per clip edge. Each proposal carries that clip's existing gain and its untouched fade through, and clamps the pair so fade_in plus fade_out never exceeds the clip duration. Returns an opaque prepared_edit_plan preview; the timeline is unchanged until commit_edit_plan.",
            schema_object::<ClipFadesPlanArgs>(),
        )
        .with_annotations(read_only()),
        // MO1 R20: registered directly after `plan_clip_fades`, the
        // placement IN1 §6.1 used for `get_incidents`. Registry-only, so
        // the served quad does not move; the registry sextuple does.
        Tool::new(
            "plan_motion",
            "Propose editable motion on a video clip, refused by name for existing target curves unless replace is true, within a 4 KiB response budget. Use fade_in or fade_out for opacity. Use slide_in, slide_out, drift, spin, pulse, bounce or wiggle for timed transform keys. Optional range gives clip-local frames [start, end). The endpoints hold outside the range. Replacement rewrites the entire affected channel. By default push_in, pull_out, pan_left, pan_right and ken_burns span the clip. Static pip places a quarter-size inset at bottom right. typewriter shows a title word by word. Missing effects are added neutral. Adjust outgoing easing with {bezier:{x1,y1,x2,y2}} using integers from 0 to 255. Review the returned operations before prepare_edit_plan and commit_edit_plan. This proposal applies nothing.",
            schema_object::<MotionRequest>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "preview_solo",
            "Render one video-track clip solo as a PNG strip of sampled frames plus a sampling report, so its own contribution is visible. context isolated draws it alone over black, below draws it over its true below-stack with above-layers hidden; default isolated for normal blend, below otherwise, and adjustments are always below as BEFORE-over-AFTER pairs. samples 2..16 (default 8) spread evenly over the span; full_res renders one midpoint at working resolution instead. The report names frames, cell size, backend provenance, per-sample hashes and disabled frames as inactive cells. Budgets degrade to 2 samples then half-size thumbnails; otherwise solo_over_budget, JSON-only. Read-only and revision-gated.",
            schema_object::<crate::solo::SoloArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_dialogue_repair",
            "Build a measured denoise, hum-removal and de-click chain at the head of the selected audio tracks' bus and REFUSE it, naming both numbers, when the measured signal-to-noise gain falls under minimum_snr_gain_db_hundredths - the floor is a 10th-percentile short window rather than a detected silence, so continuous speech reads a higher floor and a lower gain than material carrying real room tone. The noise profile is learned over the longest silence span on those tracks, so a project whose silence analysis has not finished is refused with a different sentence from one whose longest silence is too short to learn over. An existing bus is reused with its own effects preserved and the repair prefix inserted at the head; a chain that would exceed the 20 ms lookahead budget is refused by name before it can fail inside a plan; replace must be true to rebuild a repair prefix that is already there. Returns an opaque prepared_edit_plan preview; the timeline is unchanged until commit_edit_plan.",
            schema_object::<DialogueRepairPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "capture_room_tone",
            "Decode one source range of an existing asset at 48 kHz stereo, write it into this project's room-tone store as a content-addressed WAV, and register it as one ordinary AddAsset - this WRITES BYTES under the project directory, so it asks for confirmation first and reports a refusal rather than silently skipping. The capture must be at least 500 ms and at most 60 s, and it is truncated down to a whole 30 fps asset frame so plan_room_tone_fill can tile it to an exact gap length. The new asset is named \"Room tone - <source asset name>\" unless name overrides it, because the store file is named after its own digest. Idempotent by content: a second identical capture returns the existing asset_id and emits no operation instead of failing as a duplicate. Frames are exact source integers of the named asset.",
            schema_object::<CaptureRoomToneArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "plan_room_tone_fill",
            "Propose butt-joined room tone clips that fill one audio track's leading and interior gaps - never the trailing one, which is not a hole - on that same track with no fade, skipping any gap it cannot fill to the exact frame with a per-gap reason instead of failing the whole plan. Each gap is tiled forward from the chosen room-tone asset and capped at maximum_tiles, and every tile's source range is picked so the fill's mapped project length equals the gap exactly, which is why a 60 fps project reading a 30 fps audio-only asset can only fill even-frame gaps and skips the rest. asset_id defaults to the project's sole registered room-tone asset; a project with none is refused by name rather than assumed. It raises no confirmation because a fill removes nothing, and it is idempotent: a filled gap is not a gap, so a second run over the committed timeline proposes nothing. Returns an opaque prepared_edit_plan preview; the timeline is unchanged until commit_edit_plan.",
            schema_object::<RoomToneFillPlanArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_sound_cue",
            "Align an imported audio-only hit to a main timeline frame, marker or clip-local frame. impact_sample defaults to 0 at 48 kHz. Frame rounding shows positive error for late hits. exact=true uses samples and fade_out_samples instead of fade_out_frames. Gain defaults to -140 tenths of a dB (-600 to 120). Use a free audio track_id or SFX. Review with get_review_range before commit_edit_plan.",
            schema_object::<super::sound_cues::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_analysis_status",
            "Return the uniform transcript, silence, scene, and beat job lifecycle for one asset without starting work.",
            schema_object::<AnalysisStatusArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_caption_presets",
            "List the stable clean, social, and minimal caption compositions as resolved title fields.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_captions",
            "Return generated caption text, clip ids, presets, and exact project ranges in a bounded page so transcription can be reviewed without expanding routine timeline state.",
            schema_object::<CaptionListArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_caption_corrections",
            "Build and validate one revision-bound SetTitleParam plan for up to 100 generated-caption text corrections. Returns an opaque plan id ready for commit_edit_plan; the timeline remains unchanged until commit.",
            schema_object::<CaptionCorrectionPlanArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "add_styled_captions",
            "Build transcript-timed burned-in captions with an explicit verbatim or edited-readable text contract, semantic phrase grouping, optional corrected script, and automatic subject-safe top/lower-third placement. Applies as one revision-gated undo entry.",
            schema_object::<StyledCaptionsArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "get_qa_report",
            "Run deterministic export-health checks for missing media, gaps, abrupt cuts, retimed audio, caption readability, and animated title safe-area containment.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_delivery_variants",
            "List the built-in 16:9, 9:16, and 1:1 delivery graphs and their exact output resolutions.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_delivery_profiles",
            "List the stable source-master, YouTube 1080p, vertical-short, and square-social contracts and available HDR delivery lanes at the project frame rate, including exact raster, codecs, bitrates, and the loudness target normalization and QC read.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_delivery_conformance",
            "Check the current branch with the chosen delivery profile and export settings. On HDR timelines delivery_lane selects sdr_from_hdr (default) or youtube_hlg (ten bits).",
            schema_object::<DeliveryConformanceArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "queue_export",
            "Queue a serial export of an immutable revision-gated branch snapshot using one delivery profile. On HDR timelines delivery_lane selects sdr_from_hdr (default) or youtube_hlg (ten bits). New files require no confirmation; overwrite=true always enters the human confirmation broker and source media can never be targeted. verify (default true) decodes the finished encode and records its tags, luma and RGB differences, PSNR, and decoded legality on the job record; that measurement never fails the job and never moves, renames, or deletes the output. normalize_loudness (default false) brings the finished master to the profile's loudness target under a true-peak limiter before encoding, as a job parameter rather than a document edit; every finished encode is measured for decoded loudness and true peak either way.",
            schema_object::<QueueExportArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        ),
        Tool::new(
            "get_export_jobs",
            "Return every retained export job in enqueue order with immutable request, delivery lane, conformance, progress, terminal state, error data, rendered programme light when available, and - for a verified job - the decoded post-export verification or the reason one could not run, the decoded audio loudness verification, and the normalization report.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "cancel_export",
            "Idempotently cancel one queued or running export job. The backend observes the shared cancellation token cooperatively.",
            schema_object::<ExportJobArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(true),
        ),
        Tool::new(
            "get_delivery_variant_storyboard",
            "Render a real-compositor storyboard for a non-destructive delivery aspect using an explicit 0..=100 focal point. This is deterministic cover framing, not learned subject tracking.",
            schema_object::<DeliveryStoryboardArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_editorial_readiness",
            "Run the common final editorial proof in one compact call: optional transcript-safe silence clearance, technical QA, delivery conformance, and a real delivery-profile storyboard. Set check_silence=false only when continuous program audio must be preserved or dead-air editing is outside the brief. Returns blocking details without repeating non-blocking issues.",
            schema_object::<EditorialReadinessArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "request_analysis",
            "Queue selected content-addressed analysis jobs for one asset, or all four families when kinds is omitted.",
            schema_object::<RequestAnalysisArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "cancel_analysis",
            "Cooperatively cancel one queued or running asset-analysis job and return the resulting lifecycle state.",
            schema_object::<CancelAnalysisArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "apply_edit_plan",
            "Atomically validate and apply ordered Kinewright Operations as one undo entry, only when expected_revision matches. Accepts the generated enum envelope and compact objects such as {\"op\":\"split_clip\",\"clip\":1,\"at\":30}.",
            edit_plan_schema(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "get_clip_info",
            "Return detailed live information for one clip id.",
            schema_object::<ClipInfoArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_composite_shot",
            "Open one composite shot (a nested timeline that clips can show) and return what is inside it, exactly as get_timeline_state reports the main timeline, with its timeline_revision, plus a PNG of the shot on its own when timecode is given. Every frame, track id and clip id is the shot's own. template_fields is all, or the named title texts, solid colors and shape colors plan_graphic_copy can change; set it with set_template_fields. get_timeline_state lists the shots. Edit inside one with an in_composite operation in prepare_edit_plan; create, place and unpack shots with make_composite, add_composite, add_composite_clip and break_composite. Read-only.",
            schema_object::<CompositeShotArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_graphic_copy",
            "Prepare an independent copy of a shot with titles or shapes on the main timeline. Read template_fields in get_composite_shot. For each change give a field name (ASCII case ignored) or clip id and either text or color, or a clip id and outline for a shape's outline color. When all layers are editable by default, use clip ids. Change each once. A color equal to the field's present one keeps its keys. The shot may contain titles, solids, shapes, particles and adjustment layers. Optional duration changes only the still part between entrance and exit. Check source_hold for the original frame range and minimum_duration. Uses the top video track if free or adds one. Review the prepared_edit_plan before commit_edit_plan.",
            schema_object::<super::graphic_copies::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_paste_clips",
            "Copy or cut timeline clips and paste them elsewhere as one plan, keeping their spacing and tracks. Copies keep source range, speed, effects and keys, blend mode, level, envelope, fades, title, transition and links among the copied clips. Motion track links and markers stay with the originals. Works between the main timeline and composite shots with the same frame rate. overwrite replaces what the copies land on. insert moves later clips on synced tracks along first. Returns the new clip ids and the replaced or shortened ones. Review the prepared_edit_plan before commit_edit_plan.",
            schema_object::<super::paste_clips::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "list_graphics",
            "List the built-in animated graphics (lower third, title card, end card, callout, big statistic, player comparison) with what each is for, its field names and starting values, and its default and minimum length in frames for this project. They lay themselves out for the project's frame shape. Read-only.",
            schema_object::<EmptyArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_graphic",
            "Prepare a built-in animated graphic on the main timeline as an ordinary composite shot. Take the field names from list_graphics (ASCII case ignored) and give each either text or color. Fields left out keep placeholder text, so set every text field, or pass an empty text to leave it out. Text is sized and broken into lines to fit; check tight_text for words that ended up too small. duration changes only the still part between entrance and exit. Uses the top video track if free or adds one. Review the prepared_edit_plan before commit_edit_plan. Change it later like any other shot.",
            schema_object::<super::built_in_graphics::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_speed_ramp",
            "Prepare slow motion around one moment of a clip: a speed ramp that slows down, plays slowly centred on the picture at moment, and speeds up again. The clip keeps all its pictures, so it gets longer, and later clips on synced tracks move when it would run into one. Clips linked to it follow, and the sound is muted throughout. Works on footage and composite shots, on any stretch that plays at one speed, forwards or backwards; run it again for another moment. A slow_percent above the clip's speed makes a fast part instead. Returns the exact operations, where the moment is afterwards and the new length. For a freeze, a reverse or any other shape use set_clip_time_remap. Review the prepared_edit_plan before commit_edit_plan.",
            schema_object::<super::speed_ramps::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_camera_match",
            "Match a 3D model clip's still camera to footage from two pairs of lines read off one frame, so the model stands on the surface they follow. The two lines of a pair follow parallel edges and the pairs run at right angles, like the four sides of a table. Long lines far apart match best. Returns the exact set_model_camera operation, the camera, how far the lines miss, and the proposed frame with the matched surface drawn as a grid. Works on the main timeline and in a composite shot. Changes nothing and holds no plan. Check that the grid lies on the surface, then pass operations to prepare_edit_plan. Use center when several pictures overlap or the picture was cropped off centre.",
            schema_object::<super::camera_match::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_source_info",
            "Inspect one asset as source media with optional exact source-frame in/out marks. Returns the evidence snapshot's timeline_revision, typed compatible video/audio destinations with track ids and sync-lock state, technical metadata, cached transcript words, speaker labels, scene boundaries, beats, and analysis lifecycle for that range.",
            schema_object::<SourceInfoArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_source_program_edit",
            "Prepare one revision-safe compound source/program edit from exactly three of source_in, source_out, timeline_in, and timeline_out. Destinations are explicit optional video_track and audio_track ids; Core derives the missing boundary once, inserts or overwrites atomically, and links a dual-route A/V pair. Returns resolved ranges, destinations, and an opaque prepared_edit_plan without changing the live timeline.",
            schema_object::<SourceProgramEditArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_review_range",
            "Review cut continuity, picture and sound in the program, a prepared edit or a source. Use motion for every frame plus stereo WAV (up to 48 frames, one for detail). Use compare_motion with plan_id for A/B at the same revision (24 frames per cut). Use frames_and_audio for an overview. An mp4 request returns that overview on Codex and embedded video elsewhere. All limits include handles, at most 6 seconds and 360 frames. Trace cached words with audio.inputs and clip_path before gain and effects. Only claim media you receive. No timeline or playback changes.",
            schema_object::<ReviewRangeArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_source_storyboard",
            "Render a bounded PNG contact sheet directly from one video asset's source frames. The manifest includes the evidence snapshot's timeline_revision and maps every cell to its exact source frame, asset id, and requested half-open source range without changing the timeline.",
            schema_object::<SourceStoryboardArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_source_shot_board",
            "Return scene-derived source-shot candidates for one video asset and render start/middle/end evidence cells for each. The manifest includes the evidence snapshot's timeline_revision. By default candidates are sampled across the complete requested source range so one bounded call exposes the whole asset; use candidate_selection=page only for consecutive pagination. An optional inclusive minimum_duration_frames filters short candidates while preserving original candidate ids and indexes. minimum_confidence_basis_points controls scene-boundary sensitivity (0..=10000, default 1000); raise it for motion-heavy footage when weak differences over-segment a continuous shot. The manifest reports selection strategy, selected positions, requested, filtered, returned, and total counts. Candidate ids, exact half-open source ranges, and scene-boundary confidence provenance are stable; this inspector never changes the timeline.",
            schema_object::<SourceShotBoardArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_cut_neighborhoods",
            "Render exact outgoing and incoming program frames at selected contiguous media cuts on one video track. Check for flashes, dirty handles and baked cuts. Each side stops at its clip boundary. An RGB change above the threshold between adjacent incoming frames triggers FAILED. Missing requested frames or fewer than two incoming frames give INCOMPLETE unless a change already triggered FAILED. Only PASSED sets clean to true. Check the pictures for stutters and overlays even on a clean sheet.",
            schema_object::<CutNeighborhoodsArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "search_media",
            "Search the media graph by name/path text, cached transcript words, speaker label, media kind, resolution, duration, scene density, beat density, and transcript availability. Returns stable asset ids and exact matching source ranges for source-monitor and three-point edits.",
            schema_object::<MediaSearchArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_frame_at",
            "Render an actual PNG image at an exact project frame, downscaled to at most 512 pixels wide.",
            schema_object::<FrameAtArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_video_scopes",
            "Measure RGB and luma histograms, clipping, channel means, and a 64-column luma waveform from the real post-effect compositor output at an exact project frame. Use this before and after color or exposure edits instead of guessing from effect values.",
            schema_object::<VideoScopesArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_video_scopes_v2",
            "Measure waveform, RGB parade, histograms and statistics for frames or a half-open range, optionally within an ROI or matte. The default monitoring_post_composite stage includes clipping and vectorscope data. Only monitor scopes allow explicit proxy sampling. On HDR timelines request post_grade_scene_float for full-resolution working light in nits at project white and peak, with 257 histogram bins.",
            schema_object::<VideoScopesV2Args>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "analyze_color_shot",
            "Return evidence-only CC2 diagnosis for one explicit visual shot: bounded full-resolution-aware scopes, ROI/temporal provenance, signed measurements, confidence, and assumptions. This call never mutates the timeline.",
            schema_object::<AnalyzeColorShotArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_color_qc",
            COLOR_QC_DESCRIPTION,
            schema_object::<ColorQcArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "plan_shot_match",
            "Compare one explicit reference shot with one or more candidate shots and return signed deltas, retained reference evidence, confidence/assumptions, and exact revision-gated primary_correction operations for each candidate. The proposal is evidence-only; review the visible operations and submit the desired subset through prepare_edit_plan.",
            schema_object::<PlanShotMatchArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "track_mask_region",
            "Track an existing bounded mask region through one media clip using deterministic sequential template matching on isolated compositor frames. Returns confidence observations plus revision-gated SetEffectKeyframes operations for the mask center; it never silently mutates the timeline. When the mask holds windows, window_index names the one to follow; its centre is then smoothed and low-confidence samples are dropped and reported, as track_matte_window does. The tracking template is the stored region rescaled onto the composite, so mask width_percent x layer scale and height_percent x layer scale must each be in 1..=75 at every sampled frame.",
            schema_object::<TrackMaskArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "inspect_grade_matte",
            "Measure one colour node's matte coverage at one exact project frame: covered/full/partial pixel counts, covered_basis_points, a 16-bucket coverage histogram, the tightest bounding box, the coverage-weighted centroid, the resolved 48 matte integers, active/inactive_reason, full renderer provenance, and a PNG of the coverage itself. A mask or chroma_key effect id measures that layer alpha instead: 255 is kept, 0 is removed. Read-only. A node that is inactive, carries no matte, or that this build cannot proof fails typed rather than returning a blank frame.",
            schema_object::<InspectGradeMatteArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "track_matte_window",
            format!(
                "Track one matte window through a media clip by deterministic sequential template matching on composited thumbnails that exclude the tracked node itself, then return raw observations, the M40-smoothed curves, and a revision-gated prepared edit plan of two SetEffectKeyframes on the window centre. It commits nothing. Smoothing is pinned: three-sample median filter, dead zone {MATTE_TRACK_DEAD_ZONE_BASIS_POINTS}, maximum step {MATTE_TRACK_MAX_STEP_BASIS_POINTS} basis points, Linear interpolation. Boundary: {MATTE_TRACKING_BOUNDARY}",
            ),
            schema_object::<TrackMatteWindowArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "track_reframe_subject",
            "Follow an explicitly seeded subject region through a clip using deterministic sequential template matching, then build an offline-lookahead camera path that contains every tracked box within explicit face-safe focus and maximum-step bounds. Returns an explicit error when full containment is infeasible plus confidence observations and a revision-gated plan; this is not a learned person detector and never silently mutates the timeline.",
            schema_object::<TrackReframeArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "motion_track",
            "List or inspect named subject tracks. Save a track_graphic pass with its first follower. Attach a graphic using recorded channels or centre an existing mask, or one active zero-based window of a mask (mask_window) or colour node (matte_window), without decoding. Correct replaces the correction list and retracks all followers together. Detach keeps keys. Remove only unused tracks. Edits return prepared_edit_plan. Review held_frames, recovered_frames and carried_pose_frames before committing.",
            schema_object::<super::tracked_graphics::shared::tools::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "track_graphic",
            "Attach a title, composite shot or graphic to a moving subject. Place the graphic first. Pick a source region in output coordinates on the graphic's first frame. Track the isolated source across the graphic. Position is the default. Select motion to also scale or rotate the graphic and its offset around the subject. Prepares editable transform keys. A lost subject holds until it is clearly found again. Review held_frames and recovered_frames and use corrections to reseed after occlusion or drift. Scale and rotation need a fixed graphic anchor. Check carried_pose_frames for corrections that kept the previous size and angle. Preview with get_review_range before committing.",
            schema_object::<super::tracked_graphics::TrackGraphicArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_timeline_storyboard",
            "Render a bounded PNG contact sheet from the real timeline compositor with a cell-to-frame manifest and timeline revision. Use it to survey footage and as visual proof after editing.",
            schema_object::<StoryboardArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_transcript",
            "Read an asset's timed transcript or transcription status. Optional source_range limits words to a half-open source-frame window. Replies show total word counts and page timing lines at 24 KiB, with room for one oversized line. Pass next_cursor with the same arguments to continue. Word spans are approximate decoder alignments; ends are not measured speech boundaries.",
            schema_object::<TranscriptArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_transcripts",
            "Read transcripts or transcription status for up to 32 assets in order. Optional source_range is applied in each asset's source frames. Replies show total word counts and share 24 KiB of timing lines across assets, with room for one oversized line. Pass next_cursor with the same assets and range to continue. Word spans are approximate decoder alignments; ends are not measured speech boundaries.",
            schema_object::<TranscriptsArgs>(),
        )
        .with_annotations(read_only()),
        dialogue_dispatch::transcript_tool(),
        Tool::new(
            "get_script_takes",
            "Find and compare complete takes of each script line by words, pause and duration in transcribed recordings. Each take has exact source ranges. Case and punctuation do not matter, and 18% equals eighteen percent. A different number, unit, name or negation is never a take. Lines may be recorded in any order, and a long pause does not split a take. Each line has a state: takes_found (at least one clean take), only_uncertain_takes, no_complete_take, search_incomplete (not missing, search fewer lines) or needs_answer (classify its unclear text with passages). Clean takes are in takes. Those in uncertain_takes have reasons: cut_from_longer_sentence (the speaker said more in that sentence: read before.left_out and after.left_out, and use the take only if the line still says the same without them) or number_uncertain (listen to the number). Items in near_misses_not_usable only explain what differs. Ranges, duration and longest_pause use source frames. See the guide for gap, duration_ms and checking the cut. Next, choose one take per line and give each asset_id and source_range in script order to plan_dialogue_assembly. That planner shortens silence and removes fillers, so set remove_fillers to false if the script itself says um. Read-only.",
            schema_object::<super::script_takes::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "import_model",
            "Import a self-contained GLB 3D model into a saved local project after confirmation. Returns model_asset.id for add_model_clip in prepare_edit_plan. The project keeps a copy. Identical files reuse the same id. Check placement with preview_solo. For a model whose surfaces or cameras are reported as not inspected, send model_asset instead of path: it reads both from the project's copy and changes nothing else.",
            schema_object::<super::models::ImportModelArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(true),
        ),
        Tool::new(
            "get_model_parts",
            "List the surfaces of an imported 3D model that can show a composite shot, for set_model_screen. Each row has part, the exact key to send, and name, its readable label. A file_specific part is lost when the model file changes. Pass next_cursor to continue.",
            schema_object::<super::models::ModelCatalogArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "get_model_cameras",
            "List the perspective cameras inside an imported 3D model, for set_model_camera. Each row has camera, the exact key to send, and name, its readable label. A file_specific camera is lost when the model file changes. Pass next_cursor to continue.",
            schema_object::<super::models::ModelCatalogArgs>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            super::blender::INSPECT,
            "Read the cameras, frame range, size, frame rate and engine of a Blender scene. Send scene for one already in the project, path to copy a .blend file into a saved local project after confirmation, or script to build one in Blender's sandbox where a person has allowed scripts. A person has to approve Blender once in Kinewright. clip_defaults is what render_blender_clip uses when you send only scene, and problem says why the scene cannot render as it is. Files a scene needs must be packed inside it.",
            schema_object::<super::blender::InspectArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(true),
        ),
        Tool::new(
            super::blender::STILL,
            "Render one frame of a Blender scene in the project and return it as an image. Use it to check the camera, light and engine before a clip. Nothing is added to the bin or the timeline.",
            schema_object::<super::blender::StillArgs>(),
        )
        .with_annotations(rendering()),
        Tool::new(
            super::blender::CLIP,
            "Render an inclusive frame range for a stored Blender scene and add the silent clip to the bin. A single frame adds a still. Place either with the returned asset id in prepare_edit_plan. Repeat with fresh set to false to reuse a clip or resume after user cancellation. Set fresh to true to render a separate take from the start.",
            schema_object::<super::blender::ClipArgs>(),
        )
        .with_annotations(rendering()),
        Tool::new(
            "import_media",
            "Probe a media path, then add the resulting asset metadata through Operation::AddAsset when expected_revision still matches.",
            schema_object::<ImportMediaArgs>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(true),
        ),
        Tool::new(
            "plan_angle_cuts",
            "Plan cuts between the synced cameras of a sync group that is already on the main timeline. Each cut names a frame and an angle, and shows that camera from there to the next cut; whole_shot changes the camera of the shot already there and adds no cut. Sync comes from the uncut sound under the pictures, which is never changed. Effects, their keys and the transition into a shot are kept. Refused, naming the cut, where the camera was not recording, inside a transition, or where a shot plays its own sound. Returns each switch with its exact start, end and source frame, notes on anything moved or left behind, and an opaque prepared_edit_plan preview; the timeline is unchanged until commit_edit_plan.",
            schema_object::<super::angle_cuts::Request>(),
        )
        .with_annotations(read_only()),
        Tool::new(
            "queue_transparent_export",
            "Queue one clip as numbered 16-bit PNG files that keep its transparency (sRGB, straight alpha), one file per project frame at the full frame size, without sound. Works for titles, solids, stills, footage and composite shots, also for a clip inside a shot. output_folder must be new or empty, and appears only when every file is written and checked. The clip keeps its effects, title reveal, fades and track matte. Its blend mode, adjustments above it and the picture a push would move are left out, and the job's notes name them. A clip that is the track matte of others is exported as its own picture. Adjustment clips are refused. Follow it with get_export_jobs, whose report counts files, empty frames and clipped_frames, where see-through pixels were brighter than a PNG can hold. Stop it with cancel_export.",
            schema_object::<super::transparent_export::Request>(),
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(true),
        ),
        super::project_decisions::tool(),
    ]
}

/// Blender runs and its frames are stored, but no earlier result is replaced.
fn rendering() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .idempotent(false)
        .open_world(false)
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct EmptyArgs {}
