use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    sync::Arc,
};

use kinewright_core::{
    AssetId, AssetTranscript, AutomationCurve, ClipContent, ClipId, Document, Effect,
    FrameRounding, LinkId, MAIN_TIMELINE, MatteChannel, NOISE_PROFILE_BAND_COUNT,
    NOISE_PROFILE_PARAMETER_NAMES, PROFILE_BAND_NEUTRAL_TENTH_DB, PanLaw, ParamValue, Rational,
    SceneStatus, ShapeKind, SilenceSpan, SilenceStatus, TRACK_AUTOMATION_PARAMETERS,
    TemplateFields, TimeCode, TimelineSceneChange, TimelineSilenceSpan, Title, TrackKind,
    TranscriptStatus, is_noise_profile_parameter, map_frames_with_rounding,
};

use crate::shrink_silence_span_for_cutting_with_transcript;

#[must_use]
// Debug formatting keeps asset paths quoted and escaped in the stable text protocol.
#[allow(clippy::too_many_lines, clippy::unnecessary_debug_formatting)]
pub fn render_timeline_state(document: &Document) -> String {
    let mut output = String::new();
    let visible_marker_count = document
        .markers
        .iter()
        .filter(|marker| !is_internal_marker_label(&marker.label))
        .count();
    let _ = writeln!(
        output,
        "project fps={}/{} size={}x{} duration={}",
        document.fps.numerator(),
        document.fps.denominator(),
        document.resolution.0,
        document.resolution.1,
        frame_and_seconds(document.duration, document.fps),
    );
    if let Some(open) = &document.opened {
        let _ = writeln!(output, "inside composite {} {:?}", open.id, open.name);
        render_template_fields(&mut output, document, &open.template_fields);
    }
    let clip_count = document
        .tracks
        .iter()
        .map(|track| track.clips.len())
        .sum::<usize>();
    let _ = writeln!(
        output,
        "tracks={} clips={} assets={} markers={} link_groups={} bins={} string_outs={} sync_groups={}",
        document.tracks.len(),
        clip_count,
        document.media_pool.len(),
        visible_marker_count,
        link_groups(document).len(),
        document.catalog.bins.len(),
        document.catalog.string_outs.len(),
        document.catalog.sync_groups.len(),
    );

    for model in &document.model_assets {
        let _ = writeln!(
            output,
            "model {} {:?} triangles={} screen_parts={} cameras={} animation={:?} ignored_extensions={:?}",
            model.id,
            model.title,
            model.triangles,
            catalog_size(model.parts.as_deref()),
            catalog_size(model.cameras.as_deref()),
            model.animation,
            model.ignored_extensions
        );
    }
    for scene in &document.blender_scenes {
        let _ = writeln!(
            output,
            "blender_scene {} {:?} byte_len={}",
            scene.id, scene.title, scene.byte_len
        );
    }
    for track in &document.tracks {
        let kind = track_kind_name(track.kind);
        let _ = writeln!(
            output,
            "track {} {kind} sync_lock={} clips={}{}",
            track.id,
            track.sync_lock,
            track.clips.len(),
            render_track_mix(document, track),
        );
        let caption_clips = track
            .clips
            .iter()
            .filter(|clip| {
                matches!(
                    &clip.content,
                    ClipContent::Title(title) if title.caption_preset.is_some()
                )
            })
            .collect::<Vec<_>>();
        if !caption_clips.is_empty() {
            let clip_ids = caption_clips
                .iter()
                .map(|clip| clip.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let fitted = caption_clips
                .iter()
                .filter(|clip| {
                    clip.effects.iter().any(|effect| {
                        effect
                            .keyframes
                            .values()
                            .chain(&effect.enabled_curve)
                            .any(|curve| curve.motion.is_some())
                    })
                })
                .map(|clip| clip.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let presets = caption_clips
                .iter()
                .filter_map(|clip| match &clip.content {
                    ClipContent::Title(title) => title.caption_preset,
                    _ => None,
                })
                .map(kinewright_core::CaptionPreset::as_str)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",");
            let motions = caption_clips
                .iter()
                .map(|clip| caption_motion_name(&clip.effects))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",");
            let start = caption_clips
                .iter()
                .map(|clip| clip.timeline_start)
                .min()
                .unwrap_or(TimeCode::ZERO);
            let end = caption_clips
                .iter()
                .filter_map(|clip| {
                    document
                        .clip_duration(clip)
                        .ok()
                        .and_then(|duration| clip.timeline_start.checked_add(duration))
                })
                .max()
                .unwrap_or(start);
            let _ = write!(
                output,
                "  captions cues={} clip_ids={} timeline={}..{} presets={} motions={}",
                caption_clips.len(),
                clip_ids,
                frame_and_seconds(start, document.fps),
                frame_and_seconds(end, document.fps),
                presets,
                motions,
            );
            if !fitted.is_empty() {
                let _ = write!(output, " (auto-fit) fitted_clip_ids={fitted}");
            }
            output.push('\n');
        }
        for clip in &track.clips {
            if let ClipContent::Freeze(freeze) = &clip.content {
                let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
                let end = clip
                    .timeline_start
                    .checked_add(duration)
                    .unwrap_or(clip.timeline_start);
                let asset = document.asset(clip.asset);
                let asset_name = asset.map_or("<missing>", |asset| asset.name.as_str());
                let _ = writeln!(
                    output,
                    "  clip {} freeze asset={} {:?} source_frame={} timeline={}..{} duration={} effects={} transition_in={}{}",
                    clip.id,
                    clip.asset,
                    asset_name,
                    source_frame_and_seconds(freeze.source_frame, asset.map(|asset| asset.fps),),
                    frame_and_seconds(clip.timeline_start, document.fps),
                    frame_and_seconds(end, document.fps),
                    frame_and_seconds(duration, document.fps),
                    render_effects(&clip.effects),
                    render_transition(clip.transition_in.as_ref()),
                    render_clip_blend(clip),
                );
                continue;
            }
            if let ClipContent::Title(title) = &clip.content {
                if title.caption_preset.is_some() {
                    continue;
                }
                let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
                let end = clip
                    .timeline_start
                    .checked_add(duration)
                    .unwrap_or(clip.timeline_start);
                let _ = writeln!(
                    output,
                    "  clip {} title={} timeline={}..{} duration={} params={} effects={} transition_in={}{}",
                    clip.id,
                    title.text.escape_debug(),
                    frame_and_seconds(clip.timeline_start, document.fps),
                    frame_and_seconds(end, document.fps),
                    frame_and_seconds(duration, document.fps),
                    render_title(title),
                    render_effects(&clip.effects),
                    render_transition(clip.transition_in.as_ref()),
                    render_clip_blend(clip),
                );
                continue;
            }
            if let ClipContent::Composite(shot) = clip.content {
                let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
                let end = clip
                    .timeline_start
                    .checked_add(duration)
                    .unwrap_or(clip.timeline_start);
                let _ = writeln!(
                    output,
                    "  clip {} composite={shot} {:?} timeline={}..{} duration={} source={}..{} effects={} transition_in={}{}{}{}",
                    clip.id,
                    document.composite_name(shot).unwrap_or("<missing>"),
                    frame_and_seconds(clip.timeline_start, document.fps),
                    frame_and_seconds(end, document.fps),
                    frame_and_seconds(duration, document.fps),
                    source_frame_and_seconds(clip.source_range.start, document.composite_fps(shot)),
                    source_frame_and_seconds(clip.source_range.end, document.composite_fps(shot)),
                    render_effects(&clip.effects),
                    render_transition(clip.transition_in.as_ref()),
                    render_clip_audio(clip),
                    render_clip_speed(document, clip),
                    render_clip_blend(clip),
                );
                continue;
            }
            if let Some(kind) = render_generated_kind(&clip.content) {
                let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
                let end = clip
                    .timeline_start
                    .checked_add(duration)
                    .unwrap_or(clip.timeline_start);
                let _ = writeln!(
                    output,
                    "  clip {} {kind} timeline={}..{} duration={} effects={} transition_in={}{}",
                    clip.id,
                    frame_and_seconds(clip.timeline_start, document.fps),
                    frame_and_seconds(end, document.fps),
                    frame_and_seconds(duration, document.fps),
                    render_effects(&clip.effects),
                    render_transition(clip.transition_in.as_ref()),
                    render_clip_blend(clip),
                );
                continue;
            }
            let asset = document.asset(clip.asset);
            let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
            let end = clip
                .timeline_start
                .checked_add(duration)
                .unwrap_or(clip.timeline_start);
            let asset_name = asset.map_or("<missing>", |asset| asset.name.as_str());
            let _ = writeln!(
                output,
                "  clip {} asset={} {:?} timeline={}..{} duration={} source={}..{} effects={} transition_in={}{}{}{}",
                clip.id,
                clip.asset,
                asset_name,
                frame_and_seconds(clip.timeline_start, document.fps),
                frame_and_seconds(end, document.fps),
                frame_and_seconds(duration, document.fps),
                source_frame_and_seconds(clip.source_range.start, asset.map(|asset| asset.fps)),
                source_frame_and_seconds(clip.source_range.end, asset.map(|asset| asset.fps)),
                render_effects(&clip.effects),
                render_transition(clip.transition_in.as_ref()),
                render_clip_audio(clip),
                render_clip_speed(document, clip),
                render_clip_blend(clip),
            );
        }
    }

    render_links_and_markers(&mut output, document);
    render_composite_shots(&mut output, document);

    if !document.media_pool.is_empty() {
        output.push_str("assets:\n");
    }
    for asset in &document.media_pool {
        let resolution = asset.resolution.map_or_else(
            || "audio-only".to_owned(),
            |(width, height)| format!("{width}x{height}"),
        );
        let _ = writeln!(
            output,
            "  asset {} {:?} kind={:?} duration={} fps={}/{} size={} path={:?}",
            asset.id,
            asset.name,
            asset.kind,
            frame_and_seconds(asset.duration, asset.fps),
            asset.fps.numerator(),
            asset.fps.denominator(),
            resolution,
            asset.path,
        );
    }
    render_catalog(&mut output, document);
    render_audio_mix(&mut output, document);
    if output.ends_with('\n') {
        output.pop();
    }
    output
}

fn caption_motion_name(effects: &[Effect]) -> &'static str {
    let has_opacity = effects.iter().any(|effect| effect.name == "opacity");
    for effect in effects.iter().filter(|effect| effect.name == "transform") {
        if effect.keyframes.contains_key("scale_percent") {
            return "pop";
        }
        if effect.keyframes.contains_key("y_percent") {
            return "slide_up";
        }
    }
    if has_opacity { "fade" } else { "none" }
}

/// Which layers of the open shot a copy may change. Names are the person's own
/// text, so they are quoted and escaped like every other name here.
fn render_template_fields(output: &mut String, document: &Document, fields: &TemplateFields) {
    let TemplateFields::Selected(fields) = fields else {
        output.push_str("template_fields=all\n");
        return;
    };
    let _ = writeln!(output, "template_fields={}", fields.len());
    for field in fields {
        let kind = match document.clip(field.clip).map(|clip| &clip.content) {
            Some(ClipContent::Title(_)) => "text",
            Some(ClipContent::Shape(_)) if field.outline => "outline color",
            Some(ClipContent::Solid(_) | ClipContent::Shape(_)) => "color",
            _ => "missing",
        };
        let _ = writeln!(
            output,
            "  field clip={} {kind} name={:?}",
            field.clip, field.name
        );
    }
}

/// One line per composite shot: what it is, how much is in it, and which clips
/// show it. Nothing at all in a project without shots.
fn render_composite_shots(output: &mut String, document: &Document) {
    let shots: BTreeMap<_, _> = document
        .timelines()
        .filter(|timeline| timeline.id != MAIN_TIMELINE)
        .map(|timeline| (timeline.id, timeline))
        .collect();
    if shots.is_empty() {
        return;
    }
    output.push_str("composite shots (open one with get_composite_shot):\n");
    for (id, shot) in shots {
        let mut shown_by = Vec::new();
        for timeline in document.timelines() {
            for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
                if clip.content.pictured_shot() == Some(id) {
                    shown_by.push(if timeline.id == MAIN_TIMELINE {
                        format!("clip {}", clip.id)
                    } else {
                        format!("clip {} in composite {}", clip.id, timeline.id)
                    });
                }
            }
        }
        let template = match document.composite_template_fields(id) {
            Some(TemplateFields::Selected(fields)) => {
                format!(" template_fields={}", fields.len())
            }
            _ => String::new(),
        };
        let _ = writeln!(
            output,
            "  composite {id} {:?} fps={}/{} size={}x{} duration={} tracks={} clips={} shown_by={}{template}",
            document.composite_name(id).unwrap_or_default(),
            shot.fps.numerator(),
            shot.fps.denominator(),
            shot.resolution.0,
            shot.resolution.1,
            frame_and_seconds(shot.duration, shot.fps),
            shot.tracks.len(),
            shot.tracks
                .iter()
                .map(|track| track.clips.len())
                .sum::<usize>(),
            if shown_by.is_empty() {
                "none".to_owned()
            } else {
                shown_by.join(", ")
            },
        );
    }
}

fn render_links_and_markers(output: &mut String, document: &Document) {
    let links = link_groups(document);
    if !links.is_empty() {
        output.push_str("links:\n");
        for (link, clips) in links {
            let clips = clips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(output, "  link {link} clips={clips}");
        }
    }
    let visible_markers = document
        .markers
        .iter()
        .filter(|marker| !is_internal_marker_label(&marker.label))
        .collect::<Vec<_>>();
    if !visible_markers.is_empty() {
        output.push_str("markers:\n");
        for marker in visible_markers {
            let _ = writeln!(
                output,
                "  marker {} at={} color={} label={:?}",
                marker.id,
                frame_and_seconds(marker.position, document.fps),
                marker.color_token,
                marker.label,
            );
        }
    }
}

