use super::{
    DerivationWork, ReviewExpectationError, ReviewExpectationInput, bound, clip_end, inventory,
    output_frames, parse_digest, pin_for, times,
};
use kinewright_core::output_review::{
    AbsenceProof, MAX_REVIEW_BOUNDS_RUNS, MAX_REVIEW_ELEMENTS, OffOutputAnnotation,
    OverlayBoundsRun, OverlayExpectations, OverlayKind, OverlayPixels, OverlayText, OverlayUnknown,
    ReviewAnnotations, ReviewOverlay,
};
use kinewright_core::{
    Clip, ClipContent, ClipId, Document, FrameRounding, MediaKind, Parents, TimeCode, Title,
    TitleDrawing, TitlePixelBounds, TrackKind, map_frames_with_rounding, title_drawing,
    title_layout,
};
use kinewright_media::{
    OverlayGeometry, ShotPictureRun, review_layer_can_disturb_below,
    review_layer_disturbs_below_at, review_overlay_geometry,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

pub(super) fn element_kind(document: &Document, clip: &Clip) -> Option<OverlayKind> {
    match &clip.content {
        ClipContent::Title(title) if title.caption_preset.is_some() => Some(OverlayKind::Caption),
        ClipContent::Title(_) => Some(OverlayKind::Title),
        ClipContent::Media | ClipContent::Freeze(_)
            if document
                .asset(clip.asset)
                .is_some_and(|asset| asset.kind == MediaKind::Image) =>
        {
            Some(OverlayKind::Card)
        }
        _ => None,
    }
}

pub(super) fn derive(
    input: &ReviewExpectationInput<'_>,
    annotations: &ReviewAnnotations,
    shots: &[ShotPictureRun],
    work: &mut DerivationWork,
) -> Result<OverlayExpectations, ReviewExpectationError> {
    let document = input.document;
    let mut unmatched: BTreeSet<_> = annotations.sourced_elements.iter().copied().collect();
    let mut text_cards: BTreeSet<_> = annotations.text_cards.iter().copied().collect();
    let mut annotated_off_output = Vec::new();
    let upper = upper_layers(document)?;
    let parents = Parents::of(document.timeline(), document.timeline().video_clips());
    let mut plans = Vec::new();
    for (track_index, track) in document.tracks.iter().enumerate() {
        if track.kind != TrackKind::Video {
            continue;
        }
        for clip in &track.clips {
            let Some(kind) = element_kind(document, clip) else {
                continue;
            };
            let (kind, annotation) = annotated(kind, clip, &mut unmatched, &mut text_cards)?;
            let project = clip.timeline_start..clip_end(document, clip)?;
            let frames = output_frames(project.clone(), document.fps, input.settings.fps)?;
            if frames.is_empty() || !clip.enabled && clip.enabled_curve.is_none() {
                retain_off_output(annotation, &mut annotated_off_output);
                continue;
            }
            work.charge(upper.len())?;
            let backdrop: Vec<_> = upper
                .iter()
                .filter(|layer| {
                    layer.track > track_index
                        && layer.project.start < project.end
                        && project.start < layer.project.end
                })
                .collect();
            let dynamic =
                dynamic_overlay(clip) || parents.carrier_has_keys(clip) || !backdrop.is_empty();
            let evaluations = if dynamic {
                usize::try_from(frames.end.0 - frames.start.0).unwrap_or(usize::MAX)
            } else {
                1
            };
            // What each of them follows is worked out for every frame as well.
            let cost = (std::iter::once(clip).chain(backdrop.iter().map(|layer| layer.clip)))
                .flat_map(|clip| std::iter::once(clip).chain(parents.above(clip)))
                .fold(0_usize, |cost, clip| {
                    cost.saturating_add(work.frame_cost(clip))
                });
            work.charge(evaluations.saturating_mul(cost))?;
            plans.push(OverlayPlan {
                clip,
                kind,
                annotation,
                frames,
                dynamic,
                backdrop,
            });
        }
    }
    let inside = shot_overlays(
        input,
        shots,
        &mut unmatched,
        &mut text_cards,
        &mut annotated_off_output,
        work,
    )?;
    bound("elements", plans.len() + inside.len(), MAX_REVIEW_ELEMENTS)?;
    if let Some(&id) = unmatched.first().or_else(|| text_cards.first()) {
        return Err(ReviewExpectationError::AnnotationElement(id));
    }

    let mut captions = Vec::new();
    let mut titles = Vec::new();
    let mut cards = Vec::new();
    let mut bounds_runs = inside.iter().map(|overlay| overlay.visible.len()).sum();
    bound("overlay_bounds_runs", bounds_runs, MAX_REVIEW_BOUNDS_RUNS)?;
    let mut place = |overlay: ReviewOverlay| match overlay.kind {
        OverlayKind::Caption => captions.push(overlay),
        OverlayKind::Title => titles.push(overlay),
        OverlayKind::Card => cards.push(overlay),
    };
    inside.into_iter().for_each(&mut place);
    for plan in plans {
        let expectation = overlay(input, &parents, &plan, &mut bounds_runs)?;
        if expectation.as_ref().is_none_or(|overlay| {
            overlay
                .visible
                .iter()
                .all(|run| run.bounds == Err(OverlayUnknown::NotVisible))
        }) {
            retain_off_output(plan.annotation, &mut annotated_off_output);
        }
        if let Some(overlay) = expectation {
            place(overlay);
        }
    }
    let ordered = |mut elements: Vec<ReviewOverlay>| {
        elements.sort_unstable_by_key(|item| (item.cue.start, item.element));
        inventory(elements, true, AbsenceProof::NoDocumentElementsOnOutput)
    };
    annotated_off_output.sort_unstable_by_key(|item| item.element);
    Ok(OverlayExpectations {
        annotated_off_output,
        captions: ordered(captions),
        titles: ordered(titles),
        cards: ordered(cards),
    })
}

/// Take what the author declared about `clip`, and the kind that makes it.
fn annotated(
    kind: OverlayKind,
    clip: &Clip,
    sourced: &mut BTreeSet<ClipId>,
    text_cards: &mut BTreeSet<ClipId>,
) -> Result<(OverlayKind, OffOutputAnnotation), ReviewExpectationError> {
    let annotation = OffOutputAnnotation {
        element: clip.id,
        sourced: sourced.remove(&clip.id),
        text_card: text_cards.remove(&clip.id),
    };
    if !annotation.text_card {
        return Ok((kind, annotation));
    }
    if kind != OverlayKind::Title {
        return Err(ReviewExpectationError::AnnotationTextCard(clip.id));
    }
    Ok((OverlayKind::Card, annotation))
}

/// The captions, titles and cards drawn inside composite shots, once for each
/// place one is drawn. Each has the time and the output pixels of that place,
/// or the reason they cannot be known, which keeps the overlay row from
/// passing.
fn shot_overlays(
    input: &ReviewExpectationInput<'_>,
    shots: &[ShotPictureRun],
    sourced: &mut BTreeSet<ClipId>,
    text_cards: &mut BTreeSet<ClipId>,
    annotated_off_output: &mut Vec<OffOutputAnnotation>,
    work: &mut DerivationWork,
) -> Result<Vec<ReviewOverlay>, ReviewExpectationError> {
    let document = input.document;
    let mut elements = BTreeMap::new();
    for track in (document.reachable_tracks().into_iter()).skip(document.tracks.len()) {
        if track.kind != TrackKind::Video {
            continue;
        }
        for clip in &track.clips {
            if let Some(kind) = element_kind(document, clip) {
                let (kind, annotation) = annotated(kind, clip, sourced, text_cards)?;
                elements.insert(clip.id, (clip, kind, annotation));
            }
        }
    }
    let mut places: BTreeMap<&[ClipId], Vec<&ShotPictureRun>> = BTreeMap::new();
    for run in shots {
        if (run.clip_path.last()).is_some_and(|id| elements.contains_key(id)) {
            places.entry(&run.clip_path).or_default().push(run);
        }
    }
    work.charge(shots.len() + elements.len())?;
    let mut overlays = Vec::new();
    let mut on_output = BTreeSet::new();
    for (path, runs) in places {
        let Some((clip, kind, annotation)) = path.last().and_then(|id| elements.get(id)) else {
            continue;
        };
        let Some(first) = runs.first() else { continue };
        let shown = first.project.start..runs.last().map_or(first.project.end, |it| it.project.end);
        let (text, pixels, _) = base(input, clip, first.raster);
        let visible = shot_bounds(input, &runs)?;
        if visible.is_empty() {
            continue;
        }
        bound("elements", overlays.len() + 1, MAX_REVIEW_ELEMENTS)?;
        if visible
            .iter()
            .any(|run| run.bounds != Err(OverlayUnknown::NotVisible))
        {
            on_output.insert(clip.id);
        }
        overlays.push(ReviewOverlay {
            element: clip.id,
            through: path[..path.len() - 1].to_vec(),
            kind: *kind,
            cue: times(shown, document.fps)?,
            visible,
            text,
            pixels,
            sourced: annotation.sourced,
        });
    }
    for (id, (_, _, annotation)) in elements {
        if !on_output.contains(&id) {
            retain_off_output(annotation, annotated_off_output);
        }
    }
    Ok(overlays)
}

/// Where one graphic is seen on the output, on the output's clock. A graphic
/// that is drawn but never seen keeps its time, as one on the main timeline
/// does.
fn shot_bounds(
    input: &ReviewExpectationInput<'_>,
    runs: &[&ShotPictureRun],
) -> Result<Vec<OverlayBoundsRun>, ReviewExpectationError> {
    let rate = input.settings.fps;
    let on_output = |project: &Range<TimeCode>| {
        output_frames(project.clone(), input.document.fps, rate)
            .map(|it| (!it.is_empty()).then_some(it))
    };
    let mut visible: Vec<OverlayBoundsRun> = Vec::new();
    for placed in runs.iter().flat_map(|run| &run.placed) {
        if let Some(output) = on_output(&placed.project)? {
            let output = times(output, rate)?;
            // A graphic whose track matte is empty for a while has several runs.
            match visible.last_mut() {
                Some(last) if last.bounds == placed.bounds && last.output.end == output.start => {
                    last.output.end = output.end;
                }
                _ => visible.push(OverlayBoundsRun {
                    output,
                    bounds: placed.bounds,
                }),
            }
        }
    }
    if visible.is_empty() {
        for run in runs {
            if let Some(output) = on_output(&run.project)? {
                visible.push(OverlayBoundsRun {
                    output: times(output, rate)?,
                    bounds: Err(OverlayUnknown::NotVisible),
                });
            }
        }
    }
    Ok(visible)
}

fn retain_off_output(annotation: OffOutputAnnotation, output: &mut Vec<OffOutputAnnotation>) {
    if annotation.sourced || annotation.text_card {
        output.push(annotation);
    }
}

struct UpperLayer<'a> {
    track: usize,
    clip: &'a Clip,
    project: Range<TimeCode>,
}

