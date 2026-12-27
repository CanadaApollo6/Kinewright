//! Raw support admission and the single durable bundle reader/writer.
#![allow(clippy::missing_errors_doc)]
use std::{fmt, io};

pub(crate) const STUDIO_MODELS_UNSUPPORTED: &str =
    "Studio does not support 3D models. Keep this project local.";

pub(crate) const STUDIO_BLENDER_SCENES_UNSUPPORTED: &str =
    "Studio does not support Blender scenes. Keep this project local.";

fn audio_mix_uses_model_effect(mix: &kinewright_core::AudioMix) -> bool {
    mix.buses.iter().any(|bus| {
        bus.effects
            .iter()
            .any(|effect| crate::operation_inputs::is_model_effect(&effect.name))
    }) || mix
        .master
        .effects
        .iter()
        .any(|effect| crate::operation_inputs::is_model_effect(&effect.name))
}

pub(crate) fn require_studio_document(document: &Document) -> Result<(), BundleError> {
    if !document.model_assets.is_empty()
        || document
            .every_clip()
            .any(crate::operation_inputs::clip_uses_model_store)
        || audio_mix_uses_model_effect(&document.audio_mix)
        || document
            .composites
            .iter()
            .any(|composite| audio_mix_uses_model_effect(&composite.audio_mix))
    {
        return Err(BundleError::Unsupported(STUDIO_MODELS_UNSUPPORTED.into()));
    }
    if !document.blender_scenes.is_empty() {
        return Err(BundleError::Unsupported(
            STUDIO_BLENDER_SCENES_UNSUPPORTED.into(),
        ));
    }
    Ok(())
}

pub(crate) fn require_studio_history(core: &Core) -> Result<(), BundleError> {
    if !core.model_files().map_err(operation_error)?.is_empty() {
        return Err(BundleError::Unsupported(STUDIO_MODELS_UNSUPPORTED.into()));
    }
    if !core
        .blender_scene_files()
        .map_err(operation_error)?
        .is_empty()
    {
        return Err(BundleError::Unsupported(
            STUDIO_BLENDER_SCENES_UNSUPPORTED.into(),
        ));
    }
    Ok(())
}