fn is_internal_marker_label(label: &str) -> bool {
    label.starts_with("__kinewright_")
}

/// Render detailed state for one clip, wherever it is: a clip inside a
/// composite shot is reported on that shot's timeline, which is named first.
///
/// # Errors
///
/// Returns an error string when the clip or its referenced asset is missing.
#[allow(clippy::too_many_lines)]
pub fn render_clip_info(document: &Document, clip_id: ClipId) -> Result<String, String> {
    if let Some(shot) = document
        .timeline_of_clip(clip_id)
        .filter(|id| *id != document.timeline_id())
        && let Some(view) = document.opened_at(shot)
    {
        let name = view.composite_name(shot).unwrap_or("main timeline");
        return Ok(format!(
            "in composite={shot} {name:?}\n{}",
            render_clip_info(&view, clip_id)?
        ));
    }
    let (track, clip) = document
        .tracks
        .iter()
        .find_map(|track| {
            track
                .clips
                .iter()
                .find(|clip| clip.id == clip_id)
                .map(|clip| (track, clip))
        })
        .ok_or_else(|| format!("clip {clip_id} does not exist"))?;
    if let ClipContent::Title(title) = &clip.content {
        let duration = document
            .clip_duration(clip)
            .map_err(|error| error.to_string())?;
        let end = clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| "time calculation overflowed".to_owned())?;
        return Ok(format!(
            "clip {}\ntrack={} kind={:?}\ncontent=title\nlink={}\ntimeline={}..{} duration={}\ntitle={}\neffects={}\ntransition_in={}{}{}",
            clip.id,
            track.id,
            track.kind,
            clip.link
                .map_or_else(|| "none".to_owned(), |link| link.to_string()),
            frame_and_seconds(clip.timeline_start, document.fps),
            frame_and_seconds(end, document.fps),
            frame_and_seconds(duration, document.fps),
            render_title(title),
            render_effect_list(&clip.effects, MotionDetail::Full),
            render_transition(clip.transition_in.as_ref()),
            render_clip_blend(clip),
            render_clip_info_track_mix(document, track),
        ));
    }
    if let ClipContent::Composite(shot) = clip.content {
        let fps = document
            .composite_fps(shot)
            .ok_or_else(|| format!("composite shot {shot} does not exist"))?;
        let duration = document
            .clip_duration(clip)
            .map_err(|error| error.to_string())?;
        let end = clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| "time calculation overflowed".to_owned())?;
        return Ok(format!(
            "clip {}\ntrack={} kind={:?}\ncomposite={shot} {:?}\nlink={}\ntimeline={}..{} duration={}\nsource={}..{}\neffects={}\ntransition_in={}{}{}{}{}",
            clip.id,
            track.id,
            track.kind,
            document.composite_name(shot).unwrap_or("<missing>"),
            clip.link
                .map_or_else(|| "none".to_owned(), |link| link.to_string()),
            frame_and_seconds(clip.timeline_start, document.fps),
            frame_and_seconds(end, document.fps),
            frame_and_seconds(duration, document.fps),
            frame_and_seconds(clip.source_range.start, fps),
            frame_and_seconds(clip.source_range.end, fps),
            render_effect_list(&clip.effects, MotionDetail::Full),
            render_transition(clip.transition_in.as_ref()),
            render_clip_audio(clip),
            render_clip_speed(document, clip),
            render_clip_blend(clip),
            render_clip_info_track_mix(document, track),
        ));
    }
    if let Some(kind) = render_generated_kind(&clip.content) {
        let duration = document
            .clip_duration(clip)
            .map_err(|error| error.to_string())?;
        let end = clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| "time calculation overflowed".to_owned())?;
        return Ok(format!(
            "clip {}\ntrack={} kind={:?}\ncontent={kind}\nlink={}\ntimeline={}..{} duration={}\neffects={}\ntransition_in={}{}{}",
            clip.id,
            track.id,
            track.kind,
            clip.link
                .map_or_else(|| "none".to_owned(), |link| link.to_string()),
            frame_and_seconds(clip.timeline_start, document.fps),
            frame_and_seconds(end, document.fps),
            frame_and_seconds(duration, document.fps),
            render_effect_list(&clip.effects, MotionDetail::Full),
            render_transition(clip.transition_in.as_ref()),
            render_clip_blend(clip),
            render_clip_info_track_mix(document, track),
        ));
    }
    if let ClipContent::Freeze(freeze) = &clip.content {
        let asset = document
            .asset(clip.asset)
            .ok_or_else(|| format!("asset {} does not exist", clip.asset))?;
        let duration = document
            .clip_duration(clip)
            .map_err(|error| error.to_string())?;
        let end = clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| "time calculation overflowed".to_owned())?;
        return Ok(format!(
            "clip {}\ntrack={} kind={:?}\ncontent=freeze\nasset={} {:?}\nlink={}\ntimeline={}..{} duration={}\nsource_frame={}\neffects={}\ntransition_in={}{}{}",
            clip.id,
            track.id,
            track.kind,
            asset.id,
            asset.name,
            clip.link
                .map_or_else(|| "none".to_owned(), |link| link.to_string()),
            frame_and_seconds(clip.timeline_start, document.fps),
            frame_and_seconds(end, document.fps),
            frame_and_seconds(duration, document.fps),
            frame_and_seconds(freeze.source_frame, asset.fps),
            render_effect_list(&clip.effects, MotionDetail::Full),
            render_transition(clip.transition_in.as_ref()),
            render_clip_blend(clip),
            render_clip_info_track_mix(document, track),
        ));
    }
    let asset = document
        .asset(clip.asset)
        .ok_or_else(|| format!("asset {} does not exist", clip.asset))?;
    let duration = document
        .clip_duration(clip)
        .map_err(|error| error.to_string())?;
    let end = clip
        .timeline_start
        .checked_add(duration)
        .ok_or_else(|| "time calculation overflowed".to_owned())?;
    Ok(format!(
        "clip {}\ntrack={} kind={:?}\nasset={} {:?}\nlink={}\ntimeline={}..{} duration={}\nsource={}..{} duration={}\neffects={}\ntransition_in={}{}{}{}",
        clip.id,
        track.id,
        track.kind,
        asset.id,
        asset.name,
        clip.link
            .map_or_else(|| "none".to_owned(), |link| link.to_string()),
        frame_and_seconds(clip.timeline_start, document.fps),
        frame_and_seconds(end, document.fps),
        frame_and_seconds(duration, document.fps),
        frame_and_seconds(clip.source_range.start, asset.fps),
        frame_and_seconds(clip.source_range.end, asset.fps),
        frame_and_seconds(
            clip.source_range
                .end
                .checked_sub(clip.source_range.start)
                .unwrap_or(TimeCode::ZERO),
            asset.fps,
        ),
        render_effect_list(&clip.effects, MotionDetail::Full),
        render_transition(clip.transition_in.as_ref()),
        render_clip_speed(document, clip),
        render_clip_blend(clip),
        render_clip_info_track_mix(document, track),
    ))
}

fn render_title(title: &Title) -> String {
    let alignment = match title.alignment {
        kinewright_core::TitleAlignment::Center => String::new(),
        other => format!(" alignment={}", other.as_str()),
    };
    let words = match title.words_revealed {
        kinewright_core::TITLE_MAX_WORDS => String::new(),
        count => format!(" words_revealed={count}"),
    };
    format!(
        "text={:?} font_size_token={} color_token={} position={}{alignment} scrim={} fade_in_frames={} fade_out_frames={}{words}{}{}",
        title.text,
        title.font_size_token,
        title.color_token,
        title.position.as_str(),
        title.background_scrim,
        title.fade_in_frames,
        title.fade_out_frames,
        render_named_curve(
            " words_revealed_curve=",
            title.words_revealed_curve.as_deref()
        ),
        render_lettering(title),
    )
}

/// Letter spacing and moves in the names that `set_title_param` and
/// `set_title_animation` take. A plain title prints nothing.
fn render_lettering(title: &Title) -> String {
    let Some(lettering) = title.lettering.as_deref() else {
        return String::new();
    };
    let mut out = String::new();
    if lettering.spacing != 0 {
        let _ = write!(out, " letter_spacing={}", lettering.spacing);
    }
    out.push_str(&render_named_curve(
        " letter_spacing_curve=",
        lettering.spacing_curve.as_ref(),
    ));
    for (name, text_move) in [("entrance", &lettering.entrance), ("exit", &lettering.exit)] {
        if let Some(text_move) = text_move {
            // The same JSON the operation takes, so it can be sent back.
            let json = serde_json::to_string(text_move).unwrap_or_default();
            let _ = write!(out, " {name}={json}");
        }
    }
    // Either count can matter to a move at the other end, so neither is left
    // out with its own move.
    for (name, hidden) in [
        ("before", lettering.hidden_before.0),
        ("after", lettering.hidden_after.0),
    ] {
        if hidden > 0 {
            let _ = write!(out, " frames_cut_{name}={hidden}");
        }
    }
    out
}

/// AU4 §4.1 rule 78: the envelope joins the existing audio suffix, and its
/// presence alone is enough to print the whole suffix. A curve-free clip
/// renders exactly the bytes it did before AU4.
fn render_clip_audio(clip: &kinewright_core::Clip) -> String {
    if clip.audio_gain_tenth_db == 0
        && clip.audio_fade_in_frames == TimeCode::ZERO
        && clip.audio_fade_out_frames == TimeCode::ZERO
        && clip.audio_gain_curve.is_none()
    {
        String::new()
    } else {
        format!(
            " audio=gain:{},fade_in:{}f,fade_out:{}f{}",
            clip.audio_gain_tenth_db,
            clip.audio_fade_in_frames.0,
            clip.audio_fade_out_frames.0,
            render_named_curve(",envelope:", clip.audio_gain_curve.as_deref()),
        )
    }
}

/// AU4 §4.1: the two `mix=` keys, in the same order as
/// [`TRACK_AUTOMATION_PARAMETERS`], which is what rule 81's pin uses to keep
/// the wire tokens and the rendered keys from drifting apart.
const TRACK_AUTOMATION_RENDER_KEYS: [&str; TRACK_AUTOMATION_PARAMETERS.len()] =
    ["gain_curve", "pan_curve"];

/// AU4 §4.1 rule 81: the one mapping from a `set_track_automation` parameter
/// token to the key `get_timeline_state` spells it with.
///
/// Private until Part B needs it; every caller is in this file.
#[must_use]
fn track_automation_render_key(parameter: &str) -> Option<&'static str> {
    TRACK_AUTOMATION_PARAMETERS
        .iter()
        .position(|token| *token == parameter)
        .map(|index| TRACK_AUTOMATION_RENDER_KEYS[index])
}

/// AU4 §4.1: `{prefix}[at:value:Interp,…]` when the curve exists, and nothing
/// at all when it does not. Every AU4 render field is default-omitted through
/// this one helper, so no golden moves until a curve does.
fn render_named_curve(prefix: &str, curve: Option<&AutomationCurve>) -> String {
    curve.map_or_else(String::new, |curve| {
        format!("{prefix}{}", render_curve(curve))
    })
}

/// AU4 §4.1: `render_effects`' own keyframe spelling, hoisted so the clip,
/// track, bus and master renderings cannot drift from it.
fn render_curve(curve: &AutomationCurve) -> String {
    let mut rendered = String::from("[");
    for (index, keyframe) in curve.keyframes.iter().enumerate() {
        if index != 0 {
            rendered.push(',');
        }
        let _ = write!(
            rendered,
            "{}:{}:{:?}",
            keyframe.at.0, keyframe.value, keyframe.interpolation
        );
    }
    rendered.push(']');
    rendered
}

/// The one spelling of a track kind in every agent rendering. Shared with
/// `get_audio_levels` so the two tools cannot drift (AU1 §6.2).
pub(crate) const fn track_kind_name(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
    }
}

/// AU1 §6.2: the four mix fields, or `None` for a neutral track so every
/// pre-AU1 rendering is byte-identical. The single source of the literal that
/// both the timeline track line and the `render_clip_info` line embed.
fn track_mix_fields(document: &Document, track: &kinewright_core::Track) -> Option<String> {
    let mix = document.track_mix(track.id);
    (!mix.is_neutral()).then(|| {
        let curve_field = |parameter: &str, curve: Option<&AutomationCurve>| {
            let key = track_automation_render_key(parameter)
                .expect("every call site passes a TRACK_AUTOMATION_PARAMETERS token (rule 81)");
            render_named_curve(&format!(",{key}:"), curve)
        };
        format!(
            "gain:{},pan:{},mute:{},solo:{}{}{}",
            mix.gain_tenth_db,
            mix.pan_percent,
            mix.mute,
            mix.solo,
            curve_field(TRACK_AUTOMATION_PARAMETERS[0], mix.gain_curve.as_ref()),
            curve_field(TRACK_AUTOMATION_PARAMETERS[1], mix.pan_curve.as_ref()),
        )
    })
}

/// The track-line suffix. Shaped like [`render_clip_audio`].
fn render_track_mix(document: &Document, track: &kinewright_core::Track) -> String {
    track_mix_fields(document, track).map_or_else(String::new, |fields| format!(" mix={fields}"))
}

/// The [`render_clip_info`] form of [`render_track_mix`]: a whole final line,
/// absent when the owning track is neutral.
fn render_clip_info_track_mix(document: &Document, track: &kinewright_core::Track) -> String {
    track_mix_fields(document, track)
        .map_or_else(String::new, |fields| format!("\ntrack_mix={fields}"))
}