fn upper_layers(document: &Document) -> Result<Vec<UpperLayer<'_>>, ReviewExpectationError> {
    let mut layers = Vec::new();
    for (track, entry) in document.tracks.iter().enumerate() {
        if entry.kind != TrackKind::Video {
            continue;
        }
        for clip in &entry.clips {
            if (clip.enabled || clip.enabled_curve.is_some())
                && review_layer_can_disturb_below(clip)
            {
                layers.push(UpperLayer {
                    track,
                    clip,
                    project: clip.timeline_start..clip_end(document, clip)?,
                });
            }
        }
    }
    Ok(layers)
}

struct OverlayPlan<'a> {
    clip: &'a Clip,
    kind: OverlayKind,
    annotation: OffOutputAnnotation,
    frames: Range<TimeCode>,
    dynamic: bool,
    backdrop: Vec<&'a UpperLayer<'a>>,
}

fn dynamic_overlay(clip: &Clip) -> bool {
    clip.enabled_curve.is_some()
        || clip.transition_in.is_some()
        || clip
            .effects
            .iter()
            .any(|fx| fx.enabled_curve.is_some() || !fx.keyframes.is_empty())
        || matches!(&clip.content, ClipContent::Title(title) if title.fade_in_frames.0 > 1
        || title.fade_out_frames.0 > 1
        || title.words_revealed_curve.is_some()
        || title.lettering.as_ref().is_some_and(|held| {
            held.entrance.is_some() || held.exit.is_some() || held.spacing_curve.is_some()
        }))
}

