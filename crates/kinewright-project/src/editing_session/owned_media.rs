use super::{BundleError, Ja1EditingSession};
use crate::{
    bundle::BundleSaveReport,
    bundle_records::ObjectRef,
    operation_protocol::Lease as ManualLease,
    owned_inputs::{OwnedInputEntry, OwnedInputManifest, PreparedOwnedMedia},
    store::{ProjectStore, SealedObject},
};
use kinewright_core::{AssetId, Command, Event, Operation};
use std::path::Path;

impl Ja1EditingSession {
    #[must_use]
    pub fn current_inputs_ref(&self) -> &ObjectRef {
        &self.inputs
    }

    pub fn prepare_media_interpretation(
        &mut self,
        asset: &kinewright_core::MediaAsset,
    ) -> Result<PreparedOwnedMedia, BundleError> {
        if self.destination.is_some() {
            self.require_local_writer()?;
        } else if self.host_retention_lost {
            return Err(BundleError::HistoryChanged);
        }
        if self.prepared.is_some()
            || self.pending_import_source.is_some()
            || self.recovery_save_pending
            || !self.retained_destinations.is_empty()
        {
            return Err(BundleError::Unsettled);
        }
        let document = self.current_document()?;
        let current = document
            .media_pool
            .iter()
            .find(|current| current.id == asset.id)
            .ok_or_else(|| BundleError::Identity("interpretation asset is not installed".into()))?;
        if current.source_fingerprint != asset.source_fingerprint
            || current.kind != asset.kind
            || current.fps != asset.fps
            || current.duration != asset.duration
            || current.resolution != asset.resolution
        {
            return Err(BundleError::Identity(
                "interpretation cannot relink to an unadmitted source".into(),
            ));
        }
        let previous = self.inputs.clone();
        let store = if let Some(destination) = &mut self.destination {
            destination.bundle_mut()?.store_mut()?
        } else {
            self.source
                .as_mut()
                .ok_or(BundleError::HistoryBarrierInvariant)?
                .store_mut()
        };
        store.prepare_media_interpretation(&previous, asset)
    }