fn render_clip_speed(document: &Document, clip: &kinewright_core::Clip) -> String {
    let own_sound = if clip.picture_only {
        " picture_only"
    } else {
        ""
    };
    if clip.time_remap.is_some() {
        format!(
            "{own_sound}{}",
            crate::server::describe_speed(document, clip)
        )
    } else if clip.speed_percent == 100 {
        own_sound.to_owned()
    } else {
        format!("{own_sound} speed={}% (audio muted)", clip.speed_percent)
    }
}

/// MO2 R1: a non-`Normal` blend joins the clip line; `Normal` renders the
/// pre-MO2 bytes. MO5: a track matte follows it the same way.
fn render_clip_blend(clip: &kinewright_core::Clip) -> String {
    let matte = render_clip_matte(clip) + &render_clip_parent(clip);
    if clip.blend_mode.is_normal() {
        matte
    } else {
        format!(" blend={:?}", clip.blend_mode).to_lowercase() + &matte
    }
}

fn render_clip_matte(clip: &kinewright_core::Clip) -> String {
    clip.track_matte.map_or_else(String::new, |matte| {
        let channel = match matte.channel {
            MatteChannel::Alpha => "alpha",
            MatteChannel::Luma => "luma",
        };
        let invert = if matte.invert { ",inverted" } else { "" };
        format!(" matte=track:{},{channel}{invert}", matte.track)
    })
}

/// What the clip follows, and whether a fixed offset places it there.
fn render_clip_parent(clip: &kinewright_core::Clip) -> String {
    clip.parent.as_deref().map_or_else(String::new, |link| {
        let parent = (link.clip).map_or_else(|| "none".to_owned(), |clip| format!("clip:{clip}"));
        let offset = if link.offset == kinewright_core::ParentOffset::NONE {
            ""
        } else {
            ",offset"
        };
        format!(" parent={parent}{offset}")
    })
}

/// MO2 R2/R3: the generated kinds' label, `None` for the other kinds.
fn render_generated_kind(content: &ClipContent) -> Option<String> {
    match content {
        ClipContent::Adjustment => Some("adjustment".to_owned()),
        ClipContent::Solid(color) => Some(format!(
            "solid=#{:02x}{:02x}{:02x}",
            color.r, color.g, color.b
        )),
        ClipContent::Shape(shape) => Some(render_shape(*shape)),
        ClipContent::Model(model) => Some(render_model(model)),
        ClipContent::Particles(preset) => {
            Some(format!("particles={}", preset.label().to_ascii_lowercase()))
        }
        ClipContent::SampleAudio(audio) => Some(format!(
            "audio_at={} source_samples={}..{} rate=48000",
            audio.at, audio.source.start, audio.source.end
        )),
        ClipContent::Media
        | ClipContent::Title(_)
        | ClipContent::Freeze(_)
        | ClipContent::Composite(_) => None,
    }
}

/// The number of surfaces or cameras found in a model, if it was read for them.
fn catalog_size(keys: Option<&[String]>) -> String {
    keys.map_or_else(|| "not_inspected".to_owned(), |keys| keys.len().to_string())
}

/// A model with its screen, then its camera as `set_model_camera` takes it.
fn render_model(model: &kinewright_core::ModelClip) -> String {
    let mut shown = format!("model={}", model.asset());
    if let Some(screen) = model.screen() {
        let _ = write!(
            shown,
            " screen=composite:{} part={:?}",
            screen.shot, screen.part
        );
    }
    if let Some(camera) = model.camera() {
        let _ = write!(shown, " camera={}", serde_json::json!(camera));
    }
    shown
}

/// A shape's kind. Its look is on the line of its `shape` effect.
fn render_shape(shape: ShapeKind) -> String {
    match shape {
        ShapeKind::Rectangle => "shape=rectangle".to_owned(),
        ShapeKind::Ellipse => "shape=ellipse".to_owned(),
        ShapeKind::Line { start, end } => format!("shape=line:{start:?},{end:?}").to_lowercase(),
        ShapeKind::Polygon { sides } => format!("shape=polygon:{sides}"),
    }
}

fn link_groups(document: &Document) -> BTreeMap<LinkId, Vec<ClipId>> {
    let mut groups = BTreeMap::<LinkId, Vec<ClipId>>::new();
    for clip in document.tracks.iter().flat_map(|track| &track.clips) {
        if let Some(link) = clip.link {
            groups.entry(link).or_default().push(clip.id);
        }
    }
    groups
}

#[must_use]
pub fn render_asset_transcript(asset: AssetId, status: &TranscriptStatus) -> String {
    match status {
        TranscriptStatus::NotRequested => {
            format!("asset {asset} transcript status=not-requested")
        }
        TranscriptStatus::Queued => format!("asset {asset} transcript status=queued"),
        TranscriptStatus::Hashing => format!("asset {asset} transcript status=hashing"),
        TranscriptStatus::AwaitingModel {
            model_name,
            download_bytes,
            ..
        } => format!(
            "asset {asset} transcript status=awaiting-model model={model_name:?} bytes={download_bytes}; ask the person to approve the download in Kinewright's Settings, because requesting again cannot start it"
        ),
        TranscriptStatus::DownloadingModel {
            model_name,
            downloaded_bytes,
            total_bytes,
        } => total_bytes.map_or_else(
            || {
                format!(
                    "asset {asset} transcript status=downloading-model model={model_name:?} bytes={downloaded_bytes}"
                )
            },
            |total| {
                format!(
                    "asset {asset} transcript status=downloading-model model={model_name:?} bytes={downloaded_bytes}/{total}"
                )
            },
        ),
        TranscriptStatus::Transcribing { progress_percent } => {
            format!("asset {asset} transcript status=transcribing progress={progress_percent}%")
        }
        TranscriptStatus::NoSpeech => format!("asset {asset} transcript: no speech found"),
        TranscriptStatus::Cancelled => format!("asset {asset} transcript status=cancelled"),
        TranscriptStatus::Failed(error) => {
            format!("asset {asset} transcript status=failed error={error:?}")
        }
        TranscriptStatus::Ready(transcript) => {
            let mut output = transcript_header(asset, transcript);
            for word in &transcript.words {
                write_transcript_word(&mut output, word, transcript.source_fps);
            }
            output.pop();
            output
        }
    }
}

fn transcript_header(asset: AssetId, transcript: &AssetTranscript) -> String {
    format!(
        "asset {asset} transcript fps={}/{} words={} word_timing=approximate_transcript_intervals (ends are not measured speech boundaries)\n",
        transcript.source_fps.numerator(),
        transcript.source_fps.denominator(),
        transcript.words.len()
    )
}

fn write_transcript_word(
    output: &mut String,
    word: &kinewright_core::TranscriptWord,
    fps: Rational,
) {
    let _ = writeln!(
        output,
        "{}..{}{} {:?}",
        frame_and_seconds(word.source_start, fps),
        frame_and_seconds(word.source_end, fps),
        render_speaker(word.speaker.as_deref()),
        word.text
    );
}

#[derive(
    Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema,
)]
pub(crate) struct TranscriptCursor {
    /// Asset whose next word could not fit.
    asset_id: AssetId,
    /// Zero-based index in that asset's full transcript.
    word_offset: usize,
    /// Snapshot of the requested assets, ready words and source range.
    snapshot: String,
}

pub(crate) const TRANSCRIPT_WORD_BYTES: usize = 24 * 1024;

pub(crate) fn render_transcript_page(
    statuses: &[(AssetId, TranscriptStatus)],
    range: Option<&Range<TimeCode>>,
    cursor: Option<TranscriptCursor>,
) -> Result<(String, Option<TranscriptCursor>), &'static str> {
    let (start_asset, start_word, mut snapshot) = if let Some(cursor) = cursor {
        if cursor.snapshot != transcript_snapshot(statuses, range) {
            return Err("Transcript results changed. Please restart without a cursor.");
        }
        let Some(index) = statuses.iter().position(|(asset, status)| {
            *asset == cursor.asset_id
                && matches!(status, TranscriptStatus::Ready(t) if cursor.word_offset < t.words.len())
        }) else {
            return Err("Transcript cursor does not identify a ready word in these assets");
        };
        (index, cursor.word_offset, Some(cursor.snapshot))
    } else {
        (0, 0, None)
    };
    let mut output = String::new();
    let mut line = String::new();
    let mut remaining = TRANSCRIPT_WORD_BYTES;
    let mut next = None;
    for (index, (asset, status)) in statuses.iter().enumerate() {
        let TranscriptStatus::Ready(transcript) = status else {
            let status = render_asset_transcript(*asset, status);
            output.push_str(&status[..status.floor_char_boundary(256)]);
            if status.len() > 256 {
                output.push('…');
            }
            output.push('\n');
            continue;
        };
        output.push_str(&transcript_header(*asset, transcript));
        if index < start_asset || next.is_some() {
            continue;
        }
        let offset = if index == start_asset { start_word } else { 0 };
        for (word_offset, word) in transcript.words.iter().enumerate().skip(offset) {
            if range.is_some_and(|r| word.source_start >= r.end || word.source_end <= r.start) {
                continue;
            }
            line.clear();
            write_transcript_word(&mut line, word, transcript.source_fps);
            // A page can carry one oversized first line so even a single
            // unusually long word cannot prevent the cursor from advancing.
            if line.len() > remaining && remaining < TRANSCRIPT_WORD_BYTES {
                next = Some(TranscriptCursor {
                    asset_id: *asset,
                    word_offset,
                    snapshot: snapshot
                        .take()
                        .unwrap_or_else(|| transcript_snapshot(statuses, range)),
                });
                break;
            }
            output.push_str(&line);
            remaining = remaining.saturating_sub(line.len());
        }
    }
    if let Some(next) = &next {
        let _ = writeln!(
            output,
            "Continue with cursor={{\"asset_id\":{},\"word_offset\":{},\"snapshot\":\"{}\"}} and the same assets and range.",
            next.asset_id.0, next.word_offset, next.snapshot
        );
    }
    output.pop();
    Ok((output, next))
}

pub(crate) fn transcript_snapshot(
    statuses: &[(AssetId, TranscriptStatus)],
    range: Option<&Range<TimeCode>>,
) -> String {
    let mut snapshot = DefaultHasher::new();
    range.hash(&mut snapshot);
    statuses.len().hash(&mut snapshot);
    for (asset, status) in statuses {
        asset.hash(&mut snapshot);
        let TranscriptStatus::Ready(transcript) = status else {
            false.hash(&mut snapshot);
            continue;
        };
        true.hash(&mut snapshot);
        transcript.content_sha256.hash(&mut snapshot);
        transcript.source_fps.hash(&mut snapshot);
        transcript.words.len().hash(&mut snapshot);
        for word in &transcript.words {
            (
                &word.text,
                word.source_start,
                word.source_end,
                &word.speaker,
            )
                .hash(&mut snapshot);
        }
    }
    format!("{:016x}", snapshot.finish())
}

fn render_catalog(output: &mut String, document: &Document) {
    if !document.catalog.bins.is_empty() {
        output.push_str("bins:\n");
        for bin in &document.catalog.bins {
            let assets = bin
                .assets
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let parent = bin
                .parent
                .map_or_else(|| "root".to_owned(), |parent| parent.to_string());
            let _ = writeln!(
                output,
                "  bin {} {:?} parent={} assets={}",
                bin.id, bin.name, parent, assets
            );
        }
    }
    if !document.catalog.string_outs.is_empty() {
        output.push_str("string_outs:\n");
        for string_out in &document.catalog.string_outs {
            let _ = writeln!(
                output,
                "  string_out {} {:?} selects={}",
                string_out.id,
                string_out.name,
                string_out.selects.len()
            );
            for select in &string_out.selects {
                let _ = writeln!(
                    output,
                    "    asset={} source={}..{} label={:?}",
                    select.asset, select.source.start, select.source.end, select.label
                );
            }
        }
    }
    if !document.catalog.sync_groups.is_empty() {
        output.push_str("sync_groups:\n");
        for group in &document.catalog.sync_groups {
            let _ = writeln!(
                output,
                "  sync_group {} {:?} members={}",
                group.id,
                group.name,
                group.members.len()
            );
            for member in &group.members {
                let _ = writeln!(
                    output,
                    "    asset={} offset={} angle={:?}",
                    member.asset, member.offset, member.angle_name
                );
            }
        }
    }
}

/// AU2 §6.3: the pan law, the buses, and the master chain, each rendered only
/// when it is not the default. A document with no buses, a neutral master and
/// the balance law renders nothing at all, so every pre-AU2 compact state is
/// byte-identical.
fn render_audio_mix(output: &mut String, document: &Document) {
    let mix = &document.audio_mix;
    if mix.buses.is_empty() && mix.master.is_neutral() && mix.pan_law.is_balance() {
        return;
    }
    if !mix.pan_law.is_balance() {
        let _ = writeln!(output, "audio_pan_law={}", pan_law_name(mix.pan_law));
    }
    if !mix.buses.is_empty() {
        output.push_str("audio_buses:\n");
    }
    for bus in &mix.buses {
        let tracks = bus
            .tracks
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let sidechain = bus
            .ducking_sidechain_tracks
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(
            output,
            "  audio_bus {} {:?} tracks={}{}{} sidechain={} effects={}",
            bus.id,
            bus.name,
            tracks,
            render_audio_gain(bus.gain_tenth_db),
            render_named_curve(" gain_curve=", bus.gain_curve.as_ref()),
            if sidechain.is_empty() {
                "none"
            } else {
                &sidechain
            },
            render_effects(&bus.effects),
        );
    }
    if !mix.master.is_neutral() {
        let _ = writeln!(
            output,
            "audio_master gain={}{} effects={}",
            mix.master.gain_tenth_db,
            render_named_curve(" gain_curve=", mix.master.gain_curve.as_ref()),
            render_effects(&mix.master.effects),
        );
    }
}