/// The text, pixels and rectangle of an overlay on the raster it is drawn at,
/// which inside a shot is not that of the export.
fn base(
    input: &ReviewExpectationInput<'_>,
    clip: &Clip,
    raster: (u32, u32),
) -> (
    OverlayText,
    OverlayPixels,
    Result<TitlePixelBounds, OverlayUnknown>,
) {
    if let ClipContent::Title(title) = &clip.content {
        return match title_layout(title, raster) {
            Some(layout) => (
                OverlayText::Expected(title.text.to_string()),
                OverlayPixels::RenderedText,
                Ok(layout.visual_bounds),
            ),
            None => (
                OverlayText::Unknown(OverlayUnknown::TextLayoutUnavailable),
                OverlayPixels::Unknown(OverlayUnknown::TextLayoutUnavailable),
                Err(OverlayUnknown::TextLayoutUnavailable),
            ),
        };
    }
    // The compositor maps the decoded still onto a full-raster quad before
    // effects. Keep its pinned input for a pixel check even with unknown text.
    let pixels = input
        .document
        .asset(clip.asset)
        .and_then(|asset| pin_for(input.input_manifest, asset))
        .and_then(|entry| {
            Some(OverlayPixels::PinnedImage {
                sha256: parse_digest(&entry.object.sha256)?,
                byte_length: entry.object.byte_length,
            })
        })
        .unwrap_or(OverlayPixels::Unknown(OverlayUnknown::ImageNotPinned));
    let bounds = TitlePixelBounds {
        left: 0,
        top: 0,
        right: i32::try_from(raster.0).expect("review raster is bounded"),
        bottom: i32::try_from(raster.1).expect("review raster is bounded"),
    };
    (
        OverlayText::Unknown(OverlayUnknown::OpaqueCard),
        pixels,
        Ok(bounds),
    )
}