    /// The local writer stages colour admission before publishing the matching Core command.
    #[allow(
        clippy::too_many_lines,
        reason = "Saved command publication and unsaved checkpoint installation retain their own atomic boundaries"
    )]
    pub fn apply_owned_media_interpretation(
        &mut self,
        asset: &kinewright_core::MediaAsset,
    ) -> Result<(), BundleError> {
        self.require_local_writer()?;
        let prepared = self.prepare_media_interpretation(asset)?;
        let retained_entry = prepared
            .manifest
            .entries
            .iter()
            .find(|entry| entry.matches_media_asset(asset))
            .ok_or(BundleError::HistoryBarrierInvariant)?
            .clone();
        let store = self.store()?;
        let retained = store.lease_input_for_owner(
            &crate::owned_inputs::OwnedInputRef {
                manifest_ref: prepared.inputs_ref.clone(),
                entry: retained_entry,
            },
            &store.input_owner(),
            Some(&asset.path),
        )?;
        if self.destination.is_none() {
            self.apply_local_input_operation(
                Operation::SetAssetColorDescription {
                    asset: asset.id,
                    color_description: asset.color_description.clone(),
                },
                &prepared.inputs_ref,
            )?;
            self.inputs.clone_from(&prepared.inputs_ref);
            self.input_leases.push(retained);
            return Ok(());
        }
        let core = self.core.clone();
        let revision = self
            .attachment
            .capture()
            .map_err(crate::bundle::operation_error)?
            .change()
            .revision;
        let bundle = self
            .destination
            .as_mut()
            .ok_or_else(|| BundleError::Identity("choose a first-save destination".into()))?
            .bundle_mut()?;
        let issuer = bundle.issue_issuer(&core, &self.inputs, 1)?;
        let envelope = crate::receipts::CommandEnvelope {
            switch: None,
            context: None,
            version: 1,
            action: "edit".into(),
            id: crate::receipts::CommandId {
                issuer,
                sequence: 1,
            },
            project_id: bundle.project_id().clone(),
            target_branch: bundle.manual_branch_id().clone(),
            owner_epoch: bundle.store().owner_epoch(),
            lease: None,
            expected_head: bundle.manual_head().cloned(),
            expected_revision: revision,
            command: Some(kinewright_core::JournalCommand::Do(
                Operation::SetAssetColorDescription {
                    asset: asset.id,
                    color_description: asset.color_description.clone(),
                },
            )),
            comment_text: None,
            comment_strokes: None,
            evidence: vec![],
        };
        crate::bundle_commit::BundleCommit::command(
            bundle,
            &envelope,
            &core,
            &prepared.inputs_ref,
            &[],
        )?;
        self.inputs.clone_from(&prepared.inputs_ref);
        self.input_leases.push(retained);
        Ok(())
    }

    pub fn prepare_owned_media(
        &mut self,
        path: &Path,
        asset_id: AssetId,
    ) -> Result<PreparedOwnedMedia, BundleError> {
        self.prepare_owned_media_with_color(path, asset_id, None)
    }
    pub fn prepare_owned_media_with_color(
        &mut self,
        path: &Path,
        asset_id: AssetId,
        color: Option<kinewright_core::ColorDescription>,
    ) -> Result<PreparedOwnedMedia, BundleError> {
        if self.destination.is_some() {
            self.require_local_writer()?;
        } else if self.host_retention_lost {
            return Err(BundleError::HistoryChanged);
        }
        if self.prepared.is_some()
            || self.pending_import_source.is_some()
            || self.recovery_save_pending
            || !self.retained_destinations.is_empty()
        {
            return Err(BundleError::Unsettled);
        }
        if self
            .current_document()?
            .media_pool
            .iter()
            .any(|asset| asset.id == asset_id)
        {
            return Err(BundleError::Identity("asset ID already exists".into()));
        }
        let previous = self.inputs.clone();
        let store = if let Some(destination) = &mut self.destination {
            destination.bundle_mut()?.store_mut()?
        } else {
            self.source
                .as_mut()
                .ok_or(BundleError::HistoryBarrierInvariant)?
                .store_mut()
        };
        prepare(store, &previous, path, asset_id, color)
    }

    pub fn issue_manual_lease_for_inputs(
        &mut self,
        client: String,
        token: String,
        prepared: &PreparedOwnedMedia,
    ) -> Result<ManualLease, BundleError> {
        self.require_local_writer()?;
        let current = self.manual_checkpoint()?.1.input_manifest_ref;
        crate::bundle_commit::validate_manifest_extension(
            self.store()?,
            &current,
            &prepared.inputs_ref,
        )?;
        if *self.store()?.read_input_manifest(&prepared.inputs_ref)? != prepared.manifest
            || !prepared
                .manifest
                .entries
                .iter()
                .any(|entry| entry.matches_media_asset(&prepared.asset))
        {
            return Err(BundleError::Identity(
                "staged media admission differs".into(),
            ));
        }
        // Issuer publication must retain this extension before the GUI can accept it.
        let previous = std::mem::replace(&mut self.inputs, prepared.inputs_ref.clone());
        let lease = self.issue_manual_lease(client, token);
        if lease.is_err() {
            self.inputs = previous;
        }
        lease
    }

    /// Local source ownership remains in this process even while an unsaved host is attached.
    pub fn import_owned_media(
        &mut self,
        path: &Path,
    ) -> Result<(kinewright_core::MediaAsset, Option<BundleSaveReport>), BundleError> {
        self.import_owned_media_with_color(path, None)
    }
    #[allow(
        clippy::too_many_lines,
        reason = "Admission and rollback stay ordered with the document publication"
    )]
    pub fn import_owned_media_with_color(
        &mut self,
        path: &Path,
        color: Option<kinewright_core::ColorDescription>,
    ) -> Result<(kinewright_core::MediaAsset, Option<BundleSaveReport>), BundleError> {
        if self.destination.is_some() {
            self.require_local_writer()?;
        }
        let next = self
            .current_document()?
            .media_pool
            .iter()
            .map(|asset| asset.id.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(BundleError::Capacity("asset ID overflow"))?;
        // A foreground source replacement consumes a retained attempt. Refuse
        // that fixed admission before accepting any document operation.
        if self.host_attached && self.destination.is_none() {
            self.source
                .as_ref()
                .ok_or(BundleError::HistoryBarrierInvariant)?
                .check_borrowed_source_room()?;
        }
        let prepared = self.prepare_owned_media_with_color(path, AssetId(next), color)?;
        let entry = prepared
            .manifest
            .entries
            .iter()
            .find(|entry| entry.matches_media_asset(&prepared.asset))
            .ok_or(BundleError::HistoryBarrierInvariant)?
            .clone();
        let store = self.store()?;
        let retained = store.lease_input_for_owner(
            &crate::owned_inputs::OwnedInputRef {
                manifest_ref: prepared.inputs_ref.clone(),
                entry,
            },
            &store.input_owner(),
            Some(path),
        )?;
        let operation = Operation::AddAsset {
            asset: prepared.asset.clone(),
        };
        let report = if let Some(destination) = &mut self.destination {
            let core = self.core.clone();
            let bundle = destination.bundle_mut()?;
            let issuer = bundle.issue_issuer(&core, &self.inputs, 1)?;
            let envelope = crate::receipts::CommandEnvelope {
                switch: None,
                context: None,
                version: 1,
                action: "edit".into(),
                id: crate::receipts::CommandId {
                    issuer,
                    sequence: 1,
                },
                project_id: bundle.project_id().clone(),
                target_branch: bundle.manual_branch_id().clone(),
                owner_epoch: bundle.store().owner_epoch(),
                lease: None,
                expected_head: bundle.manual_head().cloned(),
                expected_revision: core
                    .change_id()
                    .map_err(crate::bundle::operation_error)?
                    .revision,
                command: Some(kinewright_core::JournalCommand::Do(operation)),
                comment_text: None,
                comment_strokes: None,
                evidence: vec![],
            };
            crate::bundle_commit::BundleCommit::command(
                bundle,
                &envelope,
                &core,
                &prepared.inputs_ref,
                &[],
            )?;
            Some(bundle.current_save_report()?)
        } else {
            self.apply_local_input_operation(operation, &prepared.inputs_ref)?;
            None
        };
        // Pin the new immutable bytes and publish the local input identity before
        // any fallible host transfer. A failed transfer leaves the accepted edit
        // and its media available for the explicit refresh retry.
        self.inputs = prepared.inputs_ref.clone();
        self.input_leases.push(retained);
        if let Some(report) = &report
            && let Some(association) = &mut self.association
        {
            association.saved = Some(report.history_sha256.clone());
            association.saved_position = Some(report.position);
        }
        if self.host_attached && self.destination.is_none() {
            self.pending_import_source = Some(self.prepare_unsaved_transfer()?);
        }
        Ok((prepared.asset, report))
    }
    pub(super) fn current_document(
        &self,
    ) -> Result<std::sync::Arc<kinewright_core::Document>, BundleError> {
        match self
            .core
            .request(Command::Query(kinewright_core::Query::Document))
            .map_err(crate::bundle::operation_refusal)?
        {
            Event::QueryResult(kinewright_core::QueryResult::Document(document)) => Ok(document),
            _ => Err(BundleError::HistoryChanged),
        }
    }
    fn apply_local_input_operation(
        &mut self,
        operation: Operation,
        inputs: &ObjectRef,
    ) -> Result<(), BundleError> {
        let certificate = crate::operation_inputs::ManualInputs::read(self.store()?, inputs)?;
        certificate.check(std::slice::from_ref(&operation))?;
        let frozen = self
            .core
            .attachment_state()
            .map_err(crate::bundle::operation_error)?
            == kinewright_core::AttachmentState::Frozen;
        if frozen {
            let cut = self.host_cut.as_ref().ok_or(BundleError::HistoryChanged)?;
            self.attachment
                .resume(cut)
                .map_err(crate::bundle::operation_error)?;
        }
        let context = crate::operation_actor::CommandContext {
            creation: crate::operation_history::CreationOrigin {
                branch: self
                    .core
                    .creation_branch()
                    .map_err(crate::bundle::operation_error)?,
                batch: crate::bundle_records::BatchId::fresh()?,
            },
            inputs: vec![inputs.clone()],
            approval: None,
            transition: None,
        };
        let result = self
            .core
            .request_with_context(Command::Do(operation), context)
            .map_err(crate::bundle::operation_refusal);
        if frozen {
            self.host_cut = Some(
                self.attachment
                    .freeze()
                    .map_err(crate::bundle::operation_error)?,
            );
        }
        match result? {
            Event::DocumentChanged { .. } => Ok(()),
            _ => Err(BundleError::HistoryChanged),
        }
    }
    fn prepare_unsaved_transfer(&mut self) -> Result<super::PreparedHostAttachment, BundleError> {
        let history = self
            .core
            .portable_history()
            .map_err(crate::bundle::operation_error)?;
        let source = self
            .source
            .as_mut()
            .ok_or(BundleError::HistoryBarrierInvariant)?;
        let descriptor = source
            .retain_borrowed_source(std::slice::from_ref(&self.inputs), history.encoded_bytes()?)?;
        let admitted = (|| {
            source.ensure_borrowed_snapshot(descriptor.admission_id(), &history)?;
            let service = source.borrowed_source_service(&descriptor)?;
            Ok(super::PreparedHostAttachment {
                named_path: None,
                expected_root_sha256: None,
                project_id: None,
                history,
                inputs: self.inputs.clone(),
                source: Some(descriptor.clone()),
                source_service: Some(service),
            })
        })();
        if admitted.is_err() {
            source.release_unpublished_borrowed_source(descriptor.admission_id());
        }
        admitted
    }

    /// Replace the borrowed manifest only at an explicit GUI-owned foreground boundary.
    pub fn refresh_unsaved_host_source(
        &mut self,
    ) -> Result<super::PreparedHostAttachment, BundleError> {
        if !self.host_attached
            || self.host_retention_lost
            || self.destination.is_some()
            || self.association.is_some()
        {
            return Err(BundleError::HistoryChanged);
        }
        if self.pending_import_source.is_none() {
            self.pending_import_source = Some(self.prepare_unsaved_transfer()?);
        }
        let staged = self
            .pending_import_source
            .as_ref()
            .ok_or(BundleError::HistoryChanged)?;
        let current = self
            .attachment
            .capture()
            .map_err(crate::bundle::operation_error)?;
        if staged.history.identity() != current.identity() || staged.inputs != self.inputs {
            return Err(BundleError::HistoryChanged);
        }
        self.host_source_admission = staged
            .source
            .as_ref()
            .map(|source| source.admission_id().clone());
        self.pending_import_source
            .take()
            .ok_or(BundleError::HistoryBarrierInvariant)
    }
}