#[derive(Debug)]
pub enum BundleError {
    Operation(crate::operation_actor::Error),
    RescueMissingOwnedBytes(Box<crate::bundle_rescue::RescueMissingOwnedBytes>),
    CoreMutationRefused(kinewright_core::CoreMutationRefusal),
    Io(io::Error),
    Identity(String),
    Contention(String),
    DurabilityUnsupported,
    DurabilityUnknown,
    DurabilityUnknownAt(PathBuf),
    HistoryChanged,
    SaveInProgress,
    HistoryBarrierInvariant,
    HistoryCommitInvariant,
    CleanupPending(String),
    Capacity(&'static str),
    RunLimit,
    RunAdmission(&'static str),
    Unsupported(String),
    MediaProbeTimedOut { path: PathBuf, phases: String },
    Corrupt(String),
    Unsettled,
}
impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Operation(error) => error.fmt(f),
            Self::RescueMissingOwnedBytes(e) => e.fmt(f),
            Self::CoreMutationRefused(reason) => reason.fmt(f),
            Self::Io(e) => e.fmt(f),
            Self::Identity(e) => write!(f, "identity_refused: {e}"),
            Self::Contention(e) => write!(f, "contention: {e}"),
            Self::DurabilityUnsupported => f.write_str("durability_unsupported"),
            Self::DurabilityUnknown => f.write_str("durability_unknown"),
            Self::DurabilityUnknownAt(path) => write!(
                f,
                "durability_unknown: {}; retry when the destination is readable",
                path.display()
            ),
            Self::HistoryChanged => f.write_str("history_changed: retry the save"),
            Self::SaveInProgress => f.write_str("save_in_progress: retry after the current save"),
            Self::HistoryBarrierInvariant => f.write_str("internal_history_barrier_invariant"),
            Self::HistoryCommitInvariant => {
                f.write_str("internal_history_commit_invariant: ticket released")
            }
            Self::CleanupPending(e) => write!(f, "save failed; cleanup pending: {e}"),
            Self::RunAdmission(reason) => f.write_str(reason),
            Self::RunLimit => f.write_str(crate::run_admission::REASON),
            Self::Capacity(e) => write!(
                f,
                "storage_backpressure: {e}; wait and retry; if a run is active, Stop it to keep its work"
            ),
            Self::Unsupported(e) => write!(f, "unsupported_bundle: {e}"),
            Self::MediaProbeTimedOut { path, phases } => write!(
                f,
                "Reading media “{}” did not finish in time. Try again. ({phases})",
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            ),
            Self::Corrupt(e) => write!(f, "damaged_bundle: {e}"),
            Self::Unsettled => f.write_str("publication requires reconciliation"),
        }
    }
}
impl std::error::Error for BundleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Operation(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::RescueMissingOwnedBytes(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}
impl From<io::Error> for BundleError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
#[cfg(target_os = "linux")]
impl From<rustix::io::Errno> for BundleError {
    fn from(e: rustix::io::Errno) -> Self {
        Self::Io(e.into())
    }
}

pub use crate::candidate_recovery::CandidateRecovery;
use crate::{
    bundle_records::{BranchId, HeadId, ObjectRef, RecordKind},
    project::{ProjectFile, ProjectSaveError},
    storage_budget::{StorageLimits, StorageReservation, StorageUsage},
};
use kinewright_core::{Document, PROJECT_FORMAT_VERSION};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportInventory {
    pub required_fields: BTreeSet<String>,
    pub required_kinds: BTreeSet<RecordKind>,
    pub required_apis: BTreeMap<String, u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudioRoot {
    pub project_id: crate::bundle_records::ProjectId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origin_project_ids: Vec<crate::bundle_records::ProjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origin_session_ids: Vec<crate::bundle_records::SessionId>,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_brief_ref: Option<ObjectRef>,
    pub manual_branch_id: BranchId,
    pub manual_switch_generation: u64,
    /// Recovery forks keep their source identity after later edits and saves.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub retained_task_reviews: BTreeMap<BranchId, crate::orchestration_records::BranchBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_branch_ids: Vec<BranchId>,
    /// The current recovery base belongs to this exact branch checkpoint.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub candidate_recovery: BTreeMap<BranchId, CandidateRecovery>,
    pub branch_index_ref: ObjectRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_index_ref: Option<ObjectRef>,
    pub approved_rulebook_ref: Option<ObjectRef>,
    pub pending_rulebook_ref: Option<ObjectRef>,
    pub active_review_ref: Option<ObjectRef>,
    pub stopped_review: Option<crate::review_job::ReviewToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_index_ref: Option<ObjectRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_index_ref: Option<ObjectRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_index_ref: Option<ObjectRef>,
    pub input_manifest_ref: ObjectRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_index_ref: Option<ObjectRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_state_ref: Option<ObjectRef>,
    pub store_manifest_ref: ObjectRef,
}
impl StudioRoot {
    pub(crate) fn admit(&self) -> Result<(), BundleError> {
        if self
            .origin_project_ids
            .len()
            .checked_add(self.origin_session_ids.len())
            .ok_or(BundleError::Capacity("project origins overflow"))? as u64
            > StorageLimits::default().versions
            || self
                .origin_session_ids
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                != self.origin_session_ids.len()
            || self.origin_project_ids.contains(&self.project_id)
            || self
                .origin_project_ids
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                != self.origin_project_ids.len()
        {
            return Err(BundleError::Capacity("project origins"));
        }
        if self.candidate_recovery.len() > self.candidate_branch_ids.len() + 1 {
            return Err(BundleError::Capacity("candidate recovery bindings"));
        }
        if self.retained_task_reviews.len() as u64 > StorageLimits::default().objects {
            return Err(BundleError::Capacity("retained task review identities"));
        }
        for source in self.retained_task_reviews.values() {
            crate::studio_records::kind(&source.checkpoint, RecordKind::BranchCheckpoint)?;
        }
        for binding in self.candidate_recovery.values() {
            crate::studio_records::kind(&binding.checkpoint, RecordKind::BranchCheckpoint)?;
            crate::studio_records::kind(&binding.base_ref, RecordKind::SpecialistBase)?;
        }
        if self.generation == 0 || self.manual_switch_generation >= self.generation {
            return Err(BundleError::Unsupported(
                "unsupported Studio generation/switch state".into(),
            ));
        }
        if let Some(reference) = [
            self.creation_brief_ref.as_ref(),
            self.claim_index_ref.as_ref(),
        ]
        .into_iter()
        .flatten()
        .next()
        {
            reference.validate()?;
            return Err(BundleError::Unsupported(
                "inactive Studio producer/index".into(),
            ));
        }
        for (reference, kind) in [
            (&self.branch_index_ref, RecordKind::BranchIndex),
            (&self.input_manifest_ref, RecordKind::InputManifest),
            (&self.store_manifest_ref, RecordKind::StoreManifest),
        ] {
            reference.validate()?;
            if reference.record_kind != kind {
                return Err(BundleError::Corrupt(
                    "Studio reference kind mismatch".into(),
                ));
            }
        }
        for (reference, kind) in [
            (&self.version_index_ref, RecordKind::VersionIndex),
            (&self.approved_rulebook_ref, RecordKind::RulebookRevision),
            (&self.pending_rulebook_ref, RecordKind::RulebookProposal),
            (&self.active_review_ref, RecordKind::ReviewJob),
            (&self.feedback_index_ref, RecordKind::FeedbackIndex),
            (&self.run_index_ref, RecordKind::RunIndex),
        ] {
            if let Some(reference) = reference {
                crate::studio_records::kind(reference, kind)?;
            }
        }
        if self.receipt_index_ref.is_some() && self.issuer_state_ref.is_none() {
            return Err(BundleError::Corrupt(
                "receipt index without issuer state".into(),
            ));
        }
        for (reference, kind) in [
            (&self.receipt_index_ref, RecordKind::ReceiptIndex),
            (&self.issuer_state_ref, RecordKind::IssuerState),
        ] {
            if let Some(reference) = reference {
                reference.validate()?;
                if reference.record_kind != kind {
                    return Err(BundleError::Corrupt("receipt/issuer kind".into()));
                }
            }
        }
        Ok(())
    }
    pub(crate) fn references(&self) -> Vec<ObjectRef> {
        let mut refs = vec![
            self.branch_index_ref.clone(),
            self.input_manifest_ref.clone(),
            self.store_manifest_ref.clone(),
        ];
        refs.extend(
            self.candidate_recovery
                .values()
                .flat_map(|binding| [binding.checkpoint.clone(), binding.base_ref.clone()]),
        );
        refs.extend(self.version_index_ref.clone());
        refs.extend(self.approved_rulebook_ref.clone());
        refs.extend(self.pending_rulebook_ref.clone());
        refs.extend(self.active_review_ref.clone());
        refs.extend(self.feedback_index_ref.clone());
        refs.extend(self.run_index_ref.clone());
        refs.extend(self.claim_index_ref.clone());
        refs.extend(self.receipt_index_ref.clone());
        refs.extend(self.issuer_state_ref.clone());
        refs
    }
}
pub(crate) struct AdmissionData {
    source: Option<PathBuf>,
    bytes: Vec<u8>,
    version: u32,
    media_origin: kinewright_core::MediaSourceOrigin,
    pub(crate) file: Option<ProjectFile>,
    pub(crate) inventory: SupportInventory,
    refusal: Option<String>,
    pub(crate) usage: Arc<Mutex<StorageUsage>>,
    _holds: Vec<StorageReservation>,
}
/// Retained raw provenance. It cannot be reconstructed from a Document projection.
#[derive(Clone)]
pub struct BundleWriteAdmission {
    pub(crate) data: Arc<AdmissionData>,
}
impl std::fmt::Debug for BundleWriteAdmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BundleWriteAdmission")
            .field("source", &self.data.source)
            .field("version", &self.data.version)
            .field("refusal", &self.data.refusal)
            .finish_non_exhaustive()
    }
}
impl PartialEq for BundleWriteAdmission {
    fn eq(&self, other: &Self) -> bool {
        self.data.source == other.data.source
            && self.data.bytes == other.data.bytes
            && self.data.refusal == other.data.refusal
    }
}
impl Eq for BundleWriteAdmission {}
impl Default for BundleWriteAdmission {
    fn default() -> Self {
        Self::new_document()
    }
}
impl BundleWriteAdmission {
    #[must_use]
    pub fn new_document() -> Self {
        Self {
            data: Arc::new(AdmissionData {
                source: None,
                bytes: vec![],
                version: 1,
                media_origin: kinewright_core::MediaSourceOrigin::new_project(),
                file: None,
                inventory: SupportInventory::default(),
                refusal: None,
                usage: Arc::new(Mutex::new(StorageUsage::default())),
                _holds: vec![],
            }),
        }
    }
    pub fn from_written_legacy(path: &Path, bytes: &[u8]) -> Result<Self, ProjectSaveError> {
        let source = crate::canonical_project_identity(path)
            .map_err(|e| ProjectSaveError::Write(e.to_string()))?;
        Self::from_bytes(Some(source), bytes.to_vec()).map_err(|e| {
            ProjectSaveError::UnsupportedBundle {
                notice: e.to_string(),
            }
        })
    }
    pub fn read(path: &Path) -> Result<Self, BundleError> {
        let source = crate::canonical_project_identity(path)
            .map_err(|e| BundleError::Identity(e.to_string()))?;
        let mut file = File::open(&source)?;
        let limit = StorageLimits::default().control_bytes;
        let length = file.metadata()?.len();
        let read_limit = if length > limit {
            let mut probe =
                serde_json::Deserializer::from_reader(std::io::BufReader::new(&mut file));
            if !legacy_envelope(&mut probe)? {
                return Err(BundleError::Capacity("root envelope bytes"));
            }
            std::io::Seek::rewind(&mut file)?;
            length
        } else {
            limit
        };
        let bytes = crate::bundle_recovery::bounded_bytes(file, read_limit)?;
        Self::from_bytes(Some(source), bytes)
    }
    pub(crate) fn from_bytes(source: Option<PathBuf>, bytes: Vec<u8>) -> Result<Self, BundleError> {
        Self::from_bytes_using(source, bytes, Arc::new(Mutex::new(StorageUsage::default())))
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one raw admission boundary preserves legacy behavior and applies Studio quotas"
    )]
    pub(crate) fn from_bytes_using(
        source: Option<PathBuf>,
        bytes: Vec<u8>,
        usage: Arc<Mutex<StorageUsage>>,
    ) -> Result<Self, BundleError> {
        Self::from_bytes_with_limits(source, bytes, usage, &StorageLimits::default())
    }
    #[allow(
        clippy::too_many_lines,
        reason = "raw admission uses the reader's effective limits"
    )]
    pub(crate) fn from_bytes_with_limits(
        source: Option<PathBuf>,
        bytes: Vec<u8>,
        usage: Arc<Mutex<StorageUsage>>,
        limits: &StorageLimits,
    ) -> Result<Self, BundleError> {
        if bytes.len() as u64 > limits.control_bytes
            && kinewright_core::project_format_version(&bytes) == 3
        {
            return Err(BundleError::Capacity("root envelope bytes"));
        }
        let mut probe = serde_json::Deserializer::from_slice(&bytes);
        let legacy = legacy_envelope(&mut probe)?;
        let holds = if legacy {
            // Ordinary projects keep their pre-S1 size contract. Studio quotas apply only to Studio roots.
            let mut scan_limits = limits.clone();
            scan_limits.decoded_record_bytes = u64::MAX;
            crate::store::preflight_record(&bytes, &scan_limits)?;
            vec![]
        } else {
            let encoded = StorageReservation::reserve(
                &usage,
                limits,
                0,
                bytes.len() as u64,
                false,
                u64::MAX,
            )?;
            let preflight = StorageReservation::reserve(
                &usage,
                limits,
                0,
                limits.decoded_record_bytes,
                false,
                u64::MAX,
            )?;
            let decoded_charge = crate::store::preflight_document_value(&bytes, limits)?;
            drop(preflight);
            let value_charge =
                StorageReservation::reserve(&usage, limits, 0, decoded_charge, false, u64::MAX)?;
            vec![encoded, value_charge]
        };
        let _parser = if legacy {
            None
        } else {
            Some(StorageReservation::reserve(
                &usage,
                limits,
                0,
                2 * bytes.len() as u64,
                false,
                u64::MAX,
            )?)
        };
        let mut raw: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| BundleError::Corrupt(e.to_string()))?;
        let version = kinewright_core::project_format_version(&bytes);
        let media_origin = kinewright_core::MediaSourceOrigin::inspect(&raw);
        let object = raw
            .as_object_mut()
            .ok_or_else(|| BundleError::Corrupt("root is not an object".into()))?;
        let studio_key = media_origin.is_owned();
        object.remove("format_version");
        let studio_raw = object.remove("studio");
        let mut inventory = SupportInventory::default();
        let mut refusal = if version > PROJECT_FORMAT_VERSION {
            Some(format!(
                "project format {version} exceeds supported {PROJECT_FORMAT_VERSION}"
            ))
        } else {
            None
        };
        match kinewright_core::document_support_fields(&raw) {
            Ok(fields) => inventory.required_fields = fields,
            Err(error) => {
                refusal.get_or_insert(error);
            }
        }
        if let Err(error) = crate::bundle_recovery::support_semantics(&raw) {
            refusal.get_or_insert(error.to_string());
        }
        let document: Option<Document> = serde_json::from_value(raw).ok();
        if studio_key
            && let Some(Err(BundleError::Unsupported(reason))) =
                document.as_ref().map(require_studio_document)
        {
            refusal.get_or_insert(reason);
        }
        let studio = match studio_raw {
            None | Some(serde_json::Value::Null) => None,
            Some(raw) => match serde_json::from_value::<StudioRoot>(raw) {
                Ok(studio) => {
                    if let Err(error) = studio.admit() {
                        refusal.get_or_insert(error.to_string());
                    }
                    Some(studio)
                }
                Err(error) => {
                    refusal.get_or_insert(error.to_string());
                    None
                }
            },
        };
        if studio_key && (studio.is_none() || version != 3) || version == 3 && studio.is_none() {
            refusal.get_or_insert("Studio requires a complete format-3 envelope".into());
        }
        if let Some(document) = &document
            && let Err(error) = document.validate()
        {
            refusal.get_or_insert(error.to_string());
        }
        let file = document.map(|document| ProjectFile {
            format_version: version,
            document,
            studio,
        });
        if file.is_none() {
            refusal.get_or_insert("unreadable Document projection".into());
        }
        Ok(Self {
            data: Arc::new(AdmissionData {
                source,
                bytes,
                version,
                media_origin,
                file,
                inventory,
                refusal,
                usage,
                _holds: holds,
            }),
        })
    }
    #[must_use]
    pub fn source(&self) -> Option<&Path> {
        self.data.source.as_deref()
    }
    #[must_use]
    pub fn read_version(&self) -> u32 {
        self.data.version
    }
    #[must_use]
    pub fn is_studio(&self) -> bool {
        self.data.media_origin.is_owned()
    }
    #[must_use]
    pub fn legacy_media(&self) -> Option<kinewright_core::LegacyMediaGrant> {
        self.data.media_origin.legacy_media()
    }
    pub fn revoke_legacy_media(&self) {
        self.data.media_origin.revoke_legacy_media();
    }
    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.data.bytes
    }
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        self.data.refusal.as_deref()
    }
    pub fn require_supported(&self) -> Result<(), BundleError> {
        if let Some(reason) = self.refusal() {
            return Err(BundleError::Unsupported(reason.into()));
        }
        Ok(())
    }
    pub fn legacy_document(&self) -> Result<Document, BundleError> {
        self.require_supported()?;
        if self.is_studio() {
            return Err(BundleError::Unsupported(
                "Document-only IO cannot preserve Studio state".into(),
            ));
        }
        self.inspection_document()
            .cloned()
            .ok_or_else(|| BundleError::Corrupt("no source Document".into()))
    }
    #[must_use]
    pub fn inspection_document(&self) -> Option<&Document> {
        self.data.file.as_ref().map(|file| &file.document)
    }
    pub fn authorize_legacy_write(&self, destination: &Path) -> Result<(), ProjectSaveError> {
        self.require_supported()
            .map_err(|e| ProjectSaveError::UnsupportedBundle {
                notice: e.to_string(),
            })?;
        if self.is_studio() {
            #[cfg(windows)]
            let notice = ProjectNamespace::acquire(destination)
                .err()
                .unwrap_or(BundleError::DurabilityUnsupported)
                .to_string();
            #[cfg(not(windows))]
            let notice = "Document-only Save/Save As cannot preserve Studio state".into();
            return Err(ProjectSaveError::UnsupportedBundle { notice });
        }
        if let Some(source) = self.source() {
            refuse_activation_journal(source)?;
            let current = Self::read(source).map_err(|e| ProjectSaveError::Write(e.to_string()))?;
            if current.raw_bytes() != self.raw_bytes() {
                return Err(ProjectSaveError::UnsupportedBundle {
                    notice: "source changed since admission".into(),
                });
            }
        }
        refuse_activation_journal(destination)?;
        match std::fs::symlink_metadata(destination) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(ProjectSaveError::Write(error.to_string())),
            Ok(metadata) if !metadata.is_file() && !metadata.file_type().is_symlink() => {
                return Err(ProjectSaveError::Write(
                    "destination is not a regular project file".into(),
                ));
            }
            Ok(_) => {}
        }
        {
            let current =
                Self::read(destination).map_err(|e| ProjectSaveError::Write(e.to_string()))?;
            current
                .require_supported()
                .map_err(|e| ProjectSaveError::UnsupportedBundle {
                    notice: e.to_string(),
                })?;
            if current.is_studio() {
                return Err(ProjectSaveError::UnsupportedBundle {
                    notice: "Document-only IO cannot replace a Studio destination".into(),
                });
            }
        }
        Ok(())
    }
}
fn legacy_envelope<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, BundleError> {
    use serde::de::{IgnoredAny, MapAccess, Visitor};
    struct Probe;
    impl<'de> Visitor<'de> for Probe {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("project envelope")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut version = 1_u32;
            let mut studio = false;
            while let Some(key) = map.next_key::<String>()? {
                if key == "format_version" {
                    version = map.next_value()?;
                } else {
                    studio |= key == "studio";
                    map.next_value::<IgnoredAny>()?;
                }
            }
            // Only format 3 is a Studio root. Every other format this build
            // reads is an ordinary project, the current one included.
            Ok(!studio && version != 3 && version <= PROJECT_FORMAT_VERSION)
        }
    }
    deserializer
        .deserialize_map(Probe)
        .map_err(|e| BundleError::Corrupt(e.to_string()))
}

