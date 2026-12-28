//! One explicit choice on a saved branch. Coverage describes source frames in
//! the saved placement. Speech provenance and audible playback remain unknown.
use crate::{
    bundle::{BundleError, ProjectBundle},
    bundle_records::{BranchCheckpoint, ObjectRef, OccurrenceId, RecordKind},
    operation_history::{OwnerBoundary, Role},
    owned_inputs::{OwnedInputEntry, OwnedInputManifest},
    receipts::{CommandDigest, CommandEnvelope, CommandReceipt, ReceiptResult},
    storage_budget::{StorageLimits, StorageReservation},
    store::{BundleRecord, ProjectStore, record_sealed},
    studio_records::{MetadataEnvelope, MetadataResult, bounded, kind, schema},
    studio_store::{ValidatedMetadataUpdate, record},
};
use kinewright_core::{
    AssetTranscript, Clip, ClipId, MediaAsset, TimeCode,
    script_takes::{Recording, ScriptFormat, SearchLimits, TakeSearch, parse_script},
};
use serde::{Deserialize, Serialize};
use std::ops::Range;

pub(crate) const PAGE_BYTES: u64 = 64 << 10;
const PROJECT_BYTES: u64 = 32 << 20;
const SEARCH_BYTES: u64 = 8 << 20;

/// Word ordinals are zero-based and half-open in this exact transcript.
/// No occurrence, score or verification result is accepted from the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RememberReading {
    pub expected_root_generation: u64,
    pub expected_checkpoint: ObjectRef,
    pub clip: ClipId,
    pub script: String,
    pub transcript: AssetTranscript,
    pub words: Range<usize>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadingCoverage {
    Covered,
    WordsCut,
    OccurrenceMissing,
    SourceChanged,
    UnsupportedPlacement,
}

