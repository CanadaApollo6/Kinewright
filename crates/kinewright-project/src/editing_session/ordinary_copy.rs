//! Prepare a separate, unsaved Studio session from an ordinary project.
//!
//! An ordinary project names its media and looks by location. A Studio project
//! owns their bytes. This module reads the ordinary project's document and
//! resources and writes only to a new temporary session store. The original
//! project, its assets directory, history sidecar and recovery journal are
//! never opened for writing.
#![allow(clippy::missing_errors_doc)]
use super::Ja1EditingSession;
use crate::{
    bundle::BundleError,
    bundle_copy::SessionStore,
    bundle_records::{ObjectRef, RecordKind},
    operation_actor::Core,
    owned_inputs::{OwnedInputEntry, OwnedInputLease, OwnedInputManifest, OwnedInputRef},
    storage_budget::StorageLimits,
    store::{ProjectStore, SealedObject},
};
use kinewright_core::{
    ClipContent, ColorProvenance, Document, LutAsset, LutAssetSource, MediaAsset,
};
use kinewright_media::{BuiltinLook, LUT_MAX_FILE_BYTES, LutStore};
use std::{collections::BTreeMap, fmt, io::Read, path::Path, sync::Arc};

/// Why an ordinary project could not be copied. Each names what to repair.
#[derive(Debug)]
pub enum OrdinaryCopyError {
    /// One media item cannot be sealed as the bytes the project recorded.
    Media {
        name: String,
        reason: String,
    },
    /// One look cannot be sealed as the bytes the project recorded.
    Look {
        title: String,
        reason: String,
    },
    /// The document's media together exceed what one Studio project may own.
    TooLarge {
        required: u64,
        limit: u64,
    },
    Store(BundleError),
}
impl fmt::Display for OrdinaryCopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const GIB: u64 = 1 << 30;
        match self {
            Self::Media { name, reason } => write!(f, "Media “{name}” {reason}"),
            Self::Look { title, reason } => write!(f, "Look “{title}” {reason}"),
            Self::TooLarge { required, limit } => write!(
                f,
                "Its media need {} GiB; a Studio project can hold {} GiB.",
                required.div_ceil(GIB),
                limit / GIB
            ),
            Self::Store(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for OrdinaryCopyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Media { .. } | Self::Look { .. } | Self::TooLarge { .. } => None,
        }
    }
}
impl From<BundleError> for OrdinaryCopyError {
    fn from(error: BundleError) -> Self {
        Self::Store(error)
    }
}

/// Every byte the document needs, sealed in a temporary store.
/// Dropping it removes that store.
pub struct OrdinaryCopy {
    document: Arc<Document>,
    source: SessionStore,
    inputs: ObjectRef,
    leases: Vec<OwnedInputLease>,
}

impl OrdinaryCopy {
    /// Copy the resources of `document` into a new session store below
    /// `parent`. This hashes and probes whole media files, so callers run it
    /// off the UI thread. `looks` is the ordinary project's look store.
    pub fn prepare(
        parent: &Path,
        document: Arc<Document>,
        looks: Option<&LutStore>,
        limits: StorageLimits,
    ) -> Result<Self, OrdinaryCopyError> {
        // Refuse what cannot succeed before copying any bytes.
        crate::bundle::require_studio_document(&document)?;
        check_media(&document, &limits)?;
        let mut source = SessionStore::create(parent, limits)?;
        let store = source.store_mut();
        // These pins hold the bytes until the manifest that names them exists.
        let mut pins = vec![];
        let mut entries = vec![];
        for asset in &document.media_pool {
            let (entry, sealed) = admit_media(store, asset)?;
            entries.push(entry);
            pins.extend(sealed);
        }
        for asset in &document.lut_assets {
            let bytes = look_bytes(asset, looks)?;
            let id = format!("lut:{}:{}:{}", asset.id.0, asset.sha256, asset.byte_len);
            let (entry, sealed) = admit_blob(store, id, RecordKind::OwnedLut, &bytes)?;
            entries.push(entry);
            pins.push(sealed);
        }
        if document
            .every_clip()
            .any(|clip| matches!(clip.content, ClipContent::Title(_)))
        {
            let (entry, sealed) = admit_blob(
                store,
                "font:Inter".into(),
                RecordKind::OwnedFont,
                kinewright_core::title_font_bytes(),
            )?;
            entries.push(entry);
            pins.push(sealed);
        }
        entries.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
        let manifest = OwnedInputManifest {
            project_id: None,
            session_id: Some(source.session_id().clone()),
            owner_epoch: source.store().owner_epoch(),
            entries,
        };
        // The same check guards every later Save of this document.
        crate::bundle_commit::validate_document_inputs(&document, &manifest)?;
        let sealed = source.admit_inputs(&manifest)?;
        let inputs = sealed.reference.clone();
        // One lease pins the manifest and, through it, every entry's bytes.
        let leases = manifest
            .entries
            .first()
            .map(|entry| {
                source.store().lease_input(&OwnedInputRef {
                    manifest_ref: inputs.clone(),
                    entry: entry.clone(),
                })
            })
            .transpose()?
            .into_iter()
            .collect();
        drop(sealed);
        drop(pins);
        Ok(Self {
            document,
            source,
            inputs,
            leases,
        })
    }

    /// The document this copy was made from.
    #[must_use]
    pub fn document(&self) -> &Arc<Document> {
        &self.document
    }