pub(crate) fn refuse_activation_journal(path: &Path) -> Result<(), ProjectSaveError> {
    let path = crate::canonical_project_identity(path)
        .map_err(|e| ProjectSaveError::Write(e.to_string()))?;
    if path
        .with_extension("kinewright-assets")
        .join("studio/recovery/inventory")
        .exists()
    {
        return Err(ProjectSaveError::UnsupportedBundle {
            notice: "Studio activation is pending; reconcile it before a legacy save".into(),
        });
    }
    Ok(())
}
#[derive(Debug, Clone)]
pub struct BundleSaveReport {
    pub position: kinewright_core::undo::CommandKey,
    /// SHA of the exact committed branch history, after the ordinary floor selection.
    pub history_sha256: String,
    pub collection: crate::store::CollectionStatus,
    pub path: PathBuf,
    pub project_id: crate::bundle_records::ProjectId,
    pub generation: u64,
    pub head_id: HeadId,
    pub root_sha256: String,
    pub byte_length: u64,
}

use crate::operation_actor::Core;
use crate::{
    bundle_records::{BranchCheckpoint, ProjectId},
    namespace::ProjectNamespace,
    store::{ProjectStore, RecoveryInventory, SealedObject, StoreManifest, StorePin},
};

/// Fully verified, read-only graph. Claiming is a separate consuming operation.
pub(crate) type LoadedBranch = (
    StorageReservation<BranchCheckpoint>,
    Option<crate::operation_history::ValidatedOwnerSnapshot>,
);

