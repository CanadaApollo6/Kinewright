//! Operation arguments contain project-local IDs. A selection can omit the
//! import that assigned one, or replay against a different import at that ID.

use kinewright_core::{Clip, ClipId, CompositeId, ModelAssetId, ModelCamera};

use super::{BTreeSet, BranchComparison, BranchError, Document, IncidentSubject, Operation};

impl BranchComparison {
    /// Check a selection against the document it will be replayed on, including
    /// any edits left on a branch after a partial cherry-pick.
    ///
    /// # Errors
    /// Refuses invalid indices or a change to the model file, camera or screen an edit depends on.
    /// Core still validates the complete transaction and gates its live revision.
    pub fn check_model_replay(
        &self,
        destination: &Document,
        one_based_indices: &[usize],
    ) -> Result<(), BranchError> {
        let indices = self.selected_indices(one_based_indices)?;
        self.check_models(destination, &indices)
    }

    pub(super) fn check_models(
        &self,
        destination: &Document,
        indices: &BTreeSet<usize>,
    ) -> Result<(), BranchError> {
        let Some(&last) = indices.last() else {
            return Ok(());
        };
        let prefix = &self.operations.operations()[..last];
        if self.base_document.model_assets.is_empty()
            && destination.model_assets.is_empty()
            && !prefix
                .iter()
                .any(|op| matches!(op.edit(), Operation::AddModelAsset { .. }))
        {
            return Ok(());
        }

        // Replay all original steps, but only the selected ones at destination.
        // The head alone loses earlier bindings after a replacement or removal.
        let mut source = (*self.base_document).clone();
        let mut target = destination.clone();
        for (index, op) in prefix.iter().enumerate() {
            if indices.contains(&(index + 1)) {
                if inputs(&source, op) != inputs(&target, op) {
                    return Err(BranchError::ModelDependencyChanged);
                }
                // An invalid selection cannot commit. Leave the precise batch
                // rejection (including its operation number) to the actor.
                let Some(relinked) = advance(&mut target, op) else {
                    break;
                };
                let original = advance(&mut source, op).ok_or(BranchError::UnexpectedResponse)?;
                if relinked != original {
                    return Err(BranchError::ModelDependencyChanged);
                }
            } else {
                op.apply_to_unpublished(&mut source)
                    .map_err(|_| BranchError::UnexpectedResponse)?;
            }
        }
        Ok(())
    }
}

pub(super) fn unverified(
    document: &Document,
    operation: &Operation,
    model_free_base: bool,
) -> bool {
    // A deleted model can leave its ID available to an unrelated clip. Looking
    // at live bytes alone cannot establish what the proposal originally edited.
    let edit = operation.edit();
    let targets_clip = matches!(edit.incident_subject(), IncidentSubject::Clip(_))
        || matches!(
            edit,
            Operation::OverwriteMove { .. }
                | Operation::LinkClips { .. }
                | Operation::UnlinkClips { .. }
                | Operation::BreakComposite { .. }
                | Operation::MakeComposite { .. }
                | Operation::PasteClips { .. }
                | Operation::AddCompositeClip { .. }
                | Operation::RemoveComposite { .. }
                | Operation::ThreePointEdit { .. }
                | Operation::PatchedThreePointEdit { .. }
                | Operation::RippleInsertGap { .. }
                | Operation::RemoveTrack { .. }
        );
    (!model_free_base && targets_clip) || !inputs(document, operation).is_empty()
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ModelInput<'a> {
    clip: Option<ClipId>,
    model: ModelAssetId,
    camera: Option<&'a ModelCamera>,
    screen: Option<(CompositeId, &'a str)>,
    // The same identity as the model store and history grant. Paths and
    // display names are provenance and need not match.
    bytes: Option<(&'a str, u64)>,
}

fn binding<'a>(
    document: &'a Document,
    clip: Option<&'a Clip>,
    model: ModelAssetId,
) -> ModelInput<'a> {
    ModelInput {
        clip: clip.map(|clip| clip.id),
        model,
        camera: clip.and_then(|clip| clip.content.model_camera()),
        screen: clip
            .and_then(|clip| clip.content.model_screen())
            .map(|screen| (screen.shot, screen.part.as_str())),
        bytes: document
            .model_asset(model)
            .map(|asset| (asset.sha256.as_str(), asset.byte_len)),
    }
}