pub struct ReadingCheck {
    pub checkpoint: ObjectRef,
    pub take_map: ObjectRef,
    pub evidence: ObjectRef,
    pub choice: StorageReservation<RememberReading>,
    pub occurrence: OccurrenceId,
    pub word_frames: Range<TimeCode>,
    pub coverage: ReadingCoverage,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TakeMap {
    version: u32,
    pub(crate) envelope: MetadataEnvelope,
    command_digest: CommandDigest,
    pub(crate) evidence: ObjectRef,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TakeEvidence {
    version: u32,
    pub(crate) choice: RememberReading,
}

impl TakeMap {
    pub(crate) fn verify_choice(
        &self,
        choice: &RememberReading,
        original: &BranchCheckpoint,
    ) -> Result<u64, BundleError> {
        choice.verify_checkpoint(&self.envelope, original)?;
        if choice
            .receipt_envelope(&self.envelope, PAGE_BYTES)?
            .digest()?
            != self.command_digest
        {
            return Err(BundleError::Corrupt("reading command digest".into()));
        }
        choice
            .expected_root_generation
            .checked_add(1)
            .ok_or_else(|| BundleError::Corrupt("reading generation".into()))
    }

    pub(crate) fn verify_receipt(
        &self,
        receipt: &CommandReceipt,
        generation: u64,
    ) -> Result<(), BundleError> {
        let envelope = &self.envelope;
        if receipt.id != envelope.id
            || receipt.project_id != envelope.project_id
            || receipt.expected_head != envelope.expected_head
            || receipt.target_branch != envelope.target_branch
            || receipt.original_epoch != envelope.owner_epoch
            || Some(&receipt.head_id) == envelope.expected_head.as_ref()
            || receipt.generation != generation
            || receipt.digest != self.command_digest
        {
            return Err(BundleError::Corrupt("reading command binding".into()));
        }
        Ok(())
    }
}

record!(
    TakeMap,
    TakeMap,
    |map: &TakeMap| vec![map.evidence.clone()],
    |map: &TakeMap, _: &StorageLimits| {
        schema(map.version)?;
        map.envelope.id.issuer.validate()?;
        if map.envelope.id.sequence == 0 {
            return Err(BundleError::Corrupt("reading command sequence".into()));
        }
        kind(&map.evidence, RecordKind::TakeEvidence)?;
        bounded(map, PAGE_BYTES)
    }
);
record!(
    TakeEvidence,
    TakeEvidence,
    |e: &TakeEvidence| vec![e.choice.expected_checkpoint.clone()],
    |e: &TakeEvidence, _: &StorageLimits| {
        schema(e.version)?;
        e.choice.validate()?;
        bounded(e, PAGE_BYTES)
    }
);

pub(crate) fn validate_inventory(objects: &[ObjectRef]) -> Result<(), BundleError> {
    let mut remaining = PROJECT_BYTES;
    for object in objects {
        if matches!(
            object.record_kind,
            RecordKind::TakeMap | RecordKind::TakeEvidence
        ) {
            remaining = remaining
                .checked_sub(object.byte_length)
                .filter(|_| object.byte_length <= PAGE_BYTES)
                .ok_or(BundleError::Capacity("take choice evidence"))?;
        }
    }
    Ok(())
}

impl RememberReading {
    pub(crate) fn command(
        &self,
        envelope: &MetadataEnvelope,
        store: &ProjectStore,
    ) -> Result<CommandEnvelope, BundleError> {
        let _scratch = store.reserve_read(0, PAGE_BYTES * 2, false)?;
        self.receipt_envelope(envelope, store.limits().command_bytes)
    }

    pub(crate) fn receipt_envelope(
        &self,
        envelope: &MetadataEnvelope,
        limit: u64,
    ) -> Result<CommandEnvelope, BundleError> {
        let payload = ("kinewright/remember-reading/v1", self);
        bounded(&payload, PAGE_BYTES.min(limit))?;
        envelope.payload_envelope(&payload)
    }

    fn verify_checkpoint(
        &self,
        envelope: &MetadataEnvelope,
        checkpoint: &BranchCheckpoint,
    ) -> Result<(), BundleError> {
        if checkpoint.role != Role::Ordinary
            || checkpoint.stream.is_some()
            || checkpoint.take_map_revision_ref.is_some()
            || checkpoint.generation > self.expected_root_generation
            || checkpoint.branch_id != envelope.target_branch
            || Some(&checkpoint.head_id) != envelope.expected_head.as_ref()
        {
            return Err(BundleError::HistoryChanged);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), BundleError> {
        kind(&self.expected_checkpoint, RecordKind::BranchCheckpoint)?;
        if self.reason.len() > 256
            || self.transcript.words.len() > 512
            || self
                .transcript
                .words
                .iter()
                .fold(self.script.len(), |n, w| n.saturating_add(w.text.len()))
                > 4096
        {
            return Err(BundleError::Capacity("reading search input"));
        }
        if self.reason.trim().is_empty()
            || self.words.is_empty()
            || self.words.end > self.transcript.words.len()
        {
            return Err(BundleError::Identity("reading choice".into()));
        }
        Ok(())
    }

    fn match_words(&self, asset: &MediaAsset) -> Result<Range<TimeCode>, BundleError> {
        let transcript = &self.transcript;
        if asset.id != transcript.asset
            || asset.fps != transcript.source_fps
            || asset.source_fingerprint.content_sha256.as_ref() != Some(&transcript.content_sha256)
        {
            return Err(BundleError::Identity("transcript source".into()));
        }
        // The recognizer floors starts and ceils ends. As in TakeSearch,
        // adjacent words can meet inside the same source frame.
        if transcript.words.iter().any(|word| {
            word.text.trim().is_empty()
                || word.source_start < TimeCode::ZERO
                || word.source_start >= word.source_end
                || word.source_end > asset.duration
        }) || transcript.words.windows(2).any(|pair| {
            let (left, right) = (&pair[0], &pair[1]);
            left.source_start > right.source_start
                || left.source_end > right.source_end
                || left.source_end.0 > right.source_start.0.saturating_add(1)
        }) {
            return Err(BundleError::Unsupported("transcript word timing".into()));
        }
        let script = parse_script(&self.script, ScriptFormat::PlainText, &[])
            .map_err(|e| BundleError::Unsupported(e.to_string()))?;
        if script.lines.len() != 1 || !script.lines[0].unclear.is_empty() || !script.cues.is_empty()
        {
            return Err(BundleError::Unsupported(
                "expected one clear script line".into(),
            ));
        }
        let search = TakeSearch::new(
            &script,
            vec![Recording {
                transcript,
                duration: asset.duration,
            }],
            SearchLimits {
                comparisons: 250_000,
                takes: 512,
            },
        )
        .map_err(|e| BundleError::Unsupported(e.to_string()))?;
        let line = &search.lines()[0];
        if !line.complete {
            return Err(BundleError::Capacity("reading search incomplete"));
        }
        let take = line
            .takes
            .iter()
            .find(|t| t.is_clean() && t.words == self.words)
            .ok_or_else(|| BundleError::Identity("unmatched reading".into()))?;
        let facts = search.facts(0, take);
        if facts.uncertain_timing {
            return Err(BundleError::Unsupported("uncertain reading timing".into()));
        }
        Ok(facts.words)
    }
}

fn source_entry<'a>(
    manifest: &'a OwnedInputManifest,
    asset: &MediaAsset,
) -> Result<&'a OwnedInputEntry, BundleError> {
    let mut sources = manifest
        .entries
        .iter()
        .filter(|entry| entry.matches_media_asset(asset));
    let entry = sources
        .next()
        .ok_or_else(|| BundleError::Identity("reading source".into()))?;
    if sources.next().is_some() || entry.media_interpretation()?.audio.is_none() {
        return Err(BundleError::Unsupported(
            "ambiguous or silent reading source".into(),
        ));
    }
    Ok(entry)
}

fn placement(clip: &Clip, frames: &Range<TimeCode>) -> ReadingCoverage {
    if !clip.content.is_media()
        || clip.picture_only
        || !clip.enabled
        || clip.enabled_curve.is_some()
        || clip.speed_percent != 100
        || clip.time_remap.is_some()
    {
        ReadingCoverage::UnsupportedPlacement
    } else if clip.source_range.start > frames.start || clip.source_range.end < frames.end {
        ReadingCoverage::WordsCut
    } else {
        ReadingCoverage::Covered
    }
}

struct Original {
    occurrence: OccurrenceId,
    entry: String,
    frames: Range<TimeCode>,
}

impl ProjectBundle {
    fn original_reading(
        &self,
        envelope: &MetadataEnvelope,
        choice: &RememberReading,
    ) -> Result<Original, BundleError> {
        choice.validate()?;
        let checkpoint = self
            .store
            .read_record::<BranchCheckpoint>(&choice.expected_checkpoint)?;
        choice.verify_checkpoint(envelope, &checkpoint)?;
        let reader = checkpoint
            .open(&self.store, self.history_pool())?
            .into_reader()?;
        let depth = reader.history().undo().len();
        let boundary = reader.into_boundary(depth)?;
        let clip = boundary
            .document()
            .clip(choice.clip)
            .ok_or(BundleError::HistoryChanged)?;
        let asset = boundary
            .document()
            .asset(clip.asset)
            .ok_or(BundleError::HistoryChanged)?;
        let occurrence = boundary
            .lineage()
            .occurrences
            .get(&choice.clip)
            .ok_or(BundleError::HistoryChanged)?;
        let inputs = self
            .store
            .read_input_manifest(&checkpoint.input_manifest_ref)?;
        let source = source_entry(&inputs, asset)?;
        let _scratch = self.store.reserve_read(0, SEARCH_BYTES, false)?;
        let frames = choice.match_words(asset)?;
        if placement(clip, &frames) != ReadingCoverage::Covered {
            return Err(BundleError::Unsupported(
                "reading outside supported placement".into(),
            ));
        }
        self.store
            .certify_media_entry_until_deadline(source, None)?
            .verify_unchanged()?;
        Ok(Original {
            occurrence: occurrence.clone(),
            entry: source.entry_id.clone(),
            frames,
        })
    }