pub struct LoadedBundle<N = ProjectNamespace> {
    pub(crate) history_pool: crate::operation_history::HistoryPool,
    pub(crate) memo: crate::bundle_recovery::VerifiedIdentityMemo,
    pub(crate) limits: StorageLimits,
    pub(crate) admission: BundleWriteAdmission,
    pub(crate) namespace: N,
    pub(crate) manifest: StorageReservation<StoreManifest>,
    pub(crate) branches: BTreeMap<BranchId, LoadedBranch>,
    pub(crate) verified: BTreeSet<String>,
    pub(crate) inventory: SupportInventory,
    pub(crate) receipts: Option<StorageReservation<crate::receipts::ReceiptLedger>>,
    pub(crate) issuers: Option<
        StorageReservation<BTreeMap<crate::receipts::IssuerId, crate::receipts::IssuerState>>,
    >,
}
impl LoadedBundle {
    pub fn read(
        path: &Path,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        crate::bundle_recovery::read(path, pool)
    }
    #[cfg(any(test, feature = "test-util"))]
    pub fn read_with_limits_probe(
        path: &Path,
        limits: StorageLimits,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        crate::bundle_recovery::read_with_limits(path, limits, pool)
    }
}
impl<N> LoadedBundle<N> {
    #[cfg(any(test, feature = "test-util"))]
    pub fn usage_probe(&self) -> Result<StorageUsage, BundleError> {
        self.admission
            .data
            .usage
            .lock()
            .map(|s| s.clone())
            .map_err(|_| BundleError::Capacity("usage poisoned"))
    }
    #[must_use]
    pub fn history_pool(&self) -> &crate::operation_history::HistoryPool {
        &self.history_pool
    }
    #[must_use]
    pub fn admission(&self) -> &BundleWriteAdmission {
        &self.admission
    }
    pub fn root(&self) -> Result<&StudioRoot, BundleError> {
        self.admission
            .data
            .file
            .as_ref()
            .and_then(|f| f.studio.as_ref())
            .ok_or_else(|| BundleError::Corrupt("missing Studio root".into()))
    }
    pub fn manual_checkpoint(&self) -> Result<&BranchCheckpoint, BundleError> {
        self.branches
            .get(&self.root()?.manual_branch_id)
            .map(|b| &*b.0)
            .ok_or_else(|| BundleError::Corrupt("missing manual branch".into()))
    }
    /// Consume the fully validated selected checkpoint without allocating a
    /// second actor just to restore into it.
    pub fn take_manual_snapshot(
        &mut self,
    ) -> Result<crate::operation_history::ValidatedOwnerSnapshot, BundleError> {
        let branch = self.root()?.manual_branch_id.clone();
        self.branches
            .get_mut(&branch)
            .and_then(|row| row.1.take())
            .ok_or(BundleError::Unsettled)
    }
    /// Start the selected cold endpoint directly from the validated token.
    /// This preserves its saved epoch/revision and admits no empty throwaway Core.
    pub fn open_manual(&mut self) -> Result<Core, BundleError> {
        let checkpoint = self.manual_checkpoint()?;
        let branch = checkpoint.branch_id.clone();
        let revision = checkpoint.revision;
        Core::open(self.take_manual_snapshot()?, branch, revision).map_err(operation_error)
    }
    /// Replays through Core only after the complete graph and support set were checked.
    pub fn restore_manual(&mut self, core: &Core) -> Result<(), BundleError> {
        reconcile_core_save(core)?;
        if !core.history_pool().same_pool(&self.history_pool) {
            return Err(crate::operation_history::Error::Reservation.into());
        }
        let branch_id = self.root()?.manual_branch_id.clone();
        let snapshot = self
            .branches
            .get_mut(&branch_id)
            .and_then(|branch| branch.1.take())
            .ok_or(BundleError::Unsettled)?;
        let owner = crate::history_save::ProjectAttachment::new(core).map_err(operation_error)?;
        let cut = owner.freeze().map_err(operation_error)?;
        owner
            .install_snapshot(&cut, snapshot, None)
            .map_err(operation_error)?;
        let installed = owner.freeze().map_err(operation_error)?;
        owner.resume(&installed).map_err(operation_error)
    }
}
impl LoadedBundle {
    pub fn into_writer(self) -> Result<ProjectBundle, BundleError> {
        let limits = self.limits.clone();
        self.claim_writer(limits)
    }
    #[cfg(any(test, feature = "test-util"))]
    pub fn into_writer_with_limits_probe(
        self,
        limits: StorageLimits,
    ) -> Result<ProjectBundle, BundleError> {
        let bytes = self.admission.raw_bytes().to_vec();
        crate::bundle_recovery::read_graph(
            self.namespace,
            bytes,
            limits.clone(),
            &self.history_pool,
        )?
        .claim_writer(limits)
    }
    fn claim_writer(mut self, limits: StorageLimits) -> Result<ProjectBundle, BundleError> {
        let root = self.root()?.clone();
        self.namespace.claim()?;
        if self.namespace.read_root()?.as_deref() != Some(self.admission.raw_bytes()) {
            return Err(BundleError::Identity(
                "root changed between validation and claim".into(),
            ));
        }
        self.namespace.reconcile(self.admission.raw_bytes())?;
        let store = ProjectStore::from_verified(
            self.namespace,
            root.project_id.clone(),
            &self.manifest,
            &root.store_manifest_ref,
            &self.verified,
            Arc::clone(&self.admission.data.usage),
            limits,
        )?;
        store.replace_verified_memo(self.memo)?;
        store.set_review_budget(root.active_review_ref.is_some());
        let branches = self
            .branches
            .into_iter()
            .map(|(id, b)| (id, (*b.0).clone()))
            .collect();
        let mut bundle = ProjectBundle {
            store,
            project_id: root.project_id.clone(),
            origin_project_ids: root.origin_project_ids.clone(),
            origin_session_ids: root.origin_session_ids.clone(),
            manual_branch_id: root.manual_branch_id.clone(),
            generation: root.generation,
            branches,
            history_pool: self.history_pool,
            root: Some(root),
            admission: self.admission,
            inventory: self.inventory,
            recovery: self.manifest.recovery.clone(),
            evidence: self.manifest.durable_pins.clone(),
            pending_evidence: vec![],
            durable: None,
            unsettled: false,
            receipts: self
                .receipts
                .as_ref()
                .map_or_else(crate::receipts::ReceiptLedger::default, |v| (**v).clone()),
            issuers: self
                .issuers
                .as_ref()
                .map_or_else(BTreeMap::new, |v| (**v).clone()),
            pending_command: None,
            prepared_metadata_authorities: BTreeMap::new(),
            pending_result: None,
            pending_metadata: None,
            pending_terminal_publication: None,
            task_checkpoints: BTreeMap::new(),
            copy_publication: None,
            voice_slots: std::sync::Mutex::default(),
            last_collection_error: None,
            pending_publication: None,
            pending_copy_source: None,
            publication_tag: None,
            publication_state: PublicationState::NeverAttempted,
        };
        bundle.durable = Some(bundle.store.mark_committed(&bundle.root_references()?)?);
        bundle.refresh_run_budget()?;
        Ok(bundle)
    }
}

/// Root publication phase, independent of temporary cleanup and Core settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PublicationState {
    #[default]
    NeverAttempted,
    DefinitelyRefused,
    Unknown,
    Committed,
}

/// One synchronous named-bundle owner. It accepts frozen Core exports, never live snapshots assembled piecemeal.
pub struct ProjectBundle {
    pub(crate) publication_state: PublicationState,
    pub(crate) publication_tag: Option<crate::history_save::PublicationTag>,
    pub(crate) pending_publication: Option<PendingPublication>,
    pub(crate) pending_copy_source: Option<crate::bundle_copy::PendingCopySource>,
    pub(crate) last_collection_error: Option<String>,
    pub(crate) store: ProjectStore,
    pub(crate) project_id: ProjectId,
    pub(crate) origin_project_ids: Vec<ProjectId>,
    pub(crate) origin_session_ids: Vec<crate::bundle_records::SessionId>,
    pub(crate) manual_branch_id: BranchId,
    pub(crate) generation: u64,
    pub(crate) branches: BTreeMap<BranchId, BranchCheckpoint>,
    pub(crate) history_pool: crate::operation_history::HistoryPool,
    pub(crate) root: Option<StudioRoot>,
    pub(crate) admission: BundleWriteAdmission,
    pub(crate) inventory: SupportInventory,
    pub(crate) recovery: RecoveryInventory,
    pub(crate) durable: Option<StorePin>,
    pub(crate) evidence: Vec<ObjectRef>,
    pub(crate) pending_evidence: Vec<StorePin>,
    pub(crate) unsettled: bool,
    pub(crate) receipts: crate::receipts::ReceiptLedger,
    pub(crate) issuers: BTreeMap<crate::receipts::IssuerId, crate::receipts::IssuerState>,
    pub(crate) prepared_metadata_authorities:
        BTreeMap<crate::receipts::IssuerId, crate::studio_store::PreparedMetadataAuthority>,
    pub(crate) pending_command: Option<StorageReservation<crate::receipts::CommandEnvelope>>,
    pub(crate) pending_result: Option<crate::receipts::ReceiptResult>,
    pub(crate) pending_metadata: Option<crate::studio_store::ValidatedMetadataUpdate>,
    pub(crate) pending_terminal_publication: Option<crate::run_admission::TerminalAdmission>,
    pub(crate) task_checkpoints: BTreeMap<BranchId, crate::task_checkpoint::StagedTaskCheckpoint>,
    pub(crate) copy_publication: Option<crate::copy_publication::CopyPublication>,
    pub(crate) voice_slots: crate::voice_store::VoiceSlots,
}
#[expect(
    clippy::large_enum_variant,
    reason = "one pending publication owns its existing full update holder inline"
)]
pub(crate) enum PublicationOwner {
    Update {
        cut: crate::operation_actor::AcceptedCut,
        update: crate::operation_actor::PreparedUpdate,
        resume: bool,
    },
    Resume {
        cut: crate::operation_actor::AcceptedCut,
        resume: bool,
    },
    FailedUpdate,
}
pub(crate) struct PendingPublication {
    pub(crate) candidate_base: Option<(BranchId, ObjectRef)>,
    pub(crate) core: Core,
    pub(crate) change: crate::operation_actor::ChangeId,
    pub(crate) identity: crate::operation_history::SnapshotIdentity,
    pub(crate) owner: Option<PublicationOwner>,
    pub(crate) root_sha256: Option<String>,
    pub(crate) seals: Vec<SealedObject>,
}