    /// Attach a new actor that holds exactly the copied document. The result
    /// has no destination: its first Save chooses one.
    pub fn open(self, core: &Core) -> Result<Ja1EditingSession, BundleError> {
        let change = core.change_id().map_err(crate::bundle::operation_error)?;
        // Earlier edits could name resources that this copy does not hold.
        if change.generation != 0 || change.revision.0 != 0 || change.position.position != 0 {
            return Err(BundleError::HistoryChanged);
        }
        let session = Ja1EditingSession::from_source(self.source, core, self.inputs, self.leases)?;
        if session.current_document()? != self.document {
            return Err(BundleError::HistoryChanged);
        }
        Ok(session)
    }
}

fn media_error(asset: &MediaAsset, reason: impl Into<String>) -> OrdinaryCopyError {
    OrdinaryCopyError::Media {
        name: asset.name.clone(),
        reason: reason.into(),
    }
}

fn check_media(document: &Document, limits: &StorageLimits) -> Result<(), OrdinaryCopyError> {
    let mut sizes = BTreeMap::new();
    for asset in &document.media_pool {
        if asset.remote_locator.is_some() {
            return Err(media_error(
                asset,
                "is on a remote share that is not open. Relink it in the ordinary project first.",
            ));
        }
        let (Some(hash), Some(length)) = (
            &asset.source_fingerprint.content_sha256,
            asset.source_fingerprint.byte_len,
        ) else {
            return Err(media_error(
                asset,
                "has no recorded fingerprint, so the copy cannot prove it is the same file. Relink it in the ordinary project, save, and try again.",
            ));
        };
        let metadata = std::fs::metadata(&asset.path).map_err(|error| {
            media_error(
                asset,
                format!("cannot be read at {} ({error}).", asset.path.display()),
            )
        })?;
        if !metadata.is_file() || metadata.len() != length {
            return Err(changed(asset));
        }
        sizes.insert(hash, length);
    }
    let required = sizes
        .values()
        .fold(0_u64, |total, length| total.saturating_add(*length));
    if required > limits.owned_bytes {
        return Err(OrdinaryCopyError::TooLarge {
            required,
            limit: limits.owned_bytes,
        });
    }
    Ok(())
}

fn changed(asset: &MediaAsset) -> OrdinaryCopyError {
    media_error(
        asset,
        "has changed since the project recorded it. Restore or relink it in the ordinary project first.",
    )
}

fn admit_media(
    store: &mut ProjectStore,
    asset: &MediaAsset,
) -> Result<(OwnedInputEntry, Vec<SealedObject>), OrdinaryCopyError> {
    let read =
        |error: &dyn fmt::Display| media_error(asset, format!("cannot be copied ({error})."));
    // Import refuses a link as the final path component. The recorded hash is
    // checked below, so resolving a link here cannot substitute other bytes.
    let path = std::fs::canonicalize(&asset.path).map_err(|error| read(&error))?;
    // A person's or agent's colour choice is part of the project. Any other
    // description must be what the file itself reports.
    let color = matches!(
        asset.color_description.provenance,
        ColorProvenance::UserOverride | ColorProvenance::AgentAssumption
    )
    .then(|| asset.color_description.clone());
    let (_, entry, pins) = super::owned_media::admit_source(store, &path, asset.id, color)
        .map_err(|error| {
            match error {
                // A full store or disk is not a fault of this file.
                BundleError::Capacity(_) => OrdinaryCopyError::Store(error),
                error => read(&error),
            }
        })?;
    if asset.source_fingerprint.content_sha256.as_ref() != Some(&entry.object.sha256) {
        return Err(changed(asset));
    }
    if !entry.matches_media_asset(asset) {
        return Err(media_error(
            asset,
            "is read differently by Studio (frame rate, length, size, tracks or colour), so opening it could change your edit. Convert it to a constant frame rate file, relink it in the ordinary project, and try again.",
        ));
    }
    Ok((entry, pins))
}

fn look_bytes(asset: &LutAsset, looks: Option<&LutStore>) -> Result<Vec<u8>, OrdinaryCopyError> {
    let refuse = |reason: String| OrdinaryCopyError::Look {
        title: asset.title.clone(),
        reason,
    };
    let bytes = match &asset.source {
        LutAssetSource::Builtin { name } => BuiltinLook::from_name(name)
            .ok_or_else(|| refuse("is not a built-in look in this version.".into()))?
            .canonical_text()
            .as_bytes()
            .to_vec(),
        LutAssetSource::Imported { .. } => {
            let path = looks
                .ok_or_else(|| refuse("has no look store beside the project.".into()))?
                .path_for(&asset.sha256)
                .map_err(|error| refuse(format!("cannot be read ({error}).")))?;
            let unreadable = |error: &dyn fmt::Display| {
                refuse(format!("cannot be read at {} ({error}).", path.display()))
            };
            let file = crate::recovery::open_regular(&path, false)
                .map_err(|error| unreadable(&error))?
                .ok_or_else(|| unreadable(&"not a regular file"))?;
            let mut bytes = vec![];
            file.take(LUT_MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| unreadable(&error))?;
            bytes
        }
    };
    if bytes.len() as u64 != asset.byte_len
        || kinewright_media::sha256_bytes(&bytes) != asset.sha256
    {
        return Err(refuse(
            "has changed since the project recorded it. Restore it in the ordinary project first."
                .into(),
        ));
    }
    Ok(bytes)
}

fn admit_blob(
    store: &mut ProjectStore,
    entry_id: String,
    record_kind: RecordKind,
    mut bytes: &[u8],
) -> Result<(OwnedInputEntry, SealedObject), BundleError> {
    let object = ObjectRef {
        sha256: kinewright_media::sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        record_kind,
    };
    let sealed = store.admit_blob(&mut bytes, &object, &[])?;
    let entry = OwnedInputEntry {
        entry_id,
        object,
        dependencies: vec![],
        selected_stream: None,
        time_base: None,
        origin: None,
        profile: None,
    };
    Ok((entry, sealed))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "ordinary_copy_tests.rs"]
mod tests;