/// AU2 §6.3: ` gain={tenth_db}`, or nothing at all at unity.
fn render_audio_gain(gain_tenth_db: i32) -> String {
    if gain_tenth_db == 0 {
        String::new()
    } else {
        format!(" gain={gain_tenth_db}")
    }
}

/// The one spelling of a pan law in the compact state, matching the serde
/// `snake_case` name the `set_pan_law` tool takes (AU2 §5.3).
const fn pan_law_name(law: PanLaw) -> &'static str {
    match law {
        PanLaw::Balance => "balance",
        PanLaw::ConstantPower => "constant_power",
    }
}

fn render_speaker(speaker: Option<&str>) -> String {
    speaker.map_or_else(String::new, |speaker| format!(" speaker={speaker:?}"))
}

#[must_use]
pub fn render_asset_silences(
    asset: AssetId,
    status: &SilenceStatus,
    minimum_duration: TimeCode,
    transcript: Option<&AssetTranscript>,
) -> String {
    match status {
        SilenceStatus::NotRequested => format!("asset {asset} silences status=not-requested"),
        SilenceStatus::Queued => format!("asset {asset} silences status=queued"),
        SilenceStatus::Hashing => format!("asset {asset} silences status=hashing"),
        SilenceStatus::Analyzing => format!("asset {asset} silences status=analyzing"),
        SilenceStatus::NoAudio => format!("asset {asset} silences: no audio stream"),
        SilenceStatus::Cancelled => format!("asset {asset} silences status=cancelled"),
        SilenceStatus::Failed(error) => {
            format!("asset {asset} silences status=failed error={error:?}")
        }
        SilenceStatus::Ready(silences) => {
            let spans = silences
                .spans
                .iter()
                .filter(|span| {
                    span.source_end.0.saturating_sub(span.source_start.0) >= minimum_duration.0
                })
                .flat_map(|span| {
                    shrink_silence_span_for_cutting_with_transcript(
                        *span,
                        silences.source_fps,
                        transcript.map(|transcript| transcript.words.as_slice()),
                    )
                })
                .collect::<Vec<_>>();
            let mut output = format!(
                "asset {asset} silences fps={}/{} threshold={:.2}dBFS min_duration={} spans={}\n",
                silences.source_fps.numerator(),
                silences.source_fps.denominator(),
                f64::from(silences.threshold_dbfs_hundredths) / 100.0,
                frame_and_seconds(minimum_duration, silences.source_fps),
                spans.len()
            );
            for span in spans {
                let duration = TimeCode(span.source_end.0.saturating_sub(span.source_start.0));
                let _ = writeln!(
                    output,
                    "{}..{} duration={}",
                    frame_and_seconds(span.source_start, silences.source_fps),
                    frame_and_seconds(span.source_end, silences.source_fps),
                    frame_and_seconds(duration, silences.source_fps),
                );
            }
            output.pop();
            output
        }
    }
}

#[must_use]
pub fn render_timeline_silences(
    document: &Document,
    range: std::ops::Range<TimeCode>,
    spans: &[TimelineSilenceSpan],
    transcripts: &BTreeMap<AssetId, Arc<AssetTranscript>>,
    minimum_source_frames: TimeCode,
) -> String {
    let spans = reported_timeline_silences(document, spans, transcripts, minimum_source_frames)
        .into_iter()
        .filter(|span| span.project_end > range.start && span.project_start < range.end)
        .collect::<Vec<_>>();
    let mut output = format!(
        "timeline silences range={}..{} min_duration={} spans={}\n",
        frame_and_seconds(range.start, document.fps),
        frame_and_seconds(range.end, document.fps),
        minimum_source_frames.0,
        spans.len()
    );
    for span in &spans {
        let source_fps = document
            .asset(span.asset)
            .map_or(document.fps, |asset| asset.fps);
        let _ = writeln!(
            output,
            "clip={} asset={} project={}..{} source={}..{}",
            span.clip,
            span.asset,
            frame_and_seconds(span.project_start, document.fps),
            frame_and_seconds(span.project_end, document.fps),
            frame_and_seconds(span.source_start, source_fps),
            frame_and_seconds(span.source_end, source_fps),
        );
    }
    output.pop();
    output
}

#[must_use]
pub fn cuttable_timeline_silences(
    document: &Document,
    spans: &[TimelineSilenceSpan],
    transcripts: &BTreeMap<AssetId, Arc<AssetTranscript>>,
    minimum_source_frames: TimeCode,
) -> Vec<TimelineSilenceSpan> {
    // A covering frame can contain samples from both sides of an exact cut.
    reported_timeline_silences(document, spans, transcripts, minimum_source_frames)
        .into_iter()
        .filter(|span| {
            document
                .clip(span.clip)
                .is_some_and(|clip| clip.sample_audio().is_none())
        })
        .collect()
}

fn reported_timeline_silences(
    document: &Document,
    spans: &[TimelineSilenceSpan],
    transcripts: &BTreeMap<AssetId, Arc<AssetTranscript>>,
    minimum_source_frames: TimeCode,
) -> Vec<TimelineSilenceSpan> {
    let minimum = minimum_source_frames.0.max(1);
    let mut cuttable = spans
        .iter()
        .flat_map(|span| {
            clamped_timeline_silences(
                document,
                *span,
                transcripts.get(&span.asset).map(Arc::as_ref),
            )
        })
        .filter(|span| span.source_end.0.saturating_sub(span.source_start.0) >= minimum)
        .collect::<Vec<_>>();
    cuttable.sort_by_key(|span| (span.project_start, span.track, span.clip, span.source_start));
    cuttable
}

fn clamped_timeline_silences(
    document: &Document,
    span: TimelineSilenceSpan,
    transcript: Option<&AssetTranscript>,
) -> Vec<TimelineSilenceSpan> {
    let Some(asset) = document.asset(span.asset) else {
        return Vec::new();
    };
    let Some(clip) = document.clip(span.clip) else {
        return Vec::new();
    };
    let samples = if clip.sample_audio().is_some() {
        if clip.asset != span.asset
            || !clip.enabled
            || !document.track_audible(span.track)
            || transcript.is_some_and(|t| t.asset != span.asset || t.source_fps != asset.fps)
        {
            return Vec::new();
        }
        let Ok(samples) = document.timeline().audio_samples(clip) else {
            return Vec::new();
        };
        Some(samples)
    } else {
        None
    };
    shrink_silence_span_for_cutting_with_transcript(
        SilenceSpan {
            source_start: span.source_start,
            source_end: span.source_end,
        },
        asset.fps,
        transcript.map(|transcript| transcript.words.as_slice()),
    )
    .into_iter()
    .filter_map(|clamped| {
        if let Some(samples) = samples {
            use kinewright_core::{AUDIO_EDIT_RATE, frame_to_samples, frames_covering_samples};
            let start = frame_to_samples(clamped.source_start, AUDIO_EDIT_RATE, asset.fps)
                .max(samples.source_start);
            let end = frame_to_samples(clamped.source_end, AUDIO_EDIT_RATE, asset.fps)
                .min(samples.source_end);
            if start >= end {
                return None;
            }
            let at = |sample| samples.project_start + (sample - samples.source_start);
            let project =
                frames_covering_samples(&(at(start)..at(end)), AUDIO_EDIT_RATE, document.fps);
            return Some(TimelineSilenceSpan {
                source_start: clamped.source_start,
                source_end: clamped.source_end,
                project_start: project.start,
                project_end: project.end,
                ..span
            });
        }
        let start_offset = clamped.source_start.checked_sub(clip.source_range.start)?;
        let end_offset = clamped.source_end.checked_sub(clip.source_range.start)?;
        let project_start = clip.timeline_start.checked_add(
            map_frames_with_rounding(start_offset, asset.fps, document.fps, FrameRounding::Floor)
                .ok()?,
        )?;
        let project_end = clip.timeline_start.checked_add(
            map_frames_with_rounding(end_offset, asset.fps, document.fps, FrameRounding::Ceil)
                .ok()?,
        )?;
        (project_end > project_start).then_some(TimelineSilenceSpan {
            source_start: clamped.source_start,
            source_end: clamped.source_end,
            project_start,
            project_end,
            ..span
        })
    })
    .collect()
}

#[must_use]
pub fn render_asset_scene_changes(
    asset: AssetId,
    status: &SceneStatus,
    minimum_confidence_basis_points: u16,
) -> String {
    match status {
        SceneStatus::NotRequested => format!("asset {asset} scene changes status=not-requested"),
        SceneStatus::Queued => format!("asset {asset} scene changes status=queued"),
        SceneStatus::Hashing => format!("asset {asset} scene changes status=hashing"),
        SceneStatus::Analyzing => format!("asset {asset} scene changes status=analyzing"),
        SceneStatus::NoVideo => format!("asset {asset} scene changes: no video stream"),
        SceneStatus::Cancelled => format!("asset {asset} scene changes status=cancelled"),
        SceneStatus::Failed(error) => {
            format!("asset {asset} scene changes status=failed error={error:?}")
        }
        SceneStatus::Ready(scenes) => {
            let changes = scenes
                .changes
                .iter()
                .filter(|change| change.confidence_basis_points >= minimum_confidence_basis_points)
                .collect::<Vec<_>>();
            let mut output = format!(
                "asset {asset} scene changes fps={}/{} min_confidence={:.2}% boundaries={}\n",
                scenes.source_fps.numerator(),
                scenes.source_fps.denominator(),
                f64::from(minimum_confidence_basis_points) / 100.0,
                changes.len()
            );
            for change in changes {
                let _ = writeln!(
                    output,
                    "{} confidence={:.2}%",
                    frame_and_seconds(change.source_frame, scenes.source_fps),
                    f64::from(change.confidence_basis_points) / 100.0,
                );
            }
            output.pop();
            output
        }
    }
}

#[must_use]
pub fn render_timeline_scene_changes(
    document: &Document,
    range: std::ops::Range<TimeCode>,
    changes: &[TimelineSceneChange],
) -> String {
    let mut output = format!(
        "timeline scene changes range={}..{} boundaries={}\n",
        frame_and_seconds(range.start, document.fps),
        frame_and_seconds(range.end, document.fps),
        changes.len()
    );
    for change in changes {
        let source_fps = document
            .asset(change.asset)
            .map_or(document.fps, |asset| asset.fps);
        let _ = writeln!(
            output,
            "clip={} asset={} project={} source={} confidence={:.2}%",
            change.clip,
            change.asset,
            frame_and_seconds(change.project_frame, document.fps),
            frame_and_seconds(change.source_frame, source_fps),
            f64::from(change.confidence_basis_points) / 100.0,
        );
    }
    output.pop();
    output
}

/// The one descriptor that carries AU5 §2.1's 31 profile rows, named here as
/// `schema.rs` names it for the same reason: the compact special case stays
/// greppable from the module that implements it.
const DENOISE_EFFECT_NAME: &str = "audio_denoise";

/// Whether one parameter name is a row [`render_noise_profile`] will collect.
///
/// Core's [`is_noise_profile_parameter`] is the predicate AU5 §2.1 rule 7
/// names as the single definition every reader outside `effect.rs` uses, and
/// it matches an **unbounded** index; the block below collects exactly the 31
/// names in [`NOISE_PROFILE_PARAMETER_NAMES`]. Requiring both makes the
/// dropped set and the collected set the same set by construction, so a
/// `profile_band99_tenth_db` — unreachable today, because core's
/// `denoise_parameters()` builds the descriptor from that same table and the
/// domain check refuses anything else — would render as an ordinary row
/// rather than be dropped by one and missed by the other.
fn is_rendered_profile_band(name: &str) -> bool {
    is_noise_profile_parameter(name) && NOISE_PROFILE_PARAMETER_NAMES.contains(&name)
}

#[derive(Clone, Copy)]
enum MotionDetail {
    Summary,
    Full,
}

fn render_effects(effects: &[Effect]) -> String {
    render_effect_list(effects, MotionDetail::Summary)
}

fn render_effect_list(effects: &[Effect], detail: MotionDetail) -> String {
    if effects.is_empty() {
        return "none".to_owned();
    }
    let mut rendered = String::from("[");
    for (index, effect) in effects.iter().enumerate() {
        if index != 0 {
            rendered.push_str(", ");
        }
        let _ = write!(rendered, "{}:{}(", effect.id, effect.name);
        let hatched = effect.name == DENOISE_EFFECT_NAME;
        let mut parameter_index = 0usize;
        for (name, value) in &effect.parameters {
            if hatched && is_rendered_profile_band(name) {
                continue;
            }
            if parameter_index != 0 {
                rendered.push(',');
            }
            parameter_index += 1;
            let _ = write!(rendered, "{name}={}", render_param(value));
        }
        if let Some(profile) = render_noise_profile(effect) {
            if parameter_index != 0 {
                rendered.push(',');
            }
            rendered.push_str(&profile);
        }
        let enabled = effect
            .enabled_curve
            .iter()
            .filter(|curve| curve.motion.is_some());
        let channels = effect
            .keyframes
            .iter()
            .map(|(name, curve)| (name.as_str(), curve))
            .chain(enabled.map(|curve| ("enabled", curve)));
        for (index, (name, curve)) in channels.enumerate() {
            rendered.push_str(if index == 0 { "; keyframes=" } else { "|" });
            rendered.push_str(name);
            if curve.motion.is_none() {
                rendered.push_str(&render_curve(curve));
            } else if matches!(detail, MotionDetail::Full) {
                rendered.push('=');
                rendered.push_str(
                    &serde_json::to_string(curve)
                        .expect("motion curves have a fixed JSON representation"),
                );
            } else {
                rendered.push_str(&render_curve(curve));
                rendered.push_str(" (auto-fit)");
            }
        }
        rendered.push(')');
    }
    rendered.push(']');
    rendered
}

