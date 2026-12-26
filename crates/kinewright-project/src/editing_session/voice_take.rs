//! A generated cut enters the same certified store as an imported recording.
use super::{BundleError, Ja1EditingSession, owned_media};
use crate::{
    bundle::operation_error, operation_inputs::ManualInputs, owned_inputs::PreparedOwnedMedia,
};
use kinewright_core::{
    AUDIO_EDIT_RATE, AssetId, AttachmentState, AudioEdit, ClipId, Command, CompositeId, Document,
    JournalCommand, MediaAsset, MediaKind, MediaSourceFingerprint, Operation, TimelineRevision,
};
use serde::{Deserialize, Serialize};
use std::{ops::Range, path::Path};

/// The exact cut read by the isolation worker, in original 48 kHz stereo frames.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakeTarget {
    pub revision: TimelineRevision,
    pub timeline: CompositeId,
    pub clip: ClipId,
    pub source: AssetId,
    pub frames: Range<u64>,
    pub fingerprint: MediaSourceFingerprint,
}

impl VoiceTakeTarget {
    fn recording<'a>(&self, document: &'a Document) -> Result<&'a MediaAsset, BundleError> {
        let clip = document
            .timelines()
            .filter(|timeline| timeline.id == self.timeline)
            .flat_map(|timeline| timeline.tracks)
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == self.clip)
            .ok_or(BundleError::HistoryChanged)?;
        if clip.asset != self.source
            || clip
                .sample_audio()
                .is_none_or(|audio| audio.source != self.frames)
        {
            return Err(BundleError::HistoryChanged);
        }
        document
            .asset(self.source)
            .filter(|asset| asset.source_fingerprint == self.fingerprint)
            .ok_or(BundleError::HistoryChanged)
    }

    fn length(&self) -> Result<u64, BundleError> {
        self.frames
            .end
            .checked_sub(self.frames.start)
            .filter(|length| (4_800..=1_440_000).contains(length))
            .ok_or_else(|| BundleError::Unsupported("voice take length".into()))
    }

    /// Submit the whole batch at the root, guarded by this target's revision.
    pub fn operations(
        &self,
        document: &Document,
        take: &MediaAsset,
    ) -> Result<Vec<Operation>, BundleError> {
        self.recording(document)?;
        let decoded_frames = self.length()?;
        if document.asset(take.id).is_some()
            || take.kind != MediaKind::Audio
            || take.source_fingerprint.byte_len != Some(44 + decoded_frames * 8)
            || take.source_fingerprint.content_sha256.is_none()
        {
            return Err(BundleError::Identity("voice take asset".into()));
        }
        Ok(vec![
            Operation::AddAsset {
                asset: take.clone(),
            },
            Operation::EditSampleAudio {
                clip: self.clip,
                edit: AudioEdit::ReplaceTake {
                    asset: take.id,
                    decoded_frames,
                },
            }
            .inside(self.timeline),
        ])
    }
}

// Accept exactly the float stereo file written by kinewright_media::voice_take::wav.
// Reject extra chunks and partial frames before reserving or probing any owned bytes.
fn check_wav(wav: &[u8], frames: u64) -> Result<(), BundleError> {
    let bytes = u32::try_from(frames * 8).map_err(|_| BundleError::Capacity("voice take bytes"))?;
    if wav.len() as u64 != 44 + u64::from(bytes)
        || &wav[..4] != b"RIFF"
        || wav[4..8] != (36 + bytes).to_le_bytes()
        || &wav[8..16] != b"WAVEfmt "
        || wav[16..20] != 16_u32.to_le_bytes()
        || wav[20..22] != 3_u16.to_le_bytes()
        || wav[22..24] != 2_u16.to_le_bytes()
        || wav[24..28] != AUDIO_EDIT_RATE.to_le_bytes()
        || wav[28..32] != (AUDIO_EDIT_RATE * 8).to_le_bytes()
        || wav[32..34] != 8_u16.to_le_bytes()
        || wav[34..36] != 32_u16.to_le_bytes()
        || &wav[36..40] != b"data"
        || wav[40..44] != bytes.to_le_bytes()
        || !wav[44..]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&sample| (-1.0..=1.0).contains(&f32::from_le_bytes(sample)))
    {
        return Err(BundleError::Unsupported("invalid voice take WAV".into()));
    }
    Ok(())
}

impl Ja1EditingSession {
    /// Stage a take for a saved writer. Keep the result pinned through manual lease issuance.
    pub fn prepare_voice_take(
        &mut self,
        target: &VoiceTakeTarget,
        wav: &[u8],
    ) -> Result<PreparedOwnedMedia, BundleError> {
        self.stage_voice_take(target, wav)
            .map(|(prepared, _)| prepared)
    }

    fn stage_voice_take(
        &mut self,
        target: &VoiceTakeTarget,
        mut wav: &[u8],
    ) -> Result<(PreparedOwnedMedia, Vec<Operation>), BundleError> {
        self.require_media_admission()?;
        let change = self.core.change_id().map_err(operation_error)?;
        if self.active_bundle()?.root().is_none()
            || self.core.attachment_state().map_err(operation_error)? != AttachmentState::Live
            || change.revision != target.revision
        {
            return Err(BundleError::HistoryChanged);
        }
        let document = self.current_document()?;
        let asset = target.recording(&document)?;
        check_wav(wav, target.length()?)?;
        let id = owned_media::next_asset_id(&document)?;
        let inputs = self.inputs.clone();
        let source = {
            let manifest = self.store()?.read_input_manifest(&inputs)?;
            self.lease_media(&inputs, &manifest, asset)?
        };
        let digest = kinewright_media::sha256_bytes(wav);
        let locator = Path::new("studio/voice").join(format!("{digest}.wav"));
        let store = self.active_bundle_mut()?.store_mut()?;
        let mut prepared = owned_media::prepare(store, &inputs, |store| {
            let length = wav.len() as u64;
            store.import_media(&mut wav, length, id, &locator, None)
        })?;
        prepared.asset.name = format!("Isolated voice · {}", &digest[..10]);
        let operations = target.operations(&document, &prepared.asset)?;
        ManualInputs::read(store, &prepared.inputs_ref)?.check(&operations)?;
        self.core
            .preview_command(Command::DoBatch(operations.clone()))
            .map_err(operation_error)?;
        source.verify_certification_current()?;
        if self.core.change_id().map_err(operation_error)? != change {
            return Err(BundleError::HistoryChanged);
        }
        Ok((prepared, operations))
    }

    /// Publish the asset and replacement as one undo step on the local saved writer.
    pub fn apply_voice_take(
        &mut self,
        target: &VoiceTakeTarget,
        wav: &[u8],
    ) -> Result<(), BundleError> {
        let bundle = self.active_bundle()?;
        let checkpoint = bundle.checkpoint(bundle.manual_branch_id())?;
        let change = self.core.change_id().map_err(operation_error)?;
        if change.revision != target.revision || checkpoint.input_manifest_ref != self.inputs {
            return Err(BundleError::HistoryChanged);
        }
        // The journal publisher freezes the saved position and revision. Refuse
        // pending edits before probing the take or issuing durable authority.
        if checkpoint.position != change.position || checkpoint.revision != change.revision {
            return Err(BundleError::Unsupported(
                "Save changes before applying the voice take.".into(),
            ));
        }
        let (prepared, operations) = self.stage_voice_take(target, wav)?;
        self.publish_saved_media(
            &prepared,
            JournalCommand::DoBatch(operations),
            Some(target.revision),
        )?;
        self.record_media_save()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
