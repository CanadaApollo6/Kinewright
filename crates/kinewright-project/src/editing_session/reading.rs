use super::{BundleError, Ja1EditingSession};
use crate::{
    bundle::operation_error,
    receipts::ReceiptLookup,
    studio_records::MetadataEnvelope,
    take_choice::{PAGE_BYTES, ReadingCheck, RememberReading},
};

impl Ja1EditingSession {
    /// Record a single choice against the local editor's exact saved cut.
    pub fn remember_reading(
        &mut self,
        envelope: &MetadataEnvelope,
        choice: &RememberReading,
    ) -> Result<ReceiptLookup, BundleError> {
        self.require_local_writer()?;
        let bundle = self.active_bundle()?;
        if envelope.project_id != *bundle.project_id()
            || bundle
                .issuers
                .get(&envelope.id.issuer)
                .is_none_or(|issuer| issuer.metadata_subject.as_deref() != Some("local-editor"))
        {
            return Err(BundleError::Identity("reading issuer or project".into()));
        }
        let _reading = crate::run_admission::reading(&bundle.store);
        let lookup = {
            let _scratch =
                bundle
                    .store
                    .reserve_copy_read(0, PAGE_BYTES * 2, false, bundle.unsettled)?;
            bundle.receipt_lookup(
                &choice.receipt_envelope(envelope, bundle.store.limits().command_bytes)?,
            )?
        };
        if lookup != ReceiptLookup::Absent {
            return Ok(lookup);
        }
        self.require_media_admission()?;
        if self.has_unresolved_publication()
            || self.pending_media.is_some()
            || self.pending_copy_cut.is_some()
            || self.pending_candidate.is_some()
            || self.dirty()?
            || self.core.attachment_state().map_err(operation_error)?
                != kinewright_core::AttachmentState::Live
        {
            return Err(BundleError::Unsettled);
        }
        let cut = self.attachment.freeze().map_err(operation_error)?;
        let result = (|| {
            let bundle = self.active_bundle()?;
            let checkpoint = bundle.checkpoint(bundle.manual_branch_id())?;
            if cut.identity() != checkpoint.identity
                || cut.change().position != checkpoint.position
                || self.inputs != checkpoint.input_manifest_ref
            {
                return Err(BundleError::HistoryChanged);
            }
            self.active_bundle_mut()?.publish_reading(envelope, choice)
        })();
        self.attachment.resume(&cut).map_err(operation_error)?;
        result
    }

    /// Compare the original occurrence with the acknowledged manual checkpoint.
    /// Unsaved edits are outside this result.
    pub fn check_reading(&self) -> Result<Option<ReadingCheck>, BundleError> {
        self.active_bundle()?.saved_reading()
    }
}