/// AU5 §4.2 rule 79: `audio_denoise`'s 31 learned bands as one
/// `noise_profile=[…]` block, low band to high, or `None` when there is
/// nothing to say.
///
/// **Omitted entirely when every band is at the neutral or absent**, so an
/// unlearned node — which is every node the app inserts, because
/// `insert_audio_effect` skips the profile rows — renders exactly the bytes it
/// did before AU5 and no pre-AU5 golden moves.
///
/// It is its own arm rather than a `render_param` call on a joined string
/// because `render_param` renders `ParamValue::Text` through `{value:?}`, i.e.
/// quoted: the block would arrive at the reader wrapped in escapes. The values
/// inside it still go through `render_param`, which renders an integer bare,
/// so a band that somehow holds a non-integer is still published rather than
/// silently dropped by the loop above.
///
/// An absent band inside a learned profile renders as
/// [`PROFILE_BAND_NEUTRAL_TENTH_DB`] — a value the document does not hold —
/// which is safe only because AU5 §2.1's profile rows are a **write-all-31-or-
/// none** block: core validates that, `insert_audio_effect` skips all 31 at
/// once, and `mix_noise_profile` writes all 31 at once, so a document holding
/// some-but-not-all is already invalid. The fill is that rule made visible,
/// not an arbitrary choice.
fn render_noise_profile(effect: &Effect) -> Option<String> {
    if effect.name != DENOISE_EFFECT_NAME {
        return None;
    }
    let neutral = ParamValue::Integer(PROFILE_BAND_NEUTRAL_TENTH_DB);
    let mut learned = false;
    let mut bands = Vec::with_capacity(NOISE_PROFILE_BAND_COUNT);
    for name in NOISE_PROFILE_PARAMETER_NAMES {
        match effect.parameters.get(name) {
            None => bands.push(render_param(&neutral)),
            Some(value) => {
                if *value != neutral {
                    learned = true;
                }
                bands.push(render_param(value));
            }
        }
    }
    if !learned {
        return None;
    }
    Some(format!("noise_profile=[{}]", bands.join(",")))
}

fn render_param(value: &ParamValue) -> String {
    match value {
        ParamValue::Integer(value) => value.to_string(),
        ParamValue::Boolean(value) => value.to_string(),
        ParamValue::Text(value) => format!("{value:?}"),
    }
}

fn render_transition(transition: Option<&kinewright_core::Transition>) -> String {
    transition.map_or_else(
        || "none".to_owned(),
        |transition| format!("{}:{}f", transition.name, transition.duration.0),
    )
}

// Human-readable seconds are intentionally approximate while frame counts remain exact.
#[allow(clippy::cast_precision_loss)]
fn frame_and_seconds(frame: TimeCode, fps: Rational) -> String {
    let seconds = (frame.0 as f64) * f64::from(fps.denominator()) / f64::from(fps.numerator());
    format!("{}f/{seconds:.3}s", frame.0)
}

fn source_frame_and_seconds(frame: TimeCode, fps: Option<Rational>) -> String {
    fps.map_or_else(
        || format!("{}f/?s", frame.0),
        |fps| frame_and_seconds(frame, fps),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

    use kinewright_core::{
        AssetId, AssetSilences, AssetTranscript, CaptionCue, CaptionMotion, CaptionPreset, Clip,
        Effect, EffectId, KeyframeInterpolation, LinkId, Marker, MarkerId, MediaAsset, MediaKind,
        ParamValue, SilenceSpan, Track, TrackId, TranscriptStatus, Transition,
        animated_caption_operations, apply_batch,
    };

    use super::*;

    #[test]
    fn transcript_pages_share_the_budget_and_return_each_overlapping_word_once() {
        let fps = Rational::new(30, 1).unwrap();
        let statuses = [AssetId(7), AssetId(4)].map(|asset| {
            let words = (0..420)
                .map(|index| kinewright_core::TranscriptWord {
                    text: format!("asset {asset} word {index}"),
                    source_start: TimeCode(index * 2),
                    source_end: TimeCode(index * 2 + 3),
                    speaker: Some("Speaker from the recorded conversation".to_owned()),
                })
                .collect();
            let value = TranscriptStatus::Ready(Arc::new(AssetTranscript {
                asset,
                content_sha256: "0".repeat(64),
                source_fps: fps,
                words,
            }));
            (asset, value)
        });
        let mut expected = Vec::new();
        for (asset, status) in &statuses {
            expected.extend(
                render_asset_transcript(*asset, status)
                    .lines()
                    .skip(1 + 1)
                    .take(400)
                    .map(str::to_owned),
            );
        }

        // Word 1 overlaps the left edge. Word 401 starts at the right edge.
        let range = TimeCode(3)..TimeCode(802);
        let mut cursor = None;
        let mut actual = Vec::new();
        for _ in 0..8 {
            let (text, next) = render_transcript_page(&statuses, Some(&range), cursor).unwrap();
            assert_eq!(text.matches("words=420").count(), 2);
            let timing = text
                .lines()
                .filter(|line| line.as_bytes().first().is_some_and(u8::is_ascii_digit))
                .collect::<Vec<_>>();
            assert!(
                timing.iter().map(|line| line.len() + 1).sum::<usize>() <= TRANSCRIPT_WORD_BYTES
            );
            actual.extend(timing.into_iter().map(str::to_owned));
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(cursor.is_none());
        assert_eq!(actual, expected);
    }

    fn transcript_fixture(
        asset: AssetId,
        texts: impl IntoIterator<Item = String>,
    ) -> TranscriptStatus {
        TranscriptStatus::Ready(Arc::new(AssetTranscript {
            asset,
            content_sha256: "0".repeat(64),
            source_fps: Rational::new(30, 1).unwrap(),
            words: (0..)
                .zip(texts)
                .map(|(index, text)| kinewright_core::TranscriptWord {
                    text,
                    source_start: TimeCode(index * 2),
                    source_end: TimeCode(index * 2 + 1),
                    speaker: None,
                })
                .collect(),
        }))
    }

    #[test]
    fn a_missing_speech_model_tells_the_agent_to_ask_the_person() {
        let rendered = render_asset_transcript(
            AssetId(3),
            &TranscriptStatus::AwaitingModel {
                model_id: "pinned".into(),
                model_name: "Pinned".into(),
                download_bytes: 42,
            },
        );
        assert!(
            rendered.contains("status=awaiting-model model=\"Pinned\" bytes=42")
                && rendered.contains("ask the person to approve the download"),
            "{rendered}"
        );
    }

    #[test]
    fn transcript_continuation_requires_restart_when_an_earlier_asset_becomes_ready() {
        let mut statuses = [
            (
                AssetId(1),
                TranscriptStatus::Transcribing {
                    progress_percent: 40,
                },
            ),
            (
                AssetId(2),
                transcript_fixture(
                    AssetId(2),
                    (0..1024).map(|i| format!("second asset word {i}")),
                ),
            ),
        ];
        let (_, cursor) = render_transcript_page(&statuses, None, None).unwrap();
        let cursor = cursor.expect("second asset must need more than one page");
        statuses[0].1 = TranscriptStatus::Transcribing {
            progress_percent: 80,
        };
        assert!(render_transcript_page(&statuses, None, Some(cursor.clone())).is_ok());
        statuses[0].1 = transcript_fixture(AssetId(1), ["newly available".into()]);
        let error = render_transcript_page(&statuses, None, Some(cursor.clone())).unwrap_err();
        assert!(error.contains("restart"), "{error}");
        let (restarted, _) = render_transcript_page(&statuses, None, None).unwrap();
        assert!(restarted.contains("newly available"));

        statuses[0].1 = TranscriptStatus::Queued;
        statuses[1].1 = transcript_fixture(
            AssetId(2),
            (0..1024).map(|i| format!("revised asset word {i}")),
        );
        assert!(render_transcript_page(&statuses, None, Some(cursor)).is_err());
    }

    #[test]
    fn transcript_continuation_makes_progress_past_an_oversized_word() {
        let asset = AssetId(1);
        let oversized = "x".repeat(TRANSCRIPT_WORD_BYTES);
        let statuses = [(
            asset,
            transcript_fixture(asset, ["before".into(), oversized.clone(), "after".into()]),
        )];
        let (first, cursor) = render_transcript_page(&statuses, None, None).unwrap();
        assert!(first.contains("\"before\""));
        assert!(!first.contains(&oversized));
        let (second, cursor) = render_transcript_page(&statuses, None, cursor).unwrap();
        assert_eq!(second.matches(&oversized).count(), 1);
        assert!(!second.contains("\"before\"") && !second.contains("\"after\""));
        assert!(cursor.is_some());
        let (third, cursor) = render_transcript_page(&statuses, None, cursor).unwrap();
        assert!(third.contains("\"after\""));
        assert!(cursor.is_none());
    }

    fn fixture() -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            tracks: vec![Track {
                id: TrackId(7),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![
                    Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(10),
                        asset: AssetId(4),
                        source_range: TimeCode(30)..TimeCode(120),
                        content: ClipContent::Media,
                        timeline_start: TimeCode(0),
                        effects: vec![Effect {
                            enabled: true,
                            enabled_curve: None,
                            id: EffectId(3),
                            name: "brightness".to_owned(),
                            parameters: BTreeMap::from([(
                                "percent".to_owned(),
                                ParamValue::Integer(25),
                            )]),
                            keyframes: BTreeMap::new(),
                        }],
                        transition_in: Some(Transition {
                            name: "crossfade".into(),
                            duration: TimeCode(15),
                        }),
                        link: Some(LinkId(2)),
                        picture_only: false,
                        audio_gain_tenth_db: 0,
                        audio_fade_in_frames: TimeCode::ZERO,
                        audio_fade_out_frames: TimeCode::ZERO,
                        speed_percent: 100,
                        audio_gain_curve: None,
                        blend_mode: kinewright_core::BlendMode::Normal,
                        track_matte: None,
                        parent: None,
                        time_remap: None,
                    },
                    Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(11),
                        asset: AssetId(4),
                        source_range: TimeCode(150)..TimeCode(210),
                        content: ClipContent::Media,
                        timeline_start: TimeCode(120),
                        effects: Vec::new(),
                        transition_in: None,
                        link: Some(LinkId(2)),
                        picture_only: false,
                        audio_gain_tenth_db: 0,
                        audio_fade_in_frames: TimeCode::ZERO,
                        audio_fade_out_frames: TimeCode::ZERO,
                        speed_percent: 100,
                        audio_gain_curve: None,
                        blend_mode: kinewright_core::BlendMode::Normal,
                        track_matte: None,
                        parent: None,
                        time_remap: None,
                    },
                ],
            }],
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(4),
                path: PathBuf::from("fixtures/interview.mp4"),
                name: "interview.mp4".to_owned(),
                duration: TimeCode(300),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::AudioVideo,
                resolution: Some((1_920, 1_080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            markers: vec![Marker {
                id: MarkerId(3),
                position: TimeCode(45),
                label: "Check reaction".to_owned(),
                color_token: 0,
            }],
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1_920, 1_080),
            duration: TimeCode(180),
            color_context: kinewright_core::ColorContext::default(),
        }
    }

    /// The checked-in compact rendering of [`fixture`], byte for byte.
    ///
    /// AU2 §6.3 hoisted this literal out of the golden test below so the
    /// Part B omission test can assert against the *stored* bytes rather than
    /// against another call to the renderer.
    const COMPACT_GOLDEN: &str = r#"project fps=30/1 size=1920x1080 duration=180f/6.000s
tracks=1 clips=2 assets=1 markers=1 link_groups=1 bins=0 string_outs=0 sync_groups=0
track 7 video sync_lock=true clips=2
  clip 10 asset=4 "interview.mp4" timeline=0f/0.000s..90f/3.000s duration=90f/3.000s source=30f/1.000s..120f/4.000s effects=[3:brightness(percent=25)] transition_in=crossfade:15f
  clip 11 asset=4 "interview.mp4" timeline=120f/4.000s..180f/6.000s duration=60f/2.000s source=150f/5.000s..210f/7.000s effects=none transition_in=none
links:
  link 2 clips=10,11
markers:
  marker 3 at=45f/1.500s color=0 label="Check reaction"