    pub(crate) fn stage_reading(
        &mut self,
        envelope: &MetadataEnvelope,
        choice: &RememberReading,
        command_digest: CommandDigest,
    ) -> Result<(ValidatedMetadataUpdate, MetadataResult), BundleError> {
        if self.checkpoint_reference(&self.manual_branch_id)? != choice.expected_checkpoint {
            return Err(BundleError::HistoryChanged);
        }
        self.original_reading(envelope, choice)?;
        let _scratch = self.store.reserve(0, PAGE_BYTES * 2, false)?;
        let evidence = self.store.admit_record(&TakeEvidence {
            version: 1,
            choice: choice.clone(),
        })?;
        let map = self.store.admit_record(&TakeMap {
            version: 1,
            envelope: envelope.clone(),
            command_digest,
            evidence: evidence.reference.clone(),
        })?;
        let result = MetadataResult::Reading(map.reference.clone());
        Ok((
            ValidatedMetadataUpdate {
                take_map: Some(map.reference.clone()),
                seals: vec![evidence, map],
                ..Default::default()
            },
            result,
        ))
    }

    pub(crate) fn saved_reading(&self) -> Result<Option<ReadingCheck>, BundleError> {
        let _reading = crate::run_admission::reading(&self.store);
        if self.unsettled || self.pending_command.is_some() {
            return Err(BundleError::Unsettled);
        }
        let checkpoint = self.checkpoint(self.manual_branch_id())?;
        let Some(reference) = &checkpoint.take_map_revision_ref else {
            return Ok(None);
        };
        let map = self.store.read_record::<TakeMap>(reference)?;
        let evidence = self.store.read_record::<TakeEvidence>(&map.evidence)?;
        let choice = evidence.map(|e| e.choice);
        let envelope = &map.envelope;
        let _scratch = self.store.reserve_read(0, PAGE_BYTES * 2, false)?;
        if (envelope.project_id != self.project_id
            && !self.origin_project_ids.contains(&envelope.project_id))
            || choice.receipt_envelope(envelope, PAGE_BYTES)?.digest()? != map.command_digest
        {
            return Err(BundleError::Corrupt("reading origin or digest".into()));
        }
        // An acknowledged issuer and all its receipts can be compacted together.
        // The branch still owns the original command binding and evidence.
        let receipt = self
            .receipts
            .detailed
            .iter()
            .chain(&self.receipts.retired)
            .find(|r| r.id == envelope.id);
        if let Some(receipt) = receipt {
            let expected = ReceiptResult::Metadata {
                result: MetadataResult::Reading(reference.clone()),
            };
            if receipt.digest != map.command_digest || receipt.result != expected {
                return Err(BundleError::Corrupt("reading receipt mismatch".into()));
            }
        } else if self.issuers.contains_key(&envelope.id.issuer) {
            return Err(BundleError::Corrupt("missing reading receipt".into()));
        }
        let original = self.original_reading(envelope, &choice)?;
        let boundary = self.branch_lineage(self.manual_branch_id())?;
        let coverage = self.reading_coverage(checkpoint, &boundary, &choice, &original)?;
        Ok(Some(ReadingCheck {
            checkpoint: self.checkpoint_reference(self.manual_branch_id())?,
            take_map: reference.clone(),
            evidence: map.evidence.clone(),
            choice,
            occurrence: original.occurrence,
            word_frames: original.frames,
            coverage,
        }))
    }

    fn reading_coverage(
        &self,
        checkpoint: &BranchCheckpoint,
        boundary: &OwnerBoundary,
        choice: &RememberReading,
        original: &Original,
    ) -> Result<ReadingCoverage, BundleError> {
        if boundary.lineage().occurrences.get(&choice.clip) != Some(&original.occurrence) {
            return Ok(ReadingCoverage::OccurrenceMissing);
        }
        let Some(clip) = boundary.document().clip(choice.clip) else {
            return Ok(ReadingCoverage::UnsupportedPlacement);
        };
        if clip.asset != choice.transcript.asset {
            return Ok(ReadingCoverage::SourceChanged);
        }
        let asset = boundary
            .document()
            .asset(clip.asset)
            .ok_or(BundleError::HistoryChanged)?;
        let inputs = self
            .store
            .read_input_manifest(&checkpoint.input_manifest_ref)?;
        match source_entry(&inputs, asset) {
            Ok(source) if source.entry_id == original.entry => {}
            Ok(_) | Err(BundleError::Identity(_) | BundleError::Unsupported(_)) => {
                return Ok(ReadingCoverage::SourceChanged);
            }
            Err(error) => return Err(error),
        }
        Ok(placement(clip, &original.frames))
    }
}