impl ProjectBundle {
    /// Bind before exposing a project actor; the private proof gates every history install.
    pub fn attach_core(&self, core: &Core) -> Result<crate::ProjectAttachment, BundleError> {
        if !self.history_pool.same_pool(core.history_pool()) {
            return Err(crate::operation_history::Error::Reservation.into());
        }
        crate::history_save::ProjectAttachment::new(core).map_err(operation_error)
    }
    #[must_use]
    pub const fn history_pool(&self) -> &crate::operation_history::HistoryPool {
        &self.history_pool
    }

    pub(crate) fn current_save_report(&self) -> Result<BundleSaveReport, BundleError> {
        let checkpoint = self.checkpoint(self.manual_branch_id())?;
        Ok(BundleSaveReport {
            position: checkpoint.position,
            history_sha256: checkpoint.identity.to_string(),
            collection: self.store.collection_status()?,
            path: self.store.resolved_root()?,
            project_id: self.project_id.clone(),
            generation: self.generation,
            head_id: checkpoint.head_id.clone(),
            root_sha256: kinewright_media::sha256_bytes(self.admission.raw_bytes()),
            byte_length: self.admission.raw_bytes().len() as u64,
        })
    }
    pub fn pending_attempt(&self) -> Option<crate::AttemptBinding> {
        let pending = self.pending_publication.as_ref()?;
        Some(crate::AttemptBinding::new(
            pending.change,
            pending.identity,
            self.publication_tag.as_ref()?.clone(),
        ))
    }
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn has_pending_command_probe(&self) -> bool {
        self.pending_command.is_some() || self.pending_result.is_some()
    }
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub const fn unsettled_probe(&self) -> bool {
        self.unsettled
    }
    /// Mark the root as needing a settle, as a publication with an unknown
    /// outcome leaves it.
    #[cfg(any(test, feature = "test-util"))]
    pub const fn mark_unsettled_for_test(&mut self) {
        self.unsettled = true;
    }
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn has_publication_tag_probe(&self) -> bool {
        self.publication_tag.is_some()
    }
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn branches_probe(&self) -> &BTreeMap<BranchId, BranchCheckpoint> {
        &self.branches
    }
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn cached_branch_count_probe(&self) -> usize {
        0
    }
    #[must_use]
    pub const fn publication_state(&self) -> PublicationState {
        self.publication_state
    }
    #[must_use]
    pub fn cleanup_pending(&self) -> bool {
        self.publication_tag.is_none() && self.unsettled
    }
    /// Explicit activation. Existing Studio state is resumed without minting another manual branch.
    #[allow(
        clippy::too_many_lines,
        reason = "activation validates and protects the original under one authority"
    )]
    pub fn activate(
        path: &Path,
        admission: BundleWriteAdmission,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        Self::activate_checked(path, admission, None, pool)
    }
    pub(crate) fn activate_copy(
        path: &Path,
        admission: BundleWriteAdmission,
        prepared: &crate::namespace::PreparedDestination,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        Self::activate_checked(path, admission, Some(prepared), pool)
    }
    #[allow(
        clippy::too_many_lines,
        reason = "activation binds support, namespace identity and exact migration backup before publication"
    )]
    fn activate_checked(
        path: &Path,
        admission: BundleWriteAdmission,
        prepared: Option<&crate::namespace::PreparedDestination>,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        admission.require_supported()?;
        if let Some(document) = admission.inspection_document() {
            require_studio_document(document)?;
        }
        if admission.is_studio() {
            let mut loaded = LoadedBundle::read(path, pool)?;
            if loaded.admission.raw_bytes() != admission.raw_bytes() {
                return Err(BundleError::Identity("activation source changed".into()));
            }
            if let Some(prepared) = prepared {
                loaded.namespace.matches_destination(prepared)?;
                loaded.namespace.claim()?;
                loaded.namespace.matches_destination(prepared)?;
            }
            return loaded.into_writer();
        }
        #[cfg(not(target_os = "linux"))]
        {
            drop(admission);
            let _ = ProjectNamespace::acquire(path)?;
            Err(BundleError::DurabilityUnsupported)
        }
        #[cfg(target_os = "linux")]
        Self::activate_linux(path, admission, prepared, pool)
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_lines)]
    fn activate_linux(
        path: &Path,
        admission: BundleWriteAdmission,
        prepared: Option<&crate::namespace::PreparedDestination>,
        pool: &crate::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        {
            let mut namespace = ProjectNamespace::inspect(path)?;
            if let Some(prepared) = prepared {
                namespace.matches_destination(prepared)?;
                if namespace.has_asset_store()? {
                    return Err(BundleError::Identity(
                        "unbound foreign destination store".into(),
                    ));
                }
            }
            let original = namespace.read_root()?;
            if original.as_deref() != admission.source().map(|_| admission.raw_bytes()) {
                return Err(BundleError::Identity(
                    "activation source differs from admitted bytes".into(),
                ));
            }
            namespace.claim()?;
            if let Some(prepared) = prepared {
                namespace.matches_destination(prepared)?;
                if namespace.has_asset_store()? {
                    return Err(BundleError::Identity(
                        "destination store appeared during claim".into(),
                    ));
                }
            }
            if namespace.read_root()? != original {
                return Err(BundleError::Identity(
                    "activation changed during claim".into(),
                ));
            }
            let limits = StorageLimits::default();
            let inventory_path = crate::bundle_recovery::inventory_path()?;
            let prior = namespace.read(&inventory_path, limits.control_bytes)?;
            let mut recovery: RecoveryInventory = match prior {
                Some(bytes) => {
                    crate::store::preflight_record(&bytes, &limits)?;
                    serde_json::from_slice(&bytes)
                        .map_err(|e| BundleError::Corrupt(e.to_string()))?
                }
                None => RecoveryInventory::default(),
            };
            recovery.validate()?;
            let project_id = recovery
                .activation_project_id
                .clone()
                .map_or_else(ProjectId::fresh, Ok)?;
            let manual_branch_id = recovery
                .manual_branch_id
                .clone()
                .map_or_else(BranchId::fresh, Ok)?;
            let root_name = namespace
                .identity()
                .resolved_root
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| BundleError::Identity("root filename".into()))?
                .to_owned();
            if recovery
                .namespace_root_file_name
                .as_ref()
                .is_some_and(|n| n != &root_name)
            {
                return Err(BundleError::Identity(
                    "activation journal belongs to another root".into(),
                ));
            }
            recovery.activation_project_id = Some(project_id.clone());
            recovery.manual_branch_id = Some(manual_branch_id.clone());
            recovery.namespace_root_file_name = Some(root_name);
            let mut store =
                ProjectStore::from_namespace(namespace, Some(project_id.clone()), None, limits)?;
            store.adopt_usage(Arc::clone(&admission.data.usage))?;
            store.account_residuals(false)?;
            let mut durable = None;
            if let Some(original) = original {
                let reference = ObjectRef {
                    sha256: kinewright_media::sha256_bytes(&original),
                    byte_length: original.len() as u64,
                    record_kind: RecordKind::RootCheckpoint,
                };
                if recovery
                    .pre_migration
                    .as_ref()
                    .is_some_and(|r| r != &reference)
                {
                    return Err(BundleError::Corrupt(
                        "activation backup differs from exact original".into(),
                    ));
                }
                let sealed = store.admit_recovered(&mut original.as_slice(), &reference, &[])?;
                store.verify(&reference)?;
                recovery.pre_migration = Some(reference.clone());
                // The immutable backup has an independent logical pin even when B3 shares its bytes.
                durable = Some(sealed.into_pin());
            }
            store.publish_inventory(&recovery)?;
            Ok(Self {
                store,
                project_id,
                origin_project_ids: vec![],
                origin_session_ids: vec![],
                manual_branch_id,
                generation: 0,
                branches: BTreeMap::new(),
                history_pool: pool.clone(),
                root: None,
                admission,
                inventory: SupportInventory::default(),
                recovery,
                durable,
                evidence: vec![],
                pending_evidence: vec![],
                unsettled: false,
                receipts: crate::receipts::ReceiptLedger::default(),
                issuers: BTreeMap::new(),
                pending_command: None,
                prepared_metadata_authorities: BTreeMap::new(),
                pending_result: None,
                pending_metadata: None,
                pending_terminal_publication: None,
                task_checkpoints: BTreeMap::new(),
                copy_publication: None,
                voice_slots: std::sync::Mutex::default(),
                last_collection_error: None,
                pending_publication: None,
                pending_copy_source: None,
                publication_tag: None,
                publication_state: PublicationState::NeverAttempted,
            })
        }
    }
    #[must_use]
    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }
    #[cfg(any(test, feature = "test-util"))]
    pub fn restrict_limits_probe(&mut self, limits: StorageLimits) -> Result<(), BundleError> {
        self.store_mut()?;
        drop(self.durable.take());
        let result = self.store.restrict_copy_limits(limits);
        if self.root.is_some() {
            self.durable = Some(self.store.mark_committed(&self.root_references()?)?);
        }
        result
    }
    #[must_use]
    pub fn manual_branch_id(&self) -> &BranchId {
        &self.manual_branch_id
    }
    #[must_use]
    pub fn store(&self) -> &ProjectStore {
        &self.store
    }
    pub fn store_mut(&mut self) -> Result<&mut ProjectStore, BundleError> {
        if self.unsettled {
            return Err(BundleError::Unsettled);
        }
        self.store.with_namespace(|n| n.verify())?;
        Ok(&mut self.store)
    }
    pub(crate) fn root_references(&self) -> Result<Vec<ObjectRef>, BundleError> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| BundleError::Corrupt("no root".into()))?;
        Ok(root.references())
    }
    #[must_use]
    pub fn root(&self) -> Option<&StudioRoot> {
        self.root.as_ref()
    }
    #[must_use]
    pub fn manual_head(&self) -> Option<&HeadId> {
        self.branches
            .get(&self.manual_branch_id)
            .map(|b| &b.head_id)
    }
    pub(crate) fn acknowledged_evidence(&self) -> Result<Vec<ObjectRef>, BundleError> {
        let root = self.root.as_ref().ok_or(BundleError::Unsettled)?;
        Ok(self
            .store
            .read_copy_record::<StoreManifest>(&root.store_manifest_ref, true)?
            .durable_pins
            .clone())
    }
    #[must_use]
    pub fn evidence_refs(&self) -> &[ObjectRef] {
        &self.evidence
    }
    /// Retain opaque evidence in the complete next graph, without inventing producer/receipt semantics.
    pub fn retain_evidence(&mut self, reference: &ObjectRef) -> Result<(), BundleError> {
        self.store_mut()?;
        if reference.record_kind != RecordKind::OwnedEvidence {
            return Err(BundleError::Unsupported("opaque evidence kind".into()));
        }
        if self.evidence.contains(reference) {
            return Ok(());
        }
        if self.evidence.len() as u64 >= self.store.limits().objects {
            return Err(BundleError::Capacity("durable evidence pins"));
        }
        self.pending_evidence
            .push(self.store.pin(std::slice::from_ref(reference))?);
        self.evidence.push(reference.clone());
        Ok(())
    }
    pub fn admit_inputs(
        &mut self,
        manifest: &crate::owned_inputs::OwnedInputManifest,
    ) -> Result<SealedObject, BundleError> {
        self.store_mut()?.admit_record(manifest)
    }
    pub fn empty_inputs(&mut self) -> Result<SealedObject, BundleError> {
        self.admit_inputs(&crate::owned_inputs::OwnedInputManifest {
            project_id: Some(self.project_id.clone()),
            session_id: None,
            owner_epoch: self.store.owner_epoch(),
            entries: vec![],
        })
    }
    /// Validate the exact published graph, complete its parent barrier, then clear unknown publication.
    #[allow(
        clippy::too_many_lines,
        reason = "one reconciliation refreshes destination authority, graph and runtime state together"
    )]
    pub fn reconcile(&mut self) -> Result<Option<BundleSaveReport>, BundleError> {
        let original = self
            .pending_publication
            .as_ref()
            .map(|pending| pending.core.clone());
        self.reconcile_destination(original.as_ref())
    }
    /// Refresh only this destination; optional live actor permits its exact own-ticket settlement.
    #[allow(clippy::too_many_lines)]
    pub fn reconcile_destination(
        &mut self,
        live: Option<&Core>,
    ) -> Result<Option<BundleSaveReport>, BundleError> {
        if !self.store.is_terminal_publication()
            && let Some(admission) = self.pending_terminal_publication.clone()
        {
            if !admission.matches_pending(self) {
                return Err(BundleError::HistoryBarrierInvariant);
            }
            let result = self.with_publication_admission(Some(admission), |bundle| {
                bundle.reconcile_destination(live)
            });
            if !self.unsettled {
                self.pending_terminal_publication = None;
            }
            return result;
        }
        #[cfg(any(test, feature = "test-util"))]
        self.store.clear_verified_memo()?;
        crate::namespace::note("bundle_reconcile", &self.store.resolved_root()?);
        if let (Some(live), Some(attempt)) = (live, self.pending_attempt())
            && live.actor_identity() != attempt.actor()
        {
            return Err(BundleError::HistoryBarrierInvariant);
        }
        self.unsettled = true;
        let collection = self.store.collection_status()?;
        self.store.settle_object_writes()?;
        // An object-directory sync with an unknown outcome is retried before settling.
        self.store
            .with_namespace(ProjectNamespace::finish_object_batch)?;
        if self.store.has_unsettled_objects()? {
            return Err(BundleError::Unsettled);
        }
        let path = self.store.resolved_root()?;
        let Some(bytes) = self.store.with_namespace(|n| n.read_root())? else {
            return self.settle_absent_root(live);
        };
        let admission = BundleWriteAdmission::from_bytes(Some(path.clone()), bytes)?;
        admission.require_supported()?;
        if !admission.is_studio() {
            if admission.raw_bytes() != self.admission.raw_bytes() {
                self.store
                    .with_namespace(|n| n.reconcile(admission.raw_bytes()))?;
                self.store.settle_controls()?;
                self.settle_destination_ticket(live)?;
                return Err(BundleError::Corrupt(
                    "unexpected legacy reconciliation root".into(),
                ));
            }
            self.store
                .with_namespace(|n| n.reconcile(admission.raw_bytes()))?;
            self.store.settle_controls()?;
            self.settle_destination_ticket(live)?;
            self.unsettled = false;
            return Ok(None);
        }
        let loaded = crate::bundle_recovery::read_with_limits(
            &path,
            self.store.limits().clone(),
            &self.history_pool,
        )?;
        let root = loaded.root()?.clone();
        if root.project_id != self.project_id {
            self.store
                .with_namespace(|n| n.reconcile(loaded.admission.raw_bytes()))?;
            self.store.settle_controls()?;
            self.settle_destination_ticket(live)?;
            return Err(BundleError::Identity(
                "reconciliation project identity".into(),
            ));
        }
        let head = loaded.manual_checkpoint()?.head_id.clone();
        self.store.closure(&[
            root.branch_index_ref.clone(),
            root.input_manifest_ref.clone(),
            root.store_manifest_ref.clone(),
        ])?;
        self.store
            .with_namespace(|n| n.reconcile(loaded.admission.raw_bytes()))?;
        self.store.settle_controls()?;
        self.receipts = loaded
            .receipts
            .as_ref()
            .map_or_else(crate::receipts::ReceiptLedger::default, |v| (**v).clone());
        self.issuers = loaded
            .issuers
            .as_ref()
            .map_or_else(BTreeMap::new, |v| (**v).clone());
        self.evidence = loaded.manifest.durable_pins.clone();
        self.branches = loaded
            .branches
            .iter()
            .map(|(id, branch)| (id.clone(), (*branch.0).clone()))
            .collect();
        self.origin_project_ids.clone_from(&root.origin_project_ids);
        self.origin_session_ids.clone_from(&root.origin_session_ids);
        self.manual_branch_id = root.manual_branch_id.clone();
        self.generation = root.generation;
        self.recovery = loaded.manifest.recovery.clone();
        self.store.replace_verified_memo(loaded.memo)?;
        self.inventory = loaded.inventory;
        self.store
            .set_review_budget(root.active_review_ref.is_some());
        self.root = Some(root);
        self.admission = loaded.admission;
        self.copy_publication = None;
        let installed: Vec<_> = self
            .task_checkpoints
            .iter()
            .filter_map(|(branch, staged)| {
                self.checkpoint_reference(branch)
                    .is_ok_and(|reference| reference == staged.reference)
                    .then_some(branch.clone())
            })
            .collect();
        for branch in installed {
            self.task_checkpoints.remove(&branch);
        }
        self.durable = Some(self.store.mark_committed(&self.root_references()?)?);
        self.store.publish_inventory(&self.recovery)?;
        self.store.allow_collection()?;
        let observed_own = self.publication_tag.as_ref().is_some_and(|tag| {
            tag.root_sha256 == kinewright_media::sha256_bytes(self.admission.raw_bytes())
        });
        if observed_own {
            self.publication_state = PublicationState::Committed;
        } else if self.publication_state == PublicationState::Unknown {
            self.publication_state = PublicationState::DefinitelyRefused;
        }
        self.settle_destination_ticket(live)?;
        self.publication_tag = None;
        self.unsettled = false;
        Ok(Some(BundleSaveReport {
            position: self.checkpoint(&self.manual_branch_id)?.position,
            history_sha256: self
                .checkpoint(&self.manual_branch_id)?
                .identity
                .to_string(),
            collection,
            path,
            project_id: self.project_id.clone(),
            generation: self.generation,
            head_id: head,
            root_sha256: kinewright_media::sha256_bytes(self.admission.raw_bytes()),
            byte_length: self.admission.raw_bytes().len() as u64,
        }))
    }
    fn settle_absent_root(
        &mut self,
        live: Option<&Core>,
    ) -> Result<Option<BundleSaveReport>, BundleError> {
        if self.root.is_some() {
            // A missing acknowledged graph still refuses this owner. Its own live
            // ticket may independently release losslessly under namespace continuity.
            self.settle_destination_ticket(live)?;
            return Err(BundleError::Corrupt("missing reconciliation root".into()));
        }
        self.store.with_namespace(|n| n.reconcile_copy_root(None))?;
        self.store.settle_controls()?;
        self.settle_destination_ticket(live)?;
        if self.publication_state == PublicationState::Unknown {
            self.publication_state = PublicationState::DefinitelyRefused;
        }
        self.publication_tag = None;
        self.unsettled = false;
        Ok(None)
    }
    pub fn serialized_root(&self) -> Result<StorageReservation<Vec<u8>>, BundleError> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| BundleError::Corrupt("unpublished bundle".into()))?;
        let branch = self
            .branches
            .get(&root.manual_branch_id)
            .ok_or_else(|| BundleError::Corrupt("missing manual branch".into()))?;
        let document = self.store.read_record::<Document>(&branch.document_ref)?;
        let (bytes, charge) = crate::bundle_commit::serialize_root(&self.store, &document, root)?;
        Ok(charge.hold(bytes))
    }
    /// Retire the preceding save's unreachable objects after its acknowledgment.
    /// This also runs on the next save/open, so interrupted maintenance is retried.
    pub fn collect_after_ack(&mut self) -> Result<u64, BundleError> {
        let result = self.collect_after_ack_inner();
        self.last_collection_error = result.as_ref().err().map(ToString::to_string);
        result
    }
    /// The last maintenance failure is retained until collection succeeds.
    #[must_use]
    pub fn collection_error(&self) -> Option<&str> {
        self.last_collection_error.as_deref()
    }
    fn collect_after_ack_inner(&mut self) -> Result<u64, BundleError> {
        if self.unsettled {
            return Err(BundleError::Unsettled);
        }
        self.store
            .with_namespace(ProjectNamespace::finish_object_batch)?;
        if self.root.is_none() {
            return Ok(0);
        }
        self.store.publish_inventory(&self.recovery)?;
        self.store.allow_collection()?;
        self.store.collect_unpublished()
    }
    pub fn save(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
    ) -> Result<BundleSaveReport, BundleError> {
        self.with_person_publication(|bundle| bundle.save_current(core, inputs))
    }
    /// Shared bookkeeping publishes under its existing admission, without person authority.
    pub(crate) fn save_current(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
    ) -> Result<BundleSaveReport, BundleError> {
        reconcile_core_save(core)?;
        crate::bundle_copy::settle_copy_source(&mut self.pending_copy_source)?;
        if self.unsettled {
            self.reconcile()?;
        }
        if self.pending_command.is_some() || self.pending_publication.is_some() {
            return Err(BundleError::Unsettled);
        }
        let attachment = self.attach_core(core)?;
        if core.creation_branch().map_err(operation_error)? != self.manual_branch_id {
            let was_live = core.attachment_state().map_err(operation_error)?
                == kinewright_core::AttachmentState::Live;
            let cut = attachment.freeze().map_err(operation_error)?;
            let cut = attachment
                .retarget_selection(&cut, self.manual_branch_id.clone())
                .map_err(operation_error)?;
            if was_live {
                attachment.resume(&cut).map_err(operation_error)?;
            }
        }
        let capture = core.capture_state().map_err(operation_error)?;
        let branch = self.manual_branch_id.clone();
        self.publish_core_admitted(core, capture, inputs, &branch, None, None, None)
    }
    pub(crate) fn publish_core(
        &mut self,
        core: &Core,
        capture: crate::operation_actor::CapturedHistory,
        inputs: &ObjectRef,
        branch: &BranchId,
    ) -> Result<BundleSaveReport, BundleError> {
        reconcile_core_save(core)?;
        self.publish_core_admitted(core, capture, inputs, branch, None, None, None)
    }
    pub(crate) fn save_handover(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
        cut: &crate::operation_actor::AcceptedCut,
        source: crate::operation_history::SnapshotIdentity,
    ) -> Result<BundleSaveReport, BundleError> {
        if core.attachment_state().map_err(operation_error)?
            != kinewright_core::AttachmentState::Frozen
            || core.change_id().map_err(operation_error)? != cut.change()
        {
            return Err(BundleError::HistoryBarrierInvariant);
        }
        let capture = core.capture_state().map_err(operation_error)?;
        let branch = self.manual_branch_id.clone();
        self.publish_core_admitted(core, capture, inputs, &branch, None, None, Some(source))
    }
    pub(crate) fn save_frozen(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
        cut: &crate::operation_actor::AcceptedCut,
    ) -> Result<BundleSaveReport, BundleError> {
        let branch = self.manual_branch_id.clone();
        self.save_frozen_branch(core, inputs, cut, &branch)
    }
    pub(crate) fn save_frozen_branch(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
        cut: &crate::operation_actor::AcceptedCut,
        branch: &BranchId,
    ) -> Result<BundleSaveReport, BundleError> {
        self.save_frozen_branch_with_base(core, inputs, cut, branch, None)
    }
    pub(crate) fn save_frozen_branch_with_base(
        &mut self,
        core: &Core,
        inputs: &ObjectRef,
        cut: &crate::operation_actor::AcceptedCut,
        branch: &BranchId,
        base: Option<&ObjectRef>,
    ) -> Result<BundleSaveReport, BundleError> {
        if core.attachment_state().map_err(operation_error)?
            != kinewright_core::AttachmentState::Frozen
            || core.change_id().map_err(operation_error)? != cut.change()
            || self.unsettled
            || self.pending_command.is_some()
            || self.pending_publication.is_some()
        {
            return Err(BundleError::HistoryBarrierInvariant);
        }
        crate::bundle_copy::settle_copy_source(&mut self.pending_copy_source)?;
        let capture = core.capture_state().map_err(operation_error)?;
        if capture.change != cut.change() {
            return Err(BundleError::HistoryChanged);
        }
        self.publish_core_admitted(core, capture, inputs, branch, base, None, None)
    }
    pub(crate) fn publish_manual_base(
        &mut self,
        core: &Core,
        capture: crate::operation_actor::CapturedHistory,
        inputs: &ObjectRef,
        stream: crate::operation_protocol::StreamState,
    ) -> Result<BundleSaveReport, BundleError> {
        let branch = self.manual_branch_id.clone();
        self.publish_core_admitted(core, capture, inputs, &branch, None, Some(stream), None)
    }
    #[expect(
        clippy::needless_pass_by_value,
        reason = "publication owns and releases its independent capture lease after synchronous IO"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "one publication records the exact actor cut, source base, accepted stream or proven continuity source"
    )]
    fn publish_core_admitted(
        &mut self,
        core: &Core,
        capture: crate::operation_actor::CapturedHistory,
        inputs: &ObjectRef,
        branch: &BranchId,
        base: Option<&ObjectRef>,
        stream: Option<crate::operation_protocol::StreamState>,
        continuity: Option<crate::operation_history::SnapshotIdentity>,
    ) -> Result<BundleSaveReport, BundleError> {
        if self.unsettled
            || self.pending_publication.is_some()
            || capture.change.actor != core.actor_identity()
        {
            return Err(BundleError::Unsettled);
        }
        let identity = capture.snapshot.identity()?;
        self.publication_state = PublicationState::NeverAttempted;
        self.pending_publication = Some(PendingPublication {
            candidate_base: base.map(|base| (branch.clone(), base.clone())),
            core: core.clone(),
            change: capture.change,
            identity,
            owner: None,
            root_sha256: None,
            seals: Vec::new(),
        });
        // The local immutable holder remains live through every synchronous IO.
        // Once IO returns, sealed objects plus the fixed tag preserve the exact
        // attempted root. Settlement never needs another in-memory capture.
        let result = match (continuity, stream) {
            (Some(source), None) => crate::bundle_commit::BundleCommit::publish_continuity_capture(
                self, &capture, inputs, branch, source,
            ),
            (Some(_), Some(_)) => Err(BundleError::HistoryBarrierInvariant),
            (None, Some(stream)) => {
                crate::bundle_commit::BundleCommit::publish_capture_with_stream(
                    self,
                    &capture,
                    inputs,
                    branch,
                    Some(stream),
                )
            }
            (None, None) => {
                crate::bundle_commit::BundleCommit::publish_capture(self, &capture, inputs, branch)
            }
        };
        match result {
            Ok(report) => {
                self.pending_publication = None;
                Ok(report)
            }
            Err(error) => {
                if matches!(
                    self.publication_state,
                    PublicationState::Unknown | PublicationState::Committed
                ) {
                    self.unsettled = true;
                } else {
                    self.pending_publication = None;
                    if matches!(error, BundleError::CleanupPending(_)) {
                        // The root was not published, but its staged control
                        // bytes remain charged to this owner until cleanup.
                        self.unsettled = true;
                    }
                }
                Err(error)
            }
        }
    }
    pub(crate) fn settle_destination_ticket(
        &mut self,
        live: Option<&Core>,
    ) -> Result<(), BundleError> {
        if let Some(pending) = &self.pending_publication
            && live.is_some_and(|core| core.actor_identity() != pending.change.actor)
        {
            return Err(BundleError::HistoryBarrierInvariant);
        }
        let commit = self.pending_publication.as_ref().is_some_and(|pending| {
            pending.root_sha256.as_ref().is_some_and(|hash| {
                *hash == kinewright_media::sha256_bytes(self.admission.raw_bytes())
            })
        });
        self.settle_pending_publication(commit)
    }
    pub(crate) fn settle_pending_publication(&mut self, commit: bool) -> Result<(), BundleError> {
        #[cfg(any(test, feature = "test-util"))]
        if commit
            && self.pending_publication.as_ref().is_some_and(|pending| {
                pending
                    .core
                    .creation_branch()
                    .is_ok_and(|branch| branch != self.manual_branch_id)
            })
        {
            crate::io_observer::check_failure(
                "candidate_settlement",
                &self.store.resolved_root()?,
            )?;
        }
        let Some(mut pending) = self.pending_publication.take() else {
            return Ok(());
        };
        if pending.owner.is_none() {
            return Ok(());
        }
        if pending.core.attachment_state().map_err(operation_error)?
            == kinewright_core::AttachmentState::Sealed
        {
            // This exact namespace outcome is settled, but the person already
            // selected another saved line. Its old actor must never be resumed
            // or acknowledged; the committed root/receipt owns the result.
            return Ok(());
        }
        let owner = match crate::history_save::ProjectAttachment::new(&pending.core) {
            Ok(owner) => owner,
            Err(error) => {
                self.pending_publication = Some(pending);
                return Err(operation_error(error));
            }
        };
        let result = (|| {
            if let Some(PublicationOwner::Update { .. }) = &pending.owner {
                let Some(PublicationOwner::Update {
                    cut,
                    update,
                    resume,
                }) = pending.owner.replace(PublicationOwner::FailedUpdate)
                else {
                    return Err(BundleError::HistoryBarrierInvariant);
                };
                let installed = if commit {
                    owner
                        .commit_prepared(&cut, update, pending.identity)
                        .map_err(operation_error)?
                } else {
                    drop(update);
                    cut
                };
                pending.owner = Some(PublicationOwner::Resume {
                    cut: installed,
                    resume,
                });
            }
            match &pending.owner {
                Some(PublicationOwner::Resume { cut, resume: true }) => {
                    owner.resume(cut).map_err(operation_error)?;
                }
                Some(PublicationOwner::FailedUpdate) => return Err(BundleError::Unsettled),
                _ => {}
            }
            Ok(())
        })();
        if result.is_err() {
            self.pending_publication = Some(pending);
        }
        result
    }
}