fn prepare(
    store: &mut ProjectStore,
    previous: &ObjectRef,
    path: &Path,
    id: AssetId,
    color: Option<kinewright_core::ColorDescription>,
) -> Result<PreparedOwnedMedia, BundleError> {
    let prior = store.read_input_manifest(previous)?;
    let charge = store.reserve(
        0,
        prior
            .decoded_charge()
            .checked_add(8192)
            .ok_or(BundleError::Capacity("staged manifest charge"))?,
        false,
    )?;
    let mut manifest: OwnedInputManifest = (*prior).clone();
    drop(prior);
    if (manifest.project_id.clone(), manifest.session_id.clone()) != store.input_owner() {
        return Err(BundleError::Identity("import manifest owner".into()));
    }
    let (asset, entry, mut pins) = admit_source(store, path, id, color)?;
    if !manifest.entries.contains(&entry) {
        manifest.entries.push(entry);
    }
    manifest.entries.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    let sealed = store.admit_record(&manifest)?;
    let inputs_ref = sealed.reference.clone();
    pins.push(sealed);
    Ok(PreparedOwnedMedia {
        asset,
        inputs_ref,
        manifest,
        _pins: pins,
        _charge: charge,
    })
}

/// Seal one external file in `store`. The file must keep its identity, size and
/// modification time for the whole copy.
pub(super) fn admit_source(
    store: &mut ProjectStore,
    path: &Path,
    id: AssetId,
    color: Option<kinewright_core::ColorDescription>,
) -> Result<
    (
        kinewright_core::MediaAsset,
        OwnedInputEntry,
        Vec<SealedObject>,
    ),
    BundleError,
> {
    let mut file = open_import_source(path)?;
    let metadata = file.metadata()?;
    let identity = crate::namespace::FileIdentity::of_file(&file)?;
    let modified = metadata.modified()?;
    if !metadata.is_file() {
        return Err(BundleError::Unsupported(
            "media source is not a regular file".into(),
        ));
    }
    let admitted = store.import_media(&mut file, metadata.len(), id, path, color)?;
    let after = file.metadata()?;
    let current = open_import_source(path)?;
    let current_metadata = current.metadata()?;
    if crate::namespace::FileIdentity::of_file(&file)? != identity
        || crate::namespace::FileIdentity::of_file(&current)? != identity
        || after.len() != metadata.len()
        || current_metadata.len() != metadata.len()
        || after.modified()? != modified
        || current_metadata.modified()? != modified
    {
        return Err(BundleError::Corrupt(
            "source identity, size or modification time changed during import".into(),
        ));
    }
    Ok(admitted)
}

fn open_import_source(path: &Path) -> Result<std::fs::File, BundleError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        Ok(std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(BundleError::DurabilityUnsupported)
    }
}