/// What a title draws while its letters are on their way. `None` when they are
/// not, and it draws where the layout has them.
fn drawn_on_its_way(
    document: &Document,
    clip: &Clip,
    local: TimeCode,
    raster: (u32, u32),
) -> Result<Option<TitleDrawing>, ReviewExpectationError> {
    let ClipContent::Title(title) = &clip.content else {
        return Ok(None);
    };
    let still = |title: &Title| {
        (title.lettering.as_ref()).is_none_or(|it| it.entrance.is_none() && it.exit.is_none())
    };
    if still(title) {
        return Ok(None);
    }
    let shown = title.evaluated_at(local, document.clip_duration(clip)?);
    if still(&shown) {
        return Ok(None);
    }
    Ok(title_drawing(&shown, raster).filter(|drawing| drawing.moving))
}

fn overlay(
    input: &ReviewExpectationInput<'_>,
    parents: &Parents<'_>,
    plan: &OverlayPlan<'_>,
    bounds_runs: &mut usize,
) -> Result<Option<ReviewOverlay>, ReviewExpectationError> {
    let clip = plan.clip;
    let frames = &plan.frames;
    let (text, pixels, base) = base(input, clip, input.settings.resolution);
    let document = input.document;
    let rate = input.settings.fps;
    let cue = times(clip.timeline_start..clip_end(document, clip)?, document.fps)?;
    let mut visible: Vec<OverlayBoundsRun> = Vec::new();
    let mut enabled_on_output = false;
    let end = if plan.dynamic {
        frames.end.0
    } else {
        frames.start.0 + 1
    };
    for frame in frames.start.0..end {
        let at =
            map_frames_with_rounding(TimeCode(frame), rate, document.fps, FrameRounding::Floor)?;
        let local = TimeCode(at.0 - clip.timeline_start.0);
        if !clip.is_enabled_at(local) {
            continue;
        }
        enabled_on_output = true;
        let place = match drawn_on_its_way(document, clip, local, input.settings.resolution)? {
            Some(drawing) => match drawing.bounds {
                Some(bounds) => Ok(bounds),
                None => continue,
            },
            None => base,
        };
        let bounds = match place {
            Ok(bounds) => {
                match review_overlay_geometry(parents, clip, at, bounds, input.settings.resolution)?
                {
                    OverlayGeometry::Hidden => continue,
                    OverlayGeometry::Visible(bounds) => {
                        if plan.backdrop.iter().any(|layer| {
                            layer.project.contains(&at)
                                && review_layer_disturbs_below_at(parents, layer.clip, at)
                        }) {
                            Err(OverlayUnknown::UpperLayerGeometry)
                        } else {
                            Ok(bounds)
                        }
                    }
                    OverlayGeometry::Unresolved => Err(OverlayUnknown::GeometryUnavailable),
                }
            }
            Err(reason) => Err(reason),
        };
        let next = if plan.dynamic {
            TimeCode(frame + 1)
        } else {
            frames.end
        };
        let output = times(TimeCode(frame)..next, rate)?;
        if let Some(last) = visible
            .last_mut()
            .filter(|last| last.bounds == bounds && last.output.end == output.start)
        {
            last.output.end = output.end;
        } else {
            *bounds_runs += 1;
            bound("overlay_bounds_runs", *bounds_runs, MAX_REVIEW_BOUNDS_RUNS)?;
            visible.push(OverlayBoundsRun { output, bounds });
        }
    }
    if visible.is_empty() {
        if !enabled_on_output {
            return Ok(None);
        }
        *bounds_runs += 1;
        bound("overlay_bounds_runs", *bounds_runs, MAX_REVIEW_BOUNDS_RUNS)?;
        visible.push(OverlayBoundsRun {
            output: times(frames.clone(), rate)?,
            bounds: Err(OverlayUnknown::NotVisible),
        });
    }
    Ok(Some(ReviewOverlay {
        element: clip.id,
        through: Vec::new(),
        kind: plan.kind,
        cue,
        visible,
        text,
        pixels,
        sourced: plan.annotation.sourced,
    }))
}