assets:
  asset 4 "interview.mp4" kind=AudioVideo duration=300f/10.000s fps=30/1 size=1920x1080 path="fixtures/interview.mp4""#;

    #[test]
    fn timeline_state_matches_the_compact_golden_rendering() {
        assert_eq!(render_timeline_state(&fixture()), COMPACT_GOLDEN);
    }

    #[test]
    fn timeline_state_omits_internal_marker_payloads() {
        let mut document = fixture();
        document.markers.push(Marker {
            id: MarkerId(4),
            position: TimeCode(60),
            label: "__kinewright_reframe_subject_v1:large-private-sidecar".to_owned(),
            color_token: 3,
        });

        let rendered = render_timeline_state(&document);
        assert!(rendered.contains("markers=1"));
        assert!(!rendered.contains("large-private-sidecar"));
        assert!(!rendered.contains("marker 4"));
    }

    #[test]
    fn timeline_state_collapses_generated_caption_tracks() {
        let mut document = Document::default();
        let cues = (0..12)
            .map(|index| CaptionCue {
                start: TimeCode(index * 30),
                end: TimeCode(index * 30 + 30),
                text: format!("Caption number {index} should not repeat in state"),
            })
            .collect::<Vec<_>>();
        let operations = animated_caption_operations(
            &document,
            &cues,
            CaptionPreset::Social,
            CaptionMotion::Pop,
        )
        .unwrap();
        apply_batch(&mut document, &operations).unwrap();

        let caption = document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == ClipId(2))
            .unwrap();
        let curve = caption
            .effects
            .iter_mut()
            .flat_map(|effect| effect.keyframes.values_mut())
            .next()
            .unwrap();
        curve
            .fit_motion(
                kinewright_core::ProtectedFrames::default(),
                TimeCode(30),
                TimeCode(30),
            )
            .unwrap();
        let rendered = render_timeline_state(&document);
        assert!(rendered.contains("captions cues=12 clip_ids=1,2,3,4,5,6,7,8,9,10,11,12"));
        assert!(
            rendered
                .lines()
                .any(|line| line
                    .ends_with("presets=social motions=pop (auto-fit) fitted_clip_ids=2")),
            "{rendered}"
        );
        assert!(!rendered.contains("Caption number"));
        assert!(
            rendered.len() < 600,
            "caption state grew to {} bytes",
            rendered.len()
        );
    }

    #[test]
    fn clip_info_includes_project_and_source_time_bases() {
        let rendered = render_clip_info(&fixture(), ClipId(10)).unwrap();
        assert!(rendered.contains("timeline=0f/0.000s..90f/3.000s"));
        assert!(rendered.contains("source=30f/1.000s..120f/4.000s"));
        assert!(rendered.contains("link=2"));
        assert!(rendered.contains("effects=[3:brightness(percent=25)]"));
        assert!(rendered.contains("transition_in=crossfade:15f"));
    }

    #[test]
    fn timeline_state_appends_non_default_clip_audio_values() {
        let mut document = fixture();
        let clip = document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == ClipId(11))
            .unwrap();
        clip.audio_gain_tenth_db = -60;
        clip.audio_fade_in_frames = TimeCode(12);
        clip.audio_fade_out_frames = TimeCode::ZERO;
        let rendered = render_timeline_state(&document);
        assert!(rendered.contains(
            "clip 11 asset=4 \"interview.mp4\" timeline=120f/4.000s..180f/6.000s duration=60f/2.000s source=150f/5.000s..210f/7.000s effects=none transition_in=none audio=gain:-60,fade_in:12f,fade_out:0f"
        ));
    }

    /// AU1 §7 item 20: a non-neutral track carries the exact mix suffix, and
    /// `render_clip_info` grows the matching final line. The neutral fixture
    /// renders neither, which is why every pre-AU1 golden is unchanged.
    #[test]
    fn timeline_state_appends_non_neutral_track_mix() {
        let mut document = fixture();
        document.audio_mix.tracks = vec![kinewright_core::TrackMix {
            track: TrackId(7),
            gain_tenth_db: -60,
            pan_percent: 25,
            mute: false,
            solo: true,
            gain_curve: None,
            pan_curve: None,
        }];
        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                "track 7 video sync_lock=true clips=2 mix=gain:-60,pan:25,mute:false,solo:true"
            ),
            "missing track mix suffix: {rendered}"
        );
    }

    #[test]
    fn timeline_state_omits_the_track_mix_suffix_when_neutral() {
        let mut document = fixture();
        assert!(!render_timeline_state(&document).contains(" mix=gain:"));
        // A stored but neutral entry is still no suffix.
        document.audio_mix.tracks = vec![kinewright_core::TrackMix::neutral(TrackId(7))];
        let rendered = render_timeline_state(&document);
        assert!(!rendered.contains(" mix=gain:"), "{rendered}");
        assert!(rendered.contains("track 7 video sync_lock=true clips=2\n"));
    }

    /// AU2 §7 item B16: the bus fader, the master chain, and the pan law each
    /// render, in §6.3's order, when they are not the default.
    #[test]
    fn au2_timeline_state_renders_the_pan_law_bus_gain_and_master() {
        let mut document = fixture();
        document.audio_mix.pan_law = PanLaw::ConstantPower;
        document.audio_mix.buses = vec![kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(7)],
            gain_tenth_db: -35,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(21),
                name: "audio_gain".to_owned(),
                parameters: [("gain_tenth_db".to_owned(), ParamValue::Integer(-20))]
                    .into_iter()
                    .collect(),
                keyframes: std::collections::BTreeMap::new(),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        }];
        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: 15,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(22),
                name: "audio_true_peak_limiter".to_owned(),
                parameters: [("ceiling_tenth_db".to_owned(), ParamValue::Integer(-10))]
                    .into_iter()
                    .collect(),
                keyframes: std::collections::BTreeMap::new(),
            }],
            gain_curve: None,
        };

        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                "audio_pan_law=constant_power\naudio_buses:\n  audio_bus 1 \"Dialogue\" tracks=7 gain=-35 sidechain=none effects=[21:audio_gain(gain_tenth_db=-20)]\naudio_master gain=15 effects=[22:audio_true_peak_limiter(ceiling_tenth_db=-10)]"
            ),
            "AU2 §6.3 renderings missing or out of order: {rendered}"
        );
    }

    /// AU2 §7 item B16: every AU2 Part B field is omitted at its default, so
    /// the compact golden is byte-unchanged.
    #[test]
    fn au2_timeline_state_omits_the_neutral_master_law_and_bus_gain() {
        // The golden fixture, with the two new fields spelled out explicitly.
        let mut document = fixture();
        document.audio_mix.pan_law = PanLaw::Balance;
        document.audio_mix.master = kinewright_core::AudioMaster::default();
        let rendered = render_timeline_state(&document);
        assert_eq!(
            rendered, COMPACT_GOLDEN,
            "a neutral master and the balance law must not move a byte of the stored golden"
        );
        for absent in ["audio_pan_law=", "audio_master ", "audio_buses:"] {
            assert!(!rendered.contains(absent), "{absent} in {rendered}");
        }

        // A bus at unity carries no `gain=` field at all.
        document.audio_mix.buses = vec![kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(7)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: vec![TrackId(7)],
            gain_curve: None,
        }];
        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                "audio_buses:\n  audio_bus 1 \"Dialogue\" tracks=7 sidechain=7 effects=none"
            ),
            "a unity bus must render exactly as it did before AU2: {rendered}"
        );
        assert!(!rendered.contains("gain="), "{rendered}");
        assert!(!rendered.contains("audio_master"), "{rendered}");
        assert!(!rendered.contains("audio_pan_law"), "{rendered}");

        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: -60,
            effects: Vec::new(),
            gain_curve: None,
        };
        assert!(
            render_timeline_state(&document).contains("audio_master gain=-60 effects=none"),
            "a gain-only master must render"
        );
        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(22),
                name: "audio_gate".to_owned(),
                parameters: std::collections::BTreeMap::new(),
                keyframes: std::collections::BTreeMap::new(),
            }],
            gain_curve: None,
        };
        assert!(
            render_timeline_state(&document)
                .contains("audio_master gain=0 effects=[22:audio_gate()]"),
            "an effects-only master must render"
        );
    }

    /// AU4 §4.1 rule 82, the present half of the golden pair: one document
    /// carrying all five owners' curves renders every one of them, in
    /// `render_effects`' own `at:value:Interp` spelling.
    ///
    /// The track entry's five scalars are all neutral, so this golden is also
    /// the agent-side witness for rule 11: `is_neutral` is false for a
    /// curve-bearing entry, which is the only reason the `mix=` suffix exists
    /// on this line at all.
    #[test]
    fn au4_timeline_state_renders_every_owner_curve() {
        let mut document = fixture();
        let clip = document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == ClipId(11))
            .unwrap();
        clip.audio_gain_curve = Some(Box::new(curve(&[
            (0, 0, KeyframeInterpolation::Linear),
            (30, -60, KeyframeInterpolation::Hold),
            (59, -120, KeyframeInterpolation::EaseInOut),
        ])));
        document.audio_mix.tracks = vec![kinewright_core::TrackMix {
            track: TrackId(7),
            gain_tenth_db: 0,
            pan_percent: 0,
            mute: false,
            solo: false,
            gain_curve: Some(curve(&[
                (0, 0, KeyframeInterpolation::Linear),
                (90, -45, KeyframeInterpolation::Hold),
            ])),
            pan_curve: Some(curve(&[
                (0, -100, KeyframeInterpolation::EaseIn),
                (179, 100, KeyframeInterpolation::Linear),
            ])),
        }];
        document.audio_mix.buses = vec![kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(7)],
            gain_tenth_db: -35,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: Some(curve(&[
                (0, -35, KeyframeInterpolation::Linear),
                (120, 0, KeyframeInterpolation::EaseOut),
            ])),
        }];
        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: 15,
            effects: Vec::new(),
            gain_curve: Some(curve(&[(0, 15, KeyframeInterpolation::Hold)])),
        };

        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                " effects=none transition_in=none audio=gain:0,fade_in:0f,fade_out:0f,envelope:[0:0:Linear,30:-60:Hold,59:-120:EaseInOut]"
            ),
            "missing clip envelope: {rendered}"
        );
        assert!(
            rendered.contains(
                "track 7 video sync_lock=true clips=2 mix=gain:0,pan:0,mute:false,solo:false,gain_curve:[0:0:Linear,90:-45:Hold],pan_curve:[0:-100:EaseIn,179:100:Linear]\n"
            ),
            "missing track curves: {rendered}"
        );
        assert!(
            rendered.contains(
                "  audio_bus 1 \"Dialogue\" tracks=7 gain=-35 gain_curve=[0:-35:Linear,120:0:EaseOut] sidechain=none effects=none\naudio_master gain=15 gain_curve=[0:15:Hold] effects=none"
            ),
            "missing bus or master fader curve, or out of order: {rendered}"
        );

        let effect_spelling = render_effects(&[Effect {
            enabled: true,
            enabled_curve: None,
            id: kinewright_core::EffectId(9),
            name: "audio_gain".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: [(
                "gain_tenth_db".to_owned(),
                curve(&[(0, 15, KeyframeInterpolation::Hold)]),
            )]
            .into_iter()
            .collect(),
        }]);
        assert!(
            effect_spelling.contains("gain_tenth_db[0:15:Hold]"),
            "{effect_spelling}"
        );
    }

    /// AU4 §4.1 rule 82, the absent half of the golden pair: every AU4 field
    /// is default-omitted, so the stored pre-AU4 golden does not move a byte.
    #[test]
    fn au4_timeline_state_omits_every_absent_curve() {
        let mut document = fixture();
        // The five new fields, spelled out explicitly at their defaults.
        for clip in document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            clip.audio_gain_curve = None;
        }
        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: 0,
            effects: Vec::new(),
            gain_curve: None,
        };
        let rendered = render_timeline_state(&document);
        assert_eq!(
            rendered, COMPACT_GOLDEN,
            "an absent curve on any of the five owners must not move a byte of the stored golden"
        );
        for absent in ["envelope:", "gain_curve", "pan_curve"] {
            assert!(!rendered.contains(absent), "{absent} in {rendered}");
        }

        document.audio_mix.tracks = vec![kinewright_core::TrackMix {
            track: TrackId(7),
            gain_tenth_db: -60,
            pan_percent: 25,
            mute: false,
            solo: true,
            gain_curve: None,
            pan_curve: None,
        }];
        document.audio_mix.buses = vec![kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(7)],
            gain_tenth_db: -35,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        }];
        document.audio_mix.master = kinewright_core::AudioMaster {
            gain_tenth_db: 15,
            effects: Vec::new(),
            gain_curve: None,
        };
        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                "track 7 video sync_lock=true clips=2 mix=gain:-60,pan:25,mute:false,solo:true\n"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "  audio_bus 1 \"Dialogue\" tracks=7 gain=-35 sidechain=none effects=none\naudio_master gain=15 effects=none"
            ),
            "{rendered}"
        );
        for absent in ["envelope:", "gain_curve", "pan_curve"] {
            assert!(!rendered.contains(absent), "{absent} in {rendered}");
        }
    }

    /// AU5 §4.2 rule 79 / A16, the carrying half of the golden pair: a
    /// learned `audio_denoise` spells its 31 bands once, low band to high, as
    /// one `noise_profile=[…]` block after the node's ordinary rows, and the
    /// individual `profile_band{nn}_tenth_db` names never appear.
    #[test]
    fn au5_timeline_state_renders_a_learned_noise_profile() {
        let mut document = fixture();
        let mut parameters = BTreeMap::from([
            ("bypass".to_owned(), ParamValue::Integer(0)),
            ("reduction_tenth_db".to_owned(), ParamValue::Integer(120)),
        ]);
        for (index, name) in NOISE_PROFILE_PARAMETER_NAMES.iter().enumerate() {
            let band = -720 - i64::try_from(index).unwrap();
            parameters.insert((*name).to_owned(), ParamValue::Integer(band));
        }
        document.audio_mix.buses = vec![kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(7)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(31),
                name: "audio_denoise".to_owned(),
                parameters,
                keyframes: BTreeMap::new(),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        }];
        let rendered = render_timeline_state(&document);
        let expected = format!(
            "effects=[31:audio_denoise(bypass=0,reduction_tenth_db=120,noise_profile=[{}])]",
            (0..NOISE_PROFILE_BAND_COUNT)
                .map(|index| (-720 - i64::try_from(index).unwrap()).to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
        assert!(rendered.contains(&expected), "{rendered}");
        assert!(
            !rendered.contains("profile_band"),
            "the 31 rows must never be enumerated: {rendered}"
        );
        let enumerated = NOISE_PROFILE_PARAMETER_NAMES
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{name}={}", -720 - i64::try_from(index).unwrap()))
            .collect::<Vec<_>>()
            .join(",");
        let compact = expected
            .split_once("noise_profile=")
            .map(|(_, rest)| rest.trim_end_matches(")]").len() + "noise_profile=".len())
            .unwrap();
        assert!(
            compact * 4 < enumerated.len(),
            "compact {compact} B against enumerated {} B",
            enumerated.len()
        );
    }

    /// AU5 §4.2 rule 79 / A16, the omitting half of the golden pair: an
    /// unlearned denoiser — every band absent, or every band explicitly at the
    /// neutral — renders exactly the bytes it would have rendered before AU5,
    /// and the stored pre-AU5 golden does not move.
    #[test]
    fn au5_timeline_state_omits_an_unlearned_noise_profile() {
        let mut document = fixture();
        let absent = BTreeMap::from([
            ("bypass".to_owned(), ParamValue::Integer(0)),
            ("reduction_tenth_db".to_owned(), ParamValue::Integer(200)),
        ]);
        let mut neutral = absent.clone();
        for name in NOISE_PROFILE_PARAMETER_NAMES {
            neutral.insert(
                name.to_owned(),
                ParamValue::Integer(PROFILE_BAND_NEUTRAL_TENTH_DB),
            );
        }
        for parameters in [absent, neutral] {
            let rendered = render_effects(&[Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(31),
                name: "audio_denoise".to_owned(),
                parameters,
                keyframes: BTreeMap::new(),
            }]);
            assert_eq!(
                rendered, "[31:audio_denoise(bypass=0,reduction_tenth_db=200)]",
                "an unlearned profile must cost nothing"
            );
        }

        for (name, parameter) in [
            ("primary_correction", "profile_band01_tenth_db"),
            ("audio_denoise", "profile_band99_tenth_db"),
        ] {
            let rendered = render_effects(&[Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(32),
                name: name.to_owned(),
                parameters: BTreeMap::from([(parameter.to_owned(), ParamValue::Integer(-720))]),
                keyframes: BTreeMap::new(),
            }]);
            assert_eq!(
                rendered,
                format!("[32:{name}({parameter}=-720)]"),
                "a row no block collects must still be published"
            );
        }

        for clip in document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            clip.audio_gain_curve = None;
        }
        assert_eq!(render_timeline_state(&document), COMPACT_GOLDEN);
    }

    /// AU4 §4.1 rule 81: the two `set_track_automation` parameter tokens and
    /// the two `mix=` render keys are pinned to each other, both derived from
    /// Core's `TRACK_AUTOMATION_PARAMETERS`, so a rename cannot drift them
    /// apart and leave the agent unable to read back what it wrote.
    #[test]
    fn au4_track_automation_parameters_pin_the_render_keys() {
        assert_eq!(
            TRACK_AUTOMATION_PARAMETERS.len(),
            TRACK_AUTOMATION_RENDER_KEYS.len()
        );
        assert_eq!(
            track_automation_render_key(TRACK_AUTOMATION_PARAMETERS[0]),
            Some("gain_curve")
        );
        assert_eq!(
            track_automation_render_key(TRACK_AUTOMATION_PARAMETERS[1]),
            Some("pan_curve")
        );
        assert_eq!(track_automation_render_key("gain_curve"), None);
        assert_eq!(track_automation_render_key(""), None);

        assert_eq!(
            track_automation_render_key("gain_tenth_db"),
            Some("gain_curve")
        );
        assert_eq!(
            track_automation_render_key("pan_percent"),
            Some("pan_curve")
        );

        let mut document = fixture();
        document.audio_mix.tracks = vec![kinewright_core::TrackMix {
            track: TrackId(7),
            gain_tenth_db: 0,
            pan_percent: 0,
            mute: false,
            solo: false,
            gain_curve: Some(curve(&[(0, -10, KeyframeInterpolation::Linear)])),
            pan_curve: Some(curve(&[(0, -10, KeyframeInterpolation::Linear)])),
        }];
        let rendered = render_timeline_state(&document);
        let gain = rendered
            .find(&format!(",{}:", TRACK_AUTOMATION_RENDER_KEYS[0]))
            .expect("the gain render key must be printed");
        let pan = rendered
            .find(&format!(",{}:", TRACK_AUTOMATION_RENDER_KEYS[1]))
            .expect("the pan render key must be printed");
        assert!(gain < pan, "{rendered}");
    }

    fn curve(keyframes: &[(i64, i64, KeyframeInterpolation)]) -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: keyframes
                .iter()
                .map(|(at, value, interpolation)| kinewright_core::Keyframe {
                    at: TimeCode(*at),
                    value: *value,
                    interpolation: *interpolation,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn clip_info_shows_track_mix_only_when_non_neutral() {
        let mut document = fixture();
        let neutral = render_clip_info(&document, ClipId(10)).unwrap();
        assert!(!neutral.contains("track_mix="), "{neutral}");

        document.tracks.push(Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![Clip::showing(
                ClipId(12),
                ClipContent::Title(Title {
                    text: "Lower third".into(),
                    font_size_token: 2,
                    color_token: 2,
                    position: kinewright_core::TitlePosition::LowerThird,
                    background_scrim: false,
                    fade_in_frames: TimeCode(6),
                    fade_out_frames: TimeCode(9),
                    ..Title::default()
                }),
                TimeCode(0)..TimeCode(60),
                TimeCode(30),
            )],
        });
        document.tracks.push(Track {
            id: TrackId(9),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(13),
                asset: AssetId(4),
                source_range: TimeCode(0)..TimeCode(60),
                content: ClipContent::Freeze(kinewright_core::FreezeFrame {
                    source_frame: TimeCode(45),
                }),
                timeline_start: TimeCode(30),
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        });
        let non_neutral = |track| kinewright_core::TrackMix {
            track,
            gain_tenth_db: -60,
            pan_percent: 25,
            mute: false,
            solo: true,
            gain_curve: None,
            pan_curve: None,
        };
        document.audio_mix.tracks = [7, 8, 9].map(|id| non_neutral(TrackId(id))).to_vec();

        // media, title and freeze branches all end with the same final line.
        for clip in [ClipId(10), ClipId(12), ClipId(13)] {
            let rendered = render_clip_info(&document, clip).unwrap();
            assert!(
                rendered.ends_with("\ntrack_mix=gain:-60,pan:25,mute:false,solo:true"),
                "{clip}: {rendered}"
            );
        }

        let clip = document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == ClipId(10))
            .unwrap();
        clip.speed_percent = 50;
        let rendered = render_clip_info(&document, ClipId(10)).unwrap();
        assert!(
            rendered.ends_with(
                "\ntransition_in=crossfade:15f speed=50% (audio muted)\ntrack_mix=gain:-60,pan:25,mute:false,solo:true"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn timeline_state_appends_speed_and_scales_duration_for_speeded_clips() {
        let mut document = fixture();
        let clip = document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == ClipId(11))
            .unwrap();
        clip.speed_percent = 200;
        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains("clip 11") && rendered.contains("speed=200% (audio muted)"),
            "speeded clip must carry the speed suffix: {rendered}"
        );
        // Source 150..210 at doubled effective rate covers half the frames.
        assert!(
            rendered.contains("clip 11 asset=4 \"interview.mp4\" timeline=120f/4.000s..150f/5.000s duration=30f/1.000s"),
            "speeded clip duration must reflect the effective rate: {rendered}"
        );
        let info = render_clip_info(&document, ClipId(11)).unwrap();
        assert!(info.contains("speed=200% (audio muted)"));
    }

    /// MO2 A1: a non-normal blend appends ` blend=<mode>` (nothing for
    /// `normal`, so the golden above is untouched) and the generated kinds
    /// render as their kind rather than as a missing asset.
    #[test]
    fn mo2_timeline_state_and_clip_info_render_blend_and_generated_kinds() {
        let mut document = fixture();
        let clips = &mut document.tracks[0].clips;
        clips[0].content = ClipContent::Adjustment;
        clips[0].source_range = TimeCode(0)..TimeCode(90);
        clips[0].blend_mode = kinewright_core::BlendMode::Screen;
        clips[1].content = ClipContent::Solid(kinewright_core::SolidColor {
            r: 255,
            g: 16,
            b: 0,
        });
        clips[1].source_range = TimeCode(0)..TimeCode(60);
        let rendered = render_timeline_state(&document);
        assert!(
            rendered.contains(
                "  clip 10 adjustment timeline=0f/0.000s..90f/3.000s duration=90f/3.000s \
                 effects=[3:brightness(percent=25)] transition_in=crossfade:15f blend=screen\n"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "  clip 11 solid=#ff1000 timeline=120f/4.000s..180f/6.000s duration=60f/2.000s \
                 effects=none transition_in=none\n"
            ),
            "{rendered}"
        );
        assert!(!rendered.contains("<missing>"), "{rendered}");
        let info = render_clip_info(&document, ClipId(11)).unwrap();
        assert!(info.contains("content=solid=#ff1000\n"), "{info}");
        let info = render_clip_info(&document, ClipId(10)).unwrap();
        assert!(info.contains("content=adjustment\n"), "{info}");
        assert!(info.contains("blend=screen"), "{info}");
    }

    /// MO5: a track matte appends ` matte=track:<id>,<channel>`, after any
    /// blend, and nothing without one.
    #[test]
    fn mo5_a_track_matte_is_shown_after_the_blend() {
        let mut document = fixture();
        let clip = &mut document.tracks[0].clips[0];
        clip.track_matte = Some(kinewright_core::TrackMatte {
            track: kinewright_core::TrackId(7),
            channel: MatteChannel::Alpha,
            invert: false,
        });
        let rendered = render_timeline_state(&document);
        assert!(rendered.contains(" transition_in=crossfade:15f matte=track:7,alpha\n"));
        assert_eq!(rendered.matches("matte=").count(), 1, "{rendered}");
        let clip = &mut document.tracks[0].clips[0];
        clip.blend_mode = kinewright_core::BlendMode::Screen;
        clip.track_matte.as_mut().unwrap().channel = MatteChannel::Luma;
        clip.track_matte.as_mut().unwrap().invert = true;
        let info = render_clip_info(&document, ClipId(10)).unwrap();
        assert!(
            info.contains("blend=screen matte=track:7,luma,inverted"),
            "{info}"
        );
    }

    /// Layer parenting: ` parent=clip:<id>` ends the clip's attributes, and
    /// `,offset` says that a fixed offset places the clip under it.
    #[test]
    fn a_parent_is_shown_after_the_matte() {
        use kinewright_core::{ParentLink, ParentOffset};

        let mut document = fixture();
        let link = |clip, offset| Some(Box::new(ParentLink { clip, offset }));
        let moved = ParentOffset {
            shift: [250_000_000, 0],
            ..ParentOffset::NONE
        };
        for (parent, shown) in [
            (
                link(Some(ClipId(7)), ParentOffset::NONE),
                " parent=clip:7\n",
            ),
            (link(Some(ClipId(7)), moved), " parent=clip:7,offset\n"),
            (link(None, moved), " parent=none,offset\n"),
        ] {
            document.tracks[0].clips[0].parent = parent;
            let state = render_timeline_state(&document);
            assert!(state.contains(shown), "{state}");
            assert_eq!(state.matches("parent=").count(), 1);
            let info = render_clip_info(&document, ClipId(10)).unwrap();
            assert!(info.contains(shown.trim_end()), "{info}");
        }
    }

    #[test]
    fn timeline_state_and_clip_info_include_declarative_title_parameters() {
        let mut document = fixture();
        document.tracks.push(Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(12),
                asset: AssetId::default(),
                source_range: TimeCode(0)..TimeCode(60),
                content: ClipContent::Title(Title {
                    text: "Lower third".into(),
                    font_size_token: 2,
                    color_token: 2,
                    position: kinewright_core::TitlePosition::LowerThird,
                    background_scrim: false,
                    fade_in_frames: TimeCode(6),
                    fade_out_frames: TimeCode(9),
                    ..Title::default()
                }),
                timeline_start: TimeCode(30),
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        });
        let timeline = render_timeline_state(&document);
        assert!(timeline.contains("track 8 video sync_lock=false clips=1"));
        assert!(timeline.contains("clip 12 title=Lower third"));
        assert!(timeline.contains(
            "text=\"Lower third\" font_size_token=2 color_token=2 position=lower_third scrim=false fade_in_frames=6 fade_out_frames=9"
        ));

        let info = render_clip_info(&document, ClipId(12)).unwrap();
        assert!(info.contains("content=title"));
        assert!(info.contains("timeline=30f/1.000s..90f/3.000s duration=60f/2.000s"));
        assert!(info.contains("position=lower_third"));
        assert!(!info.contains("words_revealed"), "{info}");

        kinewright_core::apply_batch(
            &mut document,
            &[kinewright_core::Operation::SetTitleRevealCurve {
                clip: ClipId(12),
                curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: [(0, 0), (14, 2)]
                        .map(|(at, value)| kinewright_core::Keyframe {
                            at: TimeCode(at),
                            value,
                            interpolation: kinewright_core::KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        })
                        .to_vec(),
                }),
            }],
        )
        .unwrap();
        let info = render_clip_info(&document, ClipId(12)).unwrap();
        let keys = "fade_out_frames=9 words_revealed_curve=[0:0:Linear,14:2:Linear]";
        assert!(info.contains(keys), "{info}");
        kinewright_core::apply_batch(
            &mut document,
            &[kinewright_core::Operation::SetTitleParam {
                clip: ClipId(12),
                name: "alignment".into(),
                value: kinewright_core::ParamValue::Text("left".into()),
            }],
        )
        .unwrap();
        let info = render_clip_info(&document, ClipId(12)).unwrap();
        assert!(
            info.contains("position=lower_third alignment=left"),
            "{info}"
        );
        assert!(info.contains(keys), "{info}");
    }

    #[test]
    fn a_title_s_letters_are_shown_as_they_are_set() {
        let mut title = Title {
            text: "Maya Chen".into(),
            ..Title::default()
        };
        assert!(!render_title(&title).contains("entrance"));
        let fps = kinewright_core::Rational::new(30, 1).unwrap();
        let entrance = kinewright_core::TextMovePreset::Fade.entrance(fps);
        title.lettering = Some(Box::new(kinewright_core::Lettering {
            spacing: 120,
            entrance: Some(entrance),
            hidden_before: TimeCode(4),
            ..Default::default()
        }));
        let shown = render_title(&title);
        assert!(shown.contains(" letter_spacing=120 entrance={"), "{shown}");
        assert!(shown.ends_with("} frames_cut_before=4"), "{shown}");
        let (_, after) = shown.split_once("entrance=").unwrap();
        let mut json = serde_json::Deserializer::from_str(after).into_iter();
        let read: kinewright_core::TextMove = json.next().unwrap().unwrap();
        assert_eq!(read, entrance, "an agent can send back what it reads");

        // What a cut hid at the end without a move still sets the pace.
        let lettering = title.lettering.as_mut().unwrap();
        lettering.hidden_after = TimeCode(7);
        let shown = render_title(&title);
        let cut = "} frames_cut_before=4 frames_cut_after=7";
        assert!(shown.ends_with(cut), "{shown}");
    }

    #[test]
    fn a_model_screen_reads_back_its_part_and_shot() {
        let (mut document, model, _) = crate::shots::tests::screen_document();
        let shown = format!(
            "model=1 screen=composite:1 part={:?}",
            crate::shots::tests::surface()
        );
        let state = render_timeline_state(&document);
        assert!(state.contains(&shown), "{state}");
        assert!(
            (state.lines()).any(|line| line.ends_with(&format!(" shown_by=clip {model}"))),
            "{state}"
        );
        assert!(state.contains("model 1 \"Monitor\" triangles=2 screen_parts=1 cameras=1 "));
        let info = render_clip_info(&document, model).unwrap();
        assert!(info.contains(&shown), "{info}");

        kinewright_core::Operation::SetModelScreen {
            clip: model,
            screen: None,
        }
        .apply(&mut document)
        .unwrap();
        document.model_assets[0].parts = None;
        document.model_assets[0].cameras = None;
        let state = render_timeline_state(&document);
        assert!(!state.contains("screen="), "{state}");
        assert!(!state.contains("camera="), "{state}");
        assert!(
            state.contains(
                "model 1 \"Monitor\" triangles=2 screen_parts=not_inspected cameras=not_inspected "
            ),
            "{state}"
        );
    }

    #[test]
    fn a_blender_scene_is_listed_without_where_it_came_from() {
        let mut document = Document::default();
        document.blender_scenes.push(kinewright_core::BlenderScene {
            id: kinewright_core::BlenderSceneId(4),
            sha256: "e".repeat(64),
            byte_len: 9,
            title: "phone".into(),
            source_path: "/private/phone.blend".into(),
        });
        let state = render_timeline_state(&document);
        assert!(
            state
                .lines()
                .any(|line| line == "blender_scene 4 \"phone\" byte_len=9"),
            "{state}"
        );
        assert!(!state.contains("private"), "{state}");
    }

    #[test]
    fn a_model_camera_reads_back_as_the_edit_that_sets_it() {
        let (mut document, clip, _) = crate::shots::tests::screen_document();
        for camera in crate::shots::tests::cameras() {
            let set = kinewright_core::Operation::SetModelCamera {
                clip,
                camera: Some(camera.clone()),
            };
            kinewright_core::apply_batch(&mut document, &[set]).unwrap();
            for shown in [
                render_timeline_state(&document),
                render_clip_info(&document, clip).unwrap(),
            ] {
                assert!(shown.contains(" screen=composite:1 part="), "{shown}");
                let said = shown.split_once(" camera=").unwrap().1;
                let mut values = serde_json::Deserializer::from_str(said).into_iter();
                let read: kinewright_core::ModelCamera = values.next().unwrap().unwrap();
                assert_eq!(read, camera, "{shown}");
            }
        }
    }

    /// A name is the person's text, so it cannot add a field of its own.
    #[test]
    fn a_shot_says_which_layers_are_template_fields() {
        use kinewright_core::{CompositeId, Operation, SolidColor, TemplateField};

        let shot = CompositeId(1);
        let mut document = Document::default();
        let track = Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        let solid = Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(10),
            color: SolidColor { r: 1, g: 2, b: 3 },
        };
        kinewright_core::apply_batch(&mut document, &[Operation::AddTrack { track }, solid])
            .unwrap();
        let clip = document.tracks[0].clips[0].id;
        let make = Operation::MakeComposite {
            composite: shot,
            name: "Card".into(),
            clips: vec![clip],
        };
        kinewright_core::apply_batch(&mut document, &[make]).unwrap();
        let inside = render_timeline_state(&document.opened_at(shot).unwrap());
        assert!(inside.contains("\ntemplate_fields=all\n"), "{inside}");
        assert!(!render_timeline_state(&document).contains("template_fields"));

        let mut configure = |fields| {
            let fields = TemplateFields::Selected(fields);
            let operation = Operation::SetTemplateFields {
                composite: shot,
                fields,
            };
            kinewright_core::apply_batch(&mut document, &[operation]).unwrap();
            (
                render_timeline_state(&document),
                render_timeline_state(&document.opened_at(shot).unwrap()),
            )
        };
        let name = "Bar\" text name=\"Logo".to_owned();
        let (main, inside) = configure(vec![TemplateField {
            clip,
            name,
            outline: false,
        }]);
        assert!(
            main.lines()
                .any(|line| line.ends_with(" template_fields=1")),
            "{main}"
        );
        let expected = format!(
            "\ntemplate_fields=1\n  field clip={clip} color name=\"Bar\\\" text name=\\\"Logo\"\n"
        );
        assert!(inside.contains(&expected), "{inside}");
        let (main, inside) = configure(Vec::new());
        assert!(
            main.lines()
                .any(|line| line.ends_with(" template_fields=0")),
            "{main}"
        );
        assert!(inside.contains("\ntemplate_fields=0\n"), "{inside}");
    }

    #[test]
    fn timeline_state_and_clip_info_have_freeze_specific_golden_rendering() {
        let mut document = fixture();
        document.tracks.push(Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(12),
                asset: AssetId(4),
                source_range: TimeCode(0)..TimeCode(60),
                content: ClipContent::Freeze(kinewright_core::FreezeFrame {
                    source_frame: TimeCode(45),
                }),
                timeline_start: TimeCode(30),
                effects: vec![Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(4),
                    name: "crop".to_owned(),
                    parameters: BTreeMap::from([(
                        "top_percent".to_owned(),
                        ParamValue::Integer(10),
                    )]),
                    keyframes: BTreeMap::new(),
                }],
                transition_in: Some(Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(6),
                }),
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        });

        let timeline = render_timeline_state(&document);
        let timeline_line = timeline
            .lines()
            .find(|line| line.contains("clip 12 freeze"))
            .unwrap();
        assert_eq!(
            timeline_line,
            "  clip 12 freeze asset=4 \"interview.mp4\" source_frame=45f/1.500s timeline=30f/1.000s..90f/3.000s duration=60f/2.000s effects=[4:crop(top_percent=10)] transition_in=crossfade:6f"
        );

        assert_eq!(
            render_clip_info(&document, ClipId(12)).unwrap(),
            "clip 12\ntrack=8 kind=Video\ncontent=freeze\nasset=4 \"interview.mp4\"\nlink=none\ntimeline=30f/1.000s..90f/3.000s duration=60f/2.000s\nsource_frame=45f/1.500s\neffects=[4:crop(top_percent=10)]\ntransition_in=crossfade:6f"
        );
    }

    #[test]
    fn asset_transcript_matches_the_fixture_golden_rendering() {
        let transcript: AssetTranscript =
            serde_json::from_str(include_str!("../tests/fixtures/transcript.json")).unwrap();
        let rendered = render_asset_transcript(
            transcript.asset,
            &TranscriptStatus::Ready(std::sync::Arc::new(transcript)),
        );
        let expected = r#"asset 4 transcript fps=30/1 words=3 word_timing=approximate_transcript_intervals (ends are not measured speech boundaries)
30f/1.000s..36f/1.200s "Hello"
39f/1.300s..45f/1.500s "um"
48f/1.600s..60f/2.000s "world.""#;
        assert_eq!(rendered, expected);
    }

    #[test]
    fn asset_silence_rendering_pads_cut_spans_and_omits_vanishing_spans() {
        let status = SilenceStatus::Ready(Arc::new(AssetSilences {
            asset: AssetId(4),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(300),
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 20,
            spans: vec![
                SilenceSpan {
                    source_start: TimeCode(33),
                    source_end: TimeCode(63),
                },
                SilenceSpan {
                    source_start: TimeCode(90),
                    source_end: TimeCode(96),
                },
            ],
        }));

        let rendered = render_asset_silences(AssetId(4), &status, TimeCode(6), None);
        let expected = r"asset 4 silences fps=30/1 threshold=-40.00dBFS min_duration=6f/0.200s spans=1
36f/1.200s..60f/2.000s duration=24f/0.800s";
        assert_eq!(rendered, expected);
    }

    pub(crate) fn recording() -> Document {
        let mut document = fixture();
        let track = &mut document.tracks[0];
        track.kind = TrackKind::Audio;
        track.clips.truncate(1);
        let clip = &mut track.clips[0];
        clip.link = None;
        clip.transition_in = None;
        clip.effects.clear();
        document.duration = TimeCode(90);
        document.validate().unwrap();
        document
    }

    pub(crate) fn shifted_split(document: &mut Document) {
        use kinewright_core::{AudioEdit, Operation};
        for edit in [
            AudioEdit::Convert {
                decoded_frames: 191_999,
            },
            AudioEdit::Move {
                track: TrackId(7),
                at: 1,
            },
            AudioEdit::Split { at: 1_600 },
        ] {
            Operation::EditSampleAudio {
                clip: ClipId(10),
                edit,
            }
            .apply(document)
            .unwrap();
        }
        document.validate().unwrap();
    }

    #[test]
    fn sample_projection_clamps_after_a_shifted_split() {
        let mut document = recording();
        let mut span = TimelineSilenceSpan {
            asset: AssetId(4),
            track: TrackId(7),
            clip: ClipId(10),
            source_start: TimeCode(30),
            source_end: TimeCode(120),
            project_start: TimeCode(0),
            project_end: TimeCode(90),
        };
        let report = |doc: &Document, span, transcripts: &BTreeMap<_, _>| {
            render_timeline_silences(
                doc,
                TimeCode(0)..TimeCode(90),
                &[span],
                transcripts,
                TimeCode(1),
            )
        };
        let empty = BTreeMap::new();
        assert!(report(&document, span, &empty).contains("project=3f/0.100s..87f/2.900s"));
        shifted_split(&mut document);
        // The right piece keeps one sample of frame 30. Its last frame lacks one sample.
        span.clip = document.tracks[0].clips[1].id;
        span.project_start = TimeCode(1);
        assert!(report(&document, span, &empty).contains("project=3f/0.100s..88f/2.933s"));
        let transcript = Arc::new(AssetTranscript {
            asset: span.asset,
            source_fps: document.fps,
            content_sha256: "fixture".into(),
            words: vec![],
        });
        let transcripts = BTreeMap::from([(span.asset, transcript)]);
        assert!(report(&document, span, &transcripts).contains("project=1f/0.033s..90f/3.000s"));
        assert!(
            cuttable_timeline_silences(&document, &[span], &transcripts, TimeCode(1)).is_empty()
        );
        let mut mismatched = transcripts.clone();
        Arc::make_mut(mismatched.get_mut(&span.asset).unwrap()).asset = AssetId(5);
        assert!(report(&document, span, &mismatched).ends_with("spans=0"));
        document.tracks[0].clips[1].picture_only = true;
        assert!(report(&document, span, &transcripts).ends_with("spans=0"));
        document.tracks[0].clips[1].picture_only = false;
        document.tracks[0].clips[1].enabled = false;
        assert!(report(&document, span, &transcripts).ends_with("spans=0"));
    }

    #[test]
    fn timeline_silence_rendering_pads_in_source_space_before_project_mapping() {
        let spans = vec![
            TimelineSilenceSpan {
                asset: AssetId(4),
                track: TrackId(7),
                clip: ClipId(10),
                source_start: TimeCode(33),
                source_end: TimeCode(63),
                project_start: TimeCode(3),
                project_end: TimeCode(33),
            },
            TimelineSilenceSpan {
                asset: AssetId(4),
                track: TrackId(7),
                clip: ClipId(10),
                source_start: TimeCode(90),
                source_end: TimeCode(96),
                project_start: TimeCode(60),
                project_end: TimeCode(66),
            },
        ];

        let rendered = render_timeline_silences(
            &fixture(),
            TimeCode(0)..TimeCode(90),
            &spans,
            &BTreeMap::new(),
            TimeCode(6),
        );
        let expected = r"timeline silences range=0f/0.000s..90f/3.000s min_duration=6 spans=1
clip=10 asset=4 project=6f/0.200s..30f/1.000s source=36f/1.200s..60f/2.000s";
        assert_eq!(rendered, expected);

        let filtered = render_timeline_silences(
            &fixture(),
            TimeCode(0)..TimeCode(90),
            &spans,
            &BTreeMap::new(),
            TimeCode(25),
        );
        assert!(filtered.ends_with("min_duration=25 spans=0"));
    }
}