/// A parent edit or cut can change what carries a model without editing the
/// model itself. Inspect the links Core rewrote and the layers they carry.
/// Unchanged siblings and layers on the untouched side stay independent.
pub(super) fn advance<'a>(
    document: &'a mut Document,
    operation: &Operation,
) -> Option<BTreeSet<ModelInput<'a>>> {
    let mut previous = std::collections::BTreeMap::new();
    if !document.model_assets.is_empty() {
        for clip in document.every_clip() {
            if let Some(&link) = clip.parent.as_deref() {
                previous.insert(clip.id, link);
                if let Some(parent) = link.clip {
                    // Keep the root even if it follows nothing yet. Its own
                    // link, if present, wins regardless of track order.
                    previous.entry(parent).or_default();
                }
            }
        }
    }
    operation.apply_to_unpublished(document).ok()?;
    let mut moved = BTreeSet::new();
    if !previous.is_empty() {
        let changed: BTreeSet<_> = document
            .every_clip()
            .filter(|clip| {
                previous.get(&clip.id).is_some_and(|link| {
                    *link != clip.parent.as_deref().copied().unwrap_or_default()
                })
            })
            .map(|clip| clip.id)
            .collect();
        if !changed.is_empty() {
            let children = document
                .every_clip()
                .filter(|clip| {
                    // The first changed link in a chain is reachable through
                    // the old links, including when its new parent is absent.
                    std::iter::successors(Some(clip.id), |id| previous.get(id)?.clip)
                        .take(kinewright_core::PARENT_DEPTH_MAX + 1)
                        .any(|id| changed.contains(&id))
                })
                .collect();
            visit_sources(document, children, vec![], vec![], |clip, model| {
                moved.insert(binding(document, clip, model));
            });
        }
    }
    Some(moved)
}

fn inputs<'a>(document: &'a Document, operation: &'a Operation) -> BTreeSet<ModelInput<'a>> {
    let mut result = BTreeSet::new();
    let mut bind = |clip, model| {
        result.insert(binding(document, clip, model));
    };

    // Core names the primary clip of each clip operation. Include secondary
    // inputs, whole selections, payloads and the shots they actually show.
    let edit = operation.edit();
    let mut ids = BTreeSet::new();
    let mut clips = Vec::new();
    let mut shots = Vec::new();
    let mut tracks = Vec::new();
    if let IncidentSubject::Clip(id) = edit.incident_subject() {
        ids.insert(id);
    }
    match edit {
        Operation::AddModelClip { model_asset, .. }
        | Operation::RemoveModelAsset { model_asset } => bind(None, *model_asset),
        Operation::AddModelAsset { asset } | Operation::UpdateModelAsset { asset } => {
            bind(None, asset.id);
        }
        Operation::CopyClipAttributes { from_clip, .. } => ids.extend([*from_clip]),
        Operation::RollEdit { right_clip, .. } => ids.extend([*right_clip]),
        Operation::SetClipParent { parent, .. } => ids.extend(parent),
        Operation::OverwriteMove { moves } => ids.extend(moves.iter().map(|m| m.clip)),
        Operation::LinkClips { clips }
        | Operation::UnlinkClips { clips }
        | Operation::BreakComposite { clips }
        | Operation::MakeComposite { clips, .. } => ids.extend(clips),
        Operation::PasteClips {
            clips: pasted,
            remove,
            ..
        } => {
            ids.extend(remove);
            clips.extend(pasted.iter().map(|p| &p.clip));
        }
        Operation::AddCompositeClip { composite, .. }
        | Operation::RemoveComposite { composite } => shots.push(*composite),
        Operation::SetModelScreen {
            screen: Some(screen),
            ..
        } => shots.push(screen.shot),
        Operation::RemoveTrack { track }
        | Operation::SetClipTrackMatte {
            matte: Some(kinewright_core::TrackMatte { track, .. }),
            ..
        } => tracks.push(*track),
        _ => {}
    }

    if !document.model_assets.is_empty() {
        ids.extend(operation.indirect_span_edits(document));
    }
    if !ids.is_empty() {
        clips.extend(document.every_clip().filter(|clip| ids.contains(&clip.id)));
    }
    visit_sources(document, clips, shots, tracks, bind);
    result
}

fn visit_sources<'a>(
    document: &'a Document,
    mut clips: Vec<&'a Clip>,
    mut shots: Vec<CompositeId>,
    mut tracks: Vec<kinewright_core::TrackId>,
    mut bind: impl FnMut(Option<&'a Clip>, ModelAssetId),
) {
    let mut visited_tracks = BTreeSet::new();
    let mut visited_shots = BTreeSet::new();
    let mut parents = BTreeSet::new();
    loop {
        if let Some(clip) = clips.pop() {
            if let Some(model) = clip.content.model_asset() {
                bind(Some(clip), model);
            }
            shots.extend(clip.content.pictured_shot());
            tracks.extend(clip.track_matte.map(|matte| matte.track));
            if let Some(id) = clip.parent.as_ref().and_then(|link| link.clip)
                && parents.insert(id)
            {
                clips.extend(document.every_clip().find(|parent| parent.id == id));
            }
        } else if let Some(track) = tracks.pop() {
            if visited_tracks.insert(track)
                && let Some(source) = document.every_track().find(|other| other.id == track)
            {
                clips.extend(&source.clips);
            }
        } else if let Some(shot) = shots.pop() {
            if visited_shots.insert(shot)
                && let Some(timeline) = document.composite_timeline(shot)
            {
                clips.extend(timeline.tracks.iter().flat_map(|track| &track.clips));
            }
        } else {
            break;
        }
    }
}