pub(crate) fn encoding_error(error: serde_json::Error) -> BundleError {
    BundleError::Io(io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(crate) fn operation_error(error: crate::operation_actor::Error) -> BundleError {
    match error {
        crate::operation_actor::Error::History(error) => error.into(),
        crate::operation_actor::Error::MutationRefused(reason) => {
            BundleError::CoreMutationRefused(reason)
        }
        other => BundleError::Operation(other),
    }
}
pub(crate) fn operation_refusal(refusal: crate::operation_actor::Refusal) -> BundleError {
    operation_error(refusal.error)
}
impl From<crate::operation_actor::Refusal> for BundleError {
    fn from(refusal: crate::operation_actor::Refusal) -> Self {
        operation_refusal(refusal)
    }
}
impl From<crate::operation_history::Error> for BundleError {
    fn from(error: crate::operation_history::Error) -> Self {
        use crate::operation_history::Error;
        match error {
            Error::StudioModelsUnsupported => Self::Unsupported(STUDIO_MODELS_UNSUPPORTED.into()),
            Error::StudioBlenderScenesUnsupported => {
                Self::Unsupported(STUDIO_BLENDER_SCENES_UNSUPPORTED.into())
            }
            Error::StoreCapacity(reason) => Self::Capacity(reason),
            Error::StoreCorrupt(reason) => Self::Corrupt(reason),
            Error::StoreUnsettled => Self::Unsettled,
            Error::StoreRunLimit => Self::RunLimit,
            other => Self::Operation(other.into()),
        }
    }
}

/// Reconcile an orphan independently of the old store's object reservation ledger.
pub(crate) fn reconcile_core_save(core: &Core) -> Result<(), BundleError> {
    crate::history_save::bind(core).map_err(operation_error)?;
    let reason = match core.attachment_state().map_err(operation_error)? {
        kinewright_core::AttachmentState::Live => return Ok(()),
        kinewright_core::AttachmentState::Frozen => kinewright_core::CoreMutationRefusal::Frozen,
        kinewright_core::AttachmentState::Sealed => kinewright_core::CoreMutationRefusal::Sealed,
    };
    Err(BundleError::CoreMutationRefused(reason))
}

pub(crate) fn reconcile_save_tag(
    tag: &crate::history_save::PublicationTag,
    pool: &crate::operation_history::HistoryPool,
) -> Result<bool, BundleError> {
    reconcile_save_tag_policy(tag, false, pool)
}
fn reconcile_save_tag_policy(
    tag: &crate::history_save::PublicationTag,
    continuous: bool,
    pool: &crate::operation_history::HistoryPool,
) -> Result<bool, BundleError> {
    let read = || -> Result<bool, BundleError> {
        let namespace = ProjectNamespace::inspect(&tag.destination)?;
        let identity = namespace.identity();
        let bytes = namespace.read_root()?;
        // A readable destination whose parent is no longer the tagged directory cannot
        // hold this attempt's root: a definite release, never a commit.
        let tagged_parent = identity.resolved_root == tag.destination
            && identity.parent_device == tag.parent_device
            && identity.parent_inode == tag.parent_inode;
        let hash = bytes.as_deref().map(kinewright_media::sha256_bytes);
        if continuous
            && (!tagged_parent
                || (hash.is_some()
                    && hash.as_deref() != Some(&tag.root_sha256)
                    && hash != tag.previous_root_sha256))
        {
            return Err(BundleError::Identity(
                "retained attempt continuity/root mismatch".into(),
            ));
        }
        let own = tagged_parent
            && bytes
                .as_ref()
                .is_some_and(|bytes| kinewright_media::sha256_bytes(bytes) == tag.root_sha256);
        if own {
            let loaded = LoadedBundle::read(&tag.destination, pool)?;
            if loaded.namespace.identity() != identity
                || Some(loaded.admission.raw_bytes()) != bytes.as_deref()
            {
                return Err(BundleError::Identity("reconciliation root changed".into()));
            }
        }
        namespace.seal_observed_root(bytes.as_deref())?;
        Ok(own)
    };
    read().map_err(|error| {
        if continuous && matches!(error, BundleError::Io(_)) {
            error
        } else {
            BundleError::DurabilityUnknownAt(tag.destination.clone())
        }
    })
}

/// Retained attempt release requires continuity; a changed parent is still unknown.
pub(crate) fn reconcile_save_tag_continuous(
    tag: &crate::history_save::PublicationTag,
    pool: &crate::operation_history::HistoryPool,
) -> Result<bool, BundleError> {
    reconcile_save_tag_policy(tag, true, pool)
}
