//! Operation arguments contain project-local IDs. A selection can omit the
//! import that assigned one, or replay against a different import at that ID.

use kinewright_core::{ClipContent, ClipId, ModelAssetId};

use super::{BTreeSet, BranchComparison, BranchError, Document, IncidentSubject, Operation};

impl BranchComparison {
    /// Check a selection against the document it will be replayed on, including
    /// any edits left on a branch after a partial cherry-pick.
    ///
    /// # Errors
    /// Refuses invalid indices or a change to the model bytes an edit depends on.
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
                if index + 1 == last || op.apply_to_unpublished(&mut target).is_err() {
                    break;
                }
            }
            op.apply_to_unpublished(&mut source)
                .map_err(|_| BranchError::UnexpectedResponse)?;
        }
        Ok(())
    }
}

pub(super) fn depends_on_model(document: &Document, operation: &Operation) -> bool {
    !inputs(document, operation).is_empty()
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ModelInput<'a> {
    clip: Option<ClipId>,
    model: ModelAssetId,
    // The same identity as the model store and history grant. Paths and
    // display names are provenance and need not match.
    bytes: Option<(&'a str, u64)>,
}

fn inputs<'a>(document: &'a Document, operation: &Operation) -> BTreeSet<ModelInput<'a>> {
    let mut result = BTreeSet::new();
    let mut bind = |clip, model| {
        result.insert(ModelInput {
            clip,
            model,
            bytes: document
                .model_asset(model)
                .map(|asset| (asset.sha256.as_str(), asset.byte_len)),
        });
    };

    // Core names the primary clip of each clip operation. Include secondary
    // inputs, whole selections, payloads and the shots they actually show.
    let edit = operation.edit();
    let mut ids = BTreeSet::new();
    let mut clips = Vec::new();
    let mut shots = Vec::new();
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
        Operation::RemoveTrack { track }
        | Operation::SetClipTrackMatte {
            matte: Some(kinewright_core::TrackMatte { track, .. }),
            ..
        } => {
            if let Some(track) = document.every_track().find(|t| t.id == *track) {
                clips.extend(&track.clips);
            }
        }
        _ => {}
    }

    if !ids.is_empty() {
        clips.extend(document.every_clip().filter(|clip| ids.contains(&clip.id)));
    }
    let mut seen = BTreeSet::new();
    loop {
        for clip in clips.drain(..) {
            match clip.content {
                ClipContent::Model(id) => bind(Some(clip.id), id),
                ClipContent::Composite(id) => shots.push(id),
                _ => {}
            }
        }
        let Some(shot) = shots.pop() else { break };
        if seen.insert(shot)
            && let Some(timeline) = document.composite_timeline(shot)
        {
            clips.extend(timeline.tracks.iter().flat_map(|track| &track.clips));
        }
    }
    result
}
