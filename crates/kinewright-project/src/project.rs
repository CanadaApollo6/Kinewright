//! Project envelopes, atomic saves, and the load gate (AW1 §2), moved
//! from the app in AW1 S1. The app-only save prologue stays in the app;
//! headless saves orchestrate via [`crate::headless::save_headless`].

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use kinewright_core::{
    BlendMode, ClipContent, Document, Effect, IncidentCode, IncidentEvidence, IncidentObservation,
    IncidentSubject, LutAssetId, MAIN_TIMELINE, PROJECT_FORMAT_VERSION, RejectionIncident,
    TimelineRevision,
};
use kinewright_media::{LutStore, ModelStore};

use crate::sidecar::{RefuseRename, digest_bytes};

/// What one dialog-free project write did (CC4 §2.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSaveReport {
    /// The project was saved, but its editorial decisions could not follow it.
    pub decision_notice: Option<String>,
    /// Where the project JSON was written.
    pub path: PathBuf,
    /// The store root derived from `path`, absent only when the path yields no
    /// usable root.
    pub lut_store_root: Option<PathBuf>,
    /// Whether the store root moved, which is what makes a write a Save As for
    /// the purposes of the asset copy.
    pub store_root_changed: bool,
    /// One entry per asset the Save As copy could not place at the new root.
    /// A project with an unavailable asset is still saved; the asset is simply
    /// `missing` there, with the ordinary recovery path (CC4 §2.2).
    pub lut_store_copy_failed: Vec<(LutAssetId, String)>,
    /// The typed `lut_store_root_invalid` refusal when the derived root exists
    /// but is unusable — a symlink, or something that is not a directory.
    ///
    /// Kept rather than discarded so the caller can say *why* the just-saved
    /// project still cannot own LUT bytes: reporting `project_not_saved` on a
    /// project that was saved a second ago is a lie (CC4 §2.2).
    pub lut_store_error: Option<String>,
    /// The FNV-1a pairing digest over the exact bytes written (`IN2B` §4
    /// rule 2, §2 rule 9): the save path hands it to the sidecar flush, so
    /// one serialisation serves both files.
    pub digest: String,
}

impl ProjectSaveReport {
    /// The human summary of any per-asset copy failure, or `None` when the
    /// whole store followed the project.
    #[must_use]
    pub fn copy_failure_summary(&self) -> Option<String> {
        if self.lut_store_copy_failed.is_empty() {
            return None;
        }
        Some(format!(
            "lut_store_copy_failed: {}",
            self.lut_store_copy_failed
                .iter()
                .map(|(asset, reason)| format!("asset {asset}: {reason}"))
                .collect::<Vec<_>>()
                .join("; ")
        ))
    }
}

/// Why a dialog-free project write failed.
///
/// Serialization and the JSON write are fatal; a store-root failure is not
/// reported here, because a project whose path yields no store root is still a
/// valid project — its imported looks are simply unavailable until it is saved
/// somewhere usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectSaveError {
    UnsupportedBundle {
        notice: String,
    },
    Serialize(String),
    Write(String),
    /// Overwrite-save refused: route to Save As (N6/H2 — a suspended
    /// session, or a path open in another session, cannot overwrite its
    /// file). The save path posts the notice to the status line instead of
    /// noting: a refusal, not an incident.
    SaveAsRequired {
        notice: String,
    },
    /// Save As refused: the target path is open in another session (N6/H5).
    /// Same status-line treatment as [`Self::SaveAsRequired`].
    PathOpenElsewhere {
        notice: String,
    },
    /// Headless save refused: the session never loaded (AW1 S1 D5).
    SessionNotLoaded,
    /// Headless save refused: the lock object was deleted under the live
    /// saver (G9) — not writing. Only the `.lock.json` discovery may be
    /// hand-deleted.
    LockLost {
        path: PathBuf,
    },
}

impl std::fmt::Display for ProjectSaveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedBundle { notice } => formatter.write_str(notice),
            Self::Serialize(reason) => {
                write!(formatter, "could not serialize the project: {reason}")
            }
            Self::Write(reason) => write!(formatter, "could not write the project file: {reason}"),
            Self::SaveAsRequired { notice } | Self::PathOpenElsewhere { notice } => {
                write!(formatter, "{notice}")
            }
            Self::SessionNotLoaded => write!(
                formatter,
                "cannot save headless: the sidecar session never loaded its project history"
            ),
            Self::LockLost { path } => write!(
                formatter,
                "cannot save {}: the lock was deleted under this live owner; not writing",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ProjectSaveError {}

impl ProjectSaveError {
    /// The incident code a failed project write carries
    /// (`IN1b` §2.2 rule 8).
    ///
    /// Declared beside the save path, which owns the trigger; core owns the code
    /// and the policy class (IN1 §2.1 rule 2).
    #[must_use]
    pub const fn incident_code(&self) -> IncidentCode {
        match self {
            // The refusal variants are unreachable in practice: the save path
            // intercepts them before noting. A refusal must never open an incident; they
            // share the save-failure code only so the type stays total.
            // `SessionNotLoaded` is headless-only; the app never observes it.
            Self::UnsupportedBundle { .. }
            | Self::Serialize(_)
            | Self::Write(_)
            | Self::SaveAsRequired { .. }
            | Self::PathOpenElsewhere { .. }
            | Self::SessionNotLoaded
            | Self::LockLost { .. } => IncidentCode::Rejection(RejectionIncident::ProjectSave),
        }
    }

    /// An observation from this refusal, with the caller's subject.
    ///
    /// `ProjectSave { reason }` evidence keeps which half failed —
    /// serialising or writing — which is what the written body tells the
    /// person to act on.
    #[must_use]
    pub fn incident_observation(
        &self,
        subject: IncidentSubject,
        revision: TimelineRevision,
    ) -> IncidentObservation {
        IncidentObservation {
            code: self.incident_code(),
            subject,
            observed: self.to_string(),
            allowed: None,
            evidence: IncidentEvidence::ProjectSave {
                reason: self.to_string(),
            },
            revision,
            name: None,
            transient: false,
        }
    }
}

/// Derive a project's LUT store root (CC4 §2.2).
///
/// A project that has never been saved has no root at all, which is the
/// `project_not_saved` shape. A saved project whose derived root is a symlink
/// or a non-directory is a typed refusal, reported here as `Err` so the caller
/// can surface it rather than silently importing nowhere.
/// # Errors
/// Returns the typed `lut_store_root_invalid` refusal.
pub fn derive_lut_store(project_path: Option<&Path>) -> Result<Option<LutStore>, String> {
    match project_path {
        None => Ok(None),
        Some(path) => LutStore::for_project(path)
            .map(Some)
            .map_err(|error| error.to_string()),
    }
}

/// The current project envelope. The plain writer always stamps the core version.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<crate::bundle::StudioRoot>,
    #[serde(flatten)]
    pub document: Document,
}

/// Whether two spellings name the same native file (N2/S-13).
/// Missing files compare their existing parent identity and final filename:
/// first-save slots have no file identity yet. Other IO failures never match.
#[must_use]
pub fn same_project_file(first: &Path, second: &Path) -> bool {
    let (Ok(first), Ok(second)) = (
        canonical_project_identity(first),
        canonical_project_identity(second),
    ) else {
        return false;
    };
    match (fs::metadata(&first), fs::metadata(&second)) {
        (Ok(_), Ok(_)) => crate::namespace::paths_match(&first, &second).unwrap_or(false),
        (Err(first_error), Err(second_error))
            if first_error.kind() == std::io::ErrorKind::NotFound
                && second_error.kind() == std::io::ErrorKind::NotFound =>
        {
            match (
                first.parent(),
                second.parent(),
                first.file_name(),
                second.file_name(),
            ) {
                (Some(first_parent), Some(second_parent), Some(first_name), Some(second_name)) => {
                    first_name == second_name
                        && crate::namespace::paths_match(first_parent, second_parent)
                            .unwrap_or(false)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The Linux `MAXSYMLINKS` (H5), applied to the LEAF link chain only
/// (J4): directory-component links are not counted, so a spelling past the
/// kernel's whole-lookup limit may still unify, but can never be opened.
const IDENTITY_LINK_HOPS: u32 = 40;

/// A path with no canonical project identity (H5): its symlink chain
/// still names a link after [`IDENTITY_LINK_HOPS`] hops (too long, or a
/// cycle), or a link in it cannot be read. Typed, never a fallback —
/// aliases must not derive distinct lock/journal identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIdentityError {
    pub path: PathBuf,
}

impl std::fmt::Display for ProjectIdentityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} has no project identity: its symlink chain is longer than \
             {IDENTITY_LINK_HOPS} links, loops, or cannot be read",
            self.path.display()
        )
    }
}

impl std::error::Error for ProjectIdentityError {}

/// Resolve a symlink chain one `read_link` at a time (G8/H5): each
/// relative target resolves against its link's parent. Follows at most
/// [`IDENTITY_LINK_HOPS`] links, then checks the reached path — a non-link
/// terminal resolves (as the kernel would), a link still there refuses.
fn resolve_link_chain(path: &Path) -> Result<PathBuf, ProjectIdentityError> {
    let is_link =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    let refuse = || ProjectIdentityError {
        path: path.to_path_buf(),
    };
    let mut current = path.to_path_buf();
    for _ in 0..IDENTITY_LINK_HOPS {
        if !is_link(&current) {
            return Ok(current);
        }
        let target = fs::read_link(&current).map_err(|_| refuse())?;
        current = if target.is_absolute() {
            target
        } else {
            current.parent().unwrap_or(Path::new(".")).join(target)
        };
    }
    if is_link(&current) {
        Err(refuse())
    } else {
        Ok(current)
    }
}

/// One canonical identity (F4): full path if it exists, else canonical
/// parent plus name; relative resolves at the cwd. Raw is the last resort.
/// G8: a dangling symlink leaf resolves through its chain first, so
/// aliases share their target's identity (canonical parent of the target
/// plus the target's name when it is missing).
/// # Errors
/// [`ProjectIdentityError`] when the leaf chain exceeds
/// [`IDENTITY_LINK_HOPS`], loops, or cannot be read (H5).
pub fn canonical_project_identity(path: &Path) -> Result<PathBuf, ProjectIdentityError> {
    let resolved = resolve_link_chain(path)?;
    if let Ok(canonical) = fs::canonicalize(&resolved) {
        return Ok(canonical);
    }
    let parent = resolved
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(match (fs::canonicalize(parent), resolved.file_name()) {
        (Ok(dir), Some(name)) => dir.join(name),
        _ => resolved,
    })
}

/// Whether an effect says something a reader of format 1 would draw wrongly:
/// a mask with windows, or a key that takes the screen out.
fn needs_newer_reader(effect: &Effect) -> bool {
    let newer = |name: &String| match effect.name.as_str() {
        // `window_count` and `window0_*` to `window3_*`.
        "mask" => name.starts_with("window") || name == "combine_token",
        "chroma_key" => name.starts_with("screen_") || name == "method_token",
        _ => false,
    };
    effect.parameters.keys().any(newer) || effect.keyframes.keys().any(newer)
}

/// One required-version union for the retained bundle and legacy empty-bundle route.
#[must_use]
pub fn required_format_version(
    document: &Document,
    studio: Option<&crate::bundle::StudioRoot>,
) -> u32 {
    if studio.is_some() {
        return 3;
    }
    let uses_v2 = !document.composites.is_empty()
        || !document.model_assets.is_empty()
        || !document.blender_scenes.is_empty()
        || document.every_clip().any(|clip| {
            matches!(
                clip.content,
                ClipContent::Adjustment
                    | ClipContent::Solid(_)
                    | ClipContent::Shape(_)
                    | ClipContent::Particles(_)
                    | ClipContent::Model(_)
                    | ClipContent::SampleAudio(_)
            ) || (clip.content.title()).is_some_and(|title| title.lettering.is_some())
                || clip.blend_mode != BlendMode::Normal
                || clip.track_matte.is_some()
                || clip.time_remap.is_some()
                || clip.parent.is_some()
                || clip.effects.iter().any(needs_newer_reader)
                || clip.transition_in.as_ref().is_some_and(|transition| {
                    !matches!(
                        transition.name.as_ref(),
                        "crossfade" | "fade_from_black" | "fade_from_white"
                    )
                })
        });
    if uses_v2 { 2 } else { 1 }
}

/// Serialise a document inside the file envelope (`IN2B` §4 rules 1–2).
///
/// The writer stamps the current core format version. A project handed over
/// with a composite shot open is written from its main timeline: a file cannot
/// record which timeline was open.
/// # Errors
/// Returns `ProjectSaveError::Serialize` when the document does not serialise.
pub fn serialize_project_document(document: &Document) -> Result<String, ProjectSaveError> {
    let file = ProjectFile {
        studio: None,
        format_version: PROJECT_FORMAT_VERSION,
        document: document
            .opened_at(MAIN_TIMELINE)
            .unwrap_or_else(|| document.clone()),
    };
    serde_json::to_string_pretty(&file)
        .map_err(|error| ProjectSaveError::Serialize(error.to_string()))
}

/// Compose the halves: serialize, then write (`IN2B` §4 rule 2).
///
/// The fixture-writing tests use this; production `write_project` calls the
/// halves directly so the sidecar flush (which needs the digest) lands
/// between them.
/// # Errors
/// Returns `ProjectSaveError::Serialize` or `ProjectSaveError::Write`.
pub fn write_project_document(
    document: &Document,
    path: &Path,
    previous_store: Option<&LutStore>,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    let json = serialize_project_document(document)?;
    write_project_bytes(&json, document, path, previous_store)
}

/// Write bytes atomically: temp beside the target, then rename (N6/H12).
/// A failed rename removes its temp, best-effort, so failures do not
/// litter the project directory. The temp carries the process id; project
/// writes are synchronous, so no sequence is needed.
///
/// N6.1/J6: the write targets the symlink's resolved path, the temp
/// inherits the existing file's permissions and syncs before the rename,
/// and a permission/sharing rename failure falls back to the pre-H12
/// in-place write — never worse than before H12.
/// # Errors
/// Returns the temp-write, permission, rename, or fallback-write IO error.
pub fn write_file_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_file_atomic_with_rename(path, contents, None)
}

/// Drive the existing rename-refusal seam; available only to test harnesses.
/// # Errors
/// Returns the existing writer's IO error.
#[cfg(any(test, feature = "test-util"))]
pub fn observe_refused_rename(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_file_atomic_with_rename(
        path,
        contents,
        Some(&|temp, target| {
            let attempted = fs::read(temp)?;
            crate::io_observer::note_bytes("rename_refusal_hook", target, Some(&attempted));
            crate::io_observer::note("rename_refusal_injected", target);
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "S0 injected rename refusal",
            ))
        }),
    )
}

/// Whether a rename failure is the permission/sharing kind the atomic
/// write falls back from (N6.1/J6).
fn is_permission_or_sharing(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied || raw_sharing_violation(error)
}

/// Windows' sharing-violation code, which some builds report under a
/// non-permission kind (N6.1/J6). No code elsewhere.
#[cfg(windows)]
fn raw_sharing_violation(error: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION.
    error.raw_os_error() == Some(32)
}

/// Windows' sharing-violation code, which some builds report under a
/// non-permission kind (N6.1/J6). No code elsewhere.
#[cfg(not(windows))]
fn raw_sharing_violation(_error: &std::io::Error) -> bool {
    false
}

/// [`write_file_atomic`] with the rename injected (N6.1/J6): `None`
/// renames for real. The seam exists so the permission-failure fallback
/// has a portable test — no portable fixture fails a real rename.
fn write_file_atomic_with_rename(
    path: &Path,
    contents: &[u8],
    rename: Option<&RefuseRename>,
) -> std::io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    write_file_at(&target, &target, contents, rename)
}

/// Replace a file's bytes where it stands and sync them. Unlike
/// [`crate::sidecar::write_synced`] a failure removes nothing: here `path` may
/// be the person's project, not a temp.
fn overwrite_synced(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    // Rename failed. Check the actual destination before truncating anything.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other(
            "Choose a regular file with a single link.",
        ));
    }
    file.set_len(0)?;
    file.write_all(contents)?;
    file.sync_all()
}

fn write_local_file(
    target: &Path,
    contents: &[u8],
    rename: Option<&RefuseRename>,
    require_vacant: bool,
) -> std::io::Result<()> {
    write_file_checked(target, target, contents, rename, || {
        if require_vacant {
            crate::decision_file::require_vacant(target)?;
        }
        Ok(())
    })
}

pub(crate) fn write_file_at(
    target: &Path,
    fallback: &Path,
    contents: &[u8],
    rename: Option<&RefuseRename>,
) -> std::io::Result<()> {
    write_file_checked(target, fallback, contents, rename, || Ok(()))
}

fn rename_project_file(temp: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    crate::io_observer::check_failure("project_rename", target)?;
    fs::rename(temp, target)
}

fn write_file_checked(
    target: &Path,
    fallback: &Path,
    contents: &[u8],
    rename: Option<&RefuseRename>,
    before_overwrite: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    // The write targets the symlink's resolved path — the temp lands
    // beside the real file and the rename replaces it, so the link
    // itself survives the save. An unresolvable path writes as given.
    // The temp inherits the existing file's permissions, so the mode
    // survives the inode swap. A first save keeps fresh-file perms.
    let permissions = fs::metadata(target).ok().map(|file| file.permissions());
    let mut temp = target.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    // The temp's bytes reach the disk before the rename does, so a crash
    // between the two cannot surface torn bytes (the H9 shape).
    crate::sidecar::write_synced(&temp, contents)?;
    #[cfg(any(test, feature = "test-util"))]
    crate::io_observer::note("temp_write_and_file_sync", &temp);
    if let Some(permissions) = permissions
        && let Err(error) = fs::set_permissions(&temp, permissions)
    {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    let renamed = match rename {
        Some(hook) => hook(&temp, target),
        None => rename_project_file(&temp, target),
    };
    if let Err(error) = renamed {
        if !is_permission_or_sharing(&error) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        if let Err(error) = before_overwrite() {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        // Writing in place empties the old file first. The synced temp stays
        // until the new bytes are on disk, so a full disk, a pulled drive or a
        // crash here cannot leave the person with neither version.
        if let Err(error) = overwrite_synced(fallback, contents) {
            return Err(std::io::Error::new(
                error.kind(),
                format!("{error}. Your latest version is safe in {}", temp.display()),
            ));
        }
        let _ = fs::remove_file(&temp);
        #[cfg(any(test, feature = "test-util"))]
        crate::io_observer::note("in_place_fallback", fallback);
        return Ok(());
    }
    #[cfg(any(test, feature = "test-util"))]
    crate::io_observer::note("rename", target);
    Ok(())
}

/// [`write_project_document`], split so the save path can flush the sidecar
/// (which needs the digest) between serialising and writing, with one
/// serialisation total (`IN2B` §4 rule 2, §2 rule 9).
///
/// The digest in the report is over these exact bytes. `document` rides along
/// for the Save As asset copy only — the bytes on disk come from `json`.
/// # Errors
/// Returns `ProjectSaveError::Write` when the atomic write fails.
pub fn write_project_bytes(
    json: &str,
    document: &Document,
    path: &Path,
    previous_store: Option<&LutStore>,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    write_project_bytes_at(json, document, path, previous_store, None, &[], false)
}

/// Write through the real lock's pinned parent, including sidecar/asset siblings.
/// # Errors
/// Returns a lost-authority or ordinary legacy write failure.
pub fn write_project_bytes_owned(
    json: &str,
    document: &Document,
    writer: &crate::LockfileHandle,
    previous_store: Option<&LutStore>,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    write_pinned(json, document, writer, previous_store, &[], false)
}

/// Save a local session, including models and Blender scenes retained by Undo, Redo and open agent branches.
///
/// # Errors
/// Refuses a lost writer or any failed model or scene transfer before publishing the document.
pub fn write_project_bytes_with_history(
    json: &str,
    document: &Document,
    writer: &crate::LockfileHandle,
    previous_store: Option<&LutStore>,
    cores: &[crate::operation_actor::Core],
) -> Result<ProjectSaveReport, ProjectSaveError> {
    write_pinned(json, document, writer, previous_store, cores, false)
}

/// Publish a local edit, then pair its decisions while both project locks are held.
/// A decision error leaves the timeline saved and is reported separately.
///
/// # Errors
/// Refuses lost write authority or a project that could not be saved.
pub fn write_local_project(
    json: &str,
    document: &Document,
    writer: &crate::LockfileHandle,
    previous_store: Option<&LutStore>,
    cores: &[crate::operation_actor::Core],
    source: Option<&crate::LockfileHandle>,
    decisions: &mut crate::decisions::Local,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    let same_project =
        source.is_some_and(|old| old.resolved_identity() == writer.resolved_identity());
    let selected = decisions.source(source, same_project);
    // A restored journal may own the original name even if the file was missing.
    let first_save = matches!(selected, Ok(None));
    let mut report = write_pinned(
        json,
        document,
        writer,
        previous_store,
        cores,
        !same_project || first_save,
    )?;
    let next = selected.and_then(|previous| match previous {
        Some((log, old)) => log.after_save(old, writer, json.as_bytes()),
        None => crate::decisions::Log::first_save(writer, json.as_bytes()),
    });
    if let Err(reason) = &next {
        report.decision_notice = Some(format!("Project saved. Decisions unavailable. {reason}"));
    }
    decisions.saved(next);
    Ok(report)
}

fn write_pinned(
    json: &str,
    document: &Document,
    writer: &crate::LockfileHandle,
    previous_store: Option<&LutStore>,
    cores: &[crate::operation_actor::Core],
    require_vacant: bool,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    writer.verify().map_err(|_| ProjectSaveError::LockLost {
        path: writer.project_path().to_path_buf(),
    })?;
    #[cfg(any(test, feature = "test-util"))]
    crate::test_hook("legacy_writer_verified");
    let mut report = write_project_bytes_at(
        json,
        document,
        &writer.io_path(),
        previous_store,
        Some(writer.resolved_identity()),
        cores,
        require_vacant,
    )?;
    report.path = writer.project_path().to_path_buf();
    report.lut_store_root = report.lut_store_root.map(|_| {
        writer
            .resolved_identity()
            .with_extension("kinewright-assets")
    });
    Ok(report)
}

fn transfer_models(
    document: &Document,
    cores: &[crate::operation_actor::Core],
    previous: Option<&LutStore>,
    next: Option<&LutStore>,
) -> Result<(), ProjectSaveError> {
    let mut files = crate::operation_history::ModelFiles::new();
    for core in cores {
        files.extend(
            core.model_files()
                .map_err(|error| ProjectSaveError::Write(error.to_string()))?,
        );
    }
    files.extend(
        document
            .model_assets
            .iter()
            .map(|asset| (asset.sha256.clone(), asset.byte_len)),
    );
    if files.is_empty() {
        return Ok(());
    }
    let next = next.map(ModelStore::from_lut_store).ok_or_else(|| {
        ProjectSaveError::Write("Cannot open the destination model folder".into())
    })?;
    // A first save may already have a verified copy at the destination.
    let previous = previous.map(ModelStore::from_lut_store);
    let previous = previous.as_ref().unwrap_or(&next);
    for (hash, length) in files {
        previous.copy_to(&next, &hash, length).map_err(|error| {
            ProjectSaveError::Write(format!("Cannot copy model {hash} ({error})"))
        })?;
    }
    Ok(())
}

fn transfer_scenes(
    document: &Document,
    cores: &[crate::operation_actor::Core],
    previous: Option<&LutStore>,
    next: Option<&LutStore>,
) -> Result<(), ProjectSaveError> {
    let mut files = crate::operation_history::BlenderSceneFiles::new();
    for core in cores {
        files.extend(
            core.blender_scene_files()
                .map_err(|error| ProjectSaveError::Write(error.to_string()))?,
        );
    }
    files.extend(
        document
            .blender_scenes
            .iter()
            .map(|scene| (scene.sha256.clone(), scene.byte_len)),
    );
    if files.is_empty() {
        return Ok(());
    }
    let next = next.ok_or_else(|| {
        ProjectSaveError::Write("Cannot open the destination scene folder".into())
    })?;
    // A first save may already have a verified copy at the destination.
    let previous = previous.unwrap_or(next);
    for (hash, length) in files {
        crate::blender::copy_scene(previous, next, &hash, length).map_err(|error| {
            ProjectSaveError::Write(format!("Cannot copy Blender scene {hash} ({error})"))
        })?;
    }
    Ok(())
}

fn write_project_bytes_at(
    json: &str,
    document: &Document,
    path: &Path,
    previous_store: Option<&LutStore>,
    pinned_identity: Option<&Path>,
    cores: &[crate::operation_actor::Core],
    require_vacant: bool,
) -> Result<ProjectSaveReport, ProjectSaveError> {
    let pinned = pinned_identity.is_some();
    let incoming = crate::bundle::BundleWriteAdmission::from_bytes(None, json.as_bytes().to_vec())
        .map_err(|error| ProjectSaveError::UnsupportedBundle {
            notice: error.to_string(),
        })?;
    incoming.authorize_legacy_write(path)?;
    let (next_store, lut_store_error) = match derive_lut_store(Some(path)) {
        Ok(store) => (store, None),
        Err(reason) => (None, Some(reason)),
    };
    let store_root_changed = match (previous_store, next_store.as_ref()) {
        (Some(previous), Some(next)) => {
            let intended = pinned_identity.map_or_else(
                || next.root().to_path_buf(),
                |path| path.with_extension("kinewright-assets"),
            );
            previous.root() != intended
                && !crate::namespace::paths_match(previous.root(), &intended).unwrap_or(false)
        }
        (None, Some(_)) => true,
        _ => false,
    };
    if store_root_changed || next_store.is_none() {
        let doc = incoming.inspection_document().unwrap_or(document);
        transfer_models(doc, cores, previous_store, next_store.as_ref())?;
        transfer_scenes(doc, cores, previous_store, next_store.as_ref())?;
    }
    (if pinned {
        write_local_file(path, json.as_bytes(), None, require_vacant)
    } else {
        write_file_atomic(path, json.as_bytes())
    })
    .map_err(|error| ProjectSaveError::Write(error.to_string()))?;
    #[cfg(any(test, feature = "test-util"))]
    crate::io_observer::note("project_published", path);
    let mut lut_store_copy_failed = Vec::new();
    if let (Some(previous), Some(next)) = (previous_store, next_store.as_ref())
        && store_root_changed
    {
        let copied = if pinned
            && document.lut_assets.iter().any(|asset| {
                matches!(
                    asset.source,
                    kinewright_core::LutAssetSource::Imported { .. }
                )
            }) {
            let copy = (|| -> std::io::Result<_> {
                let source_root = crate::legacy_io::PinnedDirectory::open(previous.root())?;
                let source =
                    crate::legacy_io::PinnedDirectory::open(&source_root.io_path().join("luts"))?;
                fs::create_dir_all(next.root())?;
                let destination_root = crate::legacy_io::PinnedDirectory::open(next.root())?;
                fs::create_dir_all(destination_root.io_path().join("luts"))?;
                let destination = crate::legacy_io::PinnedDirectory::open(
                    &destination_root.io_path().join("luts"),
                )?;
                #[cfg(any(test, feature = "test-util"))]
                crate::test_hook("legacy_assets_pinned");
                Ok(previous.copy_to_pinned_luts(
                    next,
                    &document.lut_assets,
                    &source.io_path(),
                    &destination.io_path().join("."),
                ))
            })();
            match copy {
                Ok(copied) => copied,
                Err(error) => document
                    .lut_assets
                    .iter()
                    .map(|asset| {
                        (
                            asset.id,
                            Err(kinewright_core::MediaError::Backend(format!(
                                "lut_store_copy_failed: {error}"
                            ))),
                        )
                    })
                    .collect(),
            }
        } else {
            previous.copy_to(next, &document.lut_assets)
        };
        for (asset, result) in copied {
            if let Err(error) = result {
                lut_store_copy_failed.push((asset, error.to_string()));
            }
        }
    }
    Ok(ProjectSaveReport {
        decision_notice: None,
        path: path.to_path_buf(),
        lut_store_root: next_store.map(|store| store.root().to_path_buf()),
        store_root_changed,
        lut_store_copy_failed,
        lut_store_error,
        digest: digest_bytes(json.as_bytes()),
    })
}

/// Load a project file: one read, one parse (`IN2B` §4 rule 2).
///
/// Returns the parsed document, its envelope version and the FNV-1a digest
/// of the file bytes (§2 rule 9 —
/// the sidecar gate reuses it, with no second read).
/// # Errors
/// Returns the read, parse, or validation failure as a string.
pub fn load_document(path: &Path) -> Result<(Document, u32, String), String> {
    let admission = crate::bundle::BundleWriteAdmission::read(path).map_err(|e| e.to_string())?;
    let document = admission.legacy_document().map_err(|e| e.to_string())?;
    document.validate().map_err(|e| e.to_string())?;
    Ok((
        document,
        admission.read_version(),
        digest_bytes(admission.raw_bytes()),
    ))
}

#[cfg(test)]
mod model_tests;

#[cfg(test)]
mod blender_scene_tests;

#[cfg(test)]
mod tests {
    use kinewright_media::test_support::TempDirectory;

    use super::*;

    #[test]
    fn a_refused_local_rename_never_overwrites_a_linked_project() {
        let dir = TempDirectory::new("decisions-links");
        let foreign = dir.path("outside.kinewright");
        for (leaf, hard) in [("link.kinewright", false), ("other.kinewright", true)] {
            let target = dir.path(leaf);
            fs::write(&foreign, b"other project").unwrap();
            fs::write(&target, b"old").unwrap();
            let original = foreign.clone();
            let refused = move |_: &Path, path: &Path| {
                fs::remove_file(path)?;
                if hard {
                    fs::hard_link(&original, path)?;
                } else {
                    std::os::unix::fs::symlink(&original, path)?;
                }
                Err(std::io::ErrorKind::PermissionDenied.into())
            };
            let result = write_local_file(&target, b"edited", Some(&refused), true);
            assert_eq!(fs::read(&foreign).unwrap(), b"other project", "{leaf}");
            assert!(result.is_err());
        }
    }

    #[test]
    fn save_as_cannot_reuse_an_occupied_identity_after_a_refused_rename() {
        use crate::decisions::{Author, Log, Request, parse, read_local_project};
        let dir = TempDirectory::new("decisions-save-as-fallback");
        let path = dir.path("turnover.kinewright");
        let bytes = serialize_project_document(&Document::default()).unwrap();
        fs::write(&path, &bytes).unwrap();
        let writer = crate::lockfile::acquire_gui_project_lock(&path)
            .unwrap()
            .handle;
        let admitted = read_local_project(&writer).unwrap();
        let Request::Change(change) = parse("goal Follow the pass").unwrap() else {
            unreachable!();
        };
        let io = writer.io_path();
        let refused = |_: &Path, _: &Path| Err(std::io::ErrorKind::PermissionDenied.into());
        write_local_file(&io, bytes.as_bytes(), Some(&refused), true).unwrap();
        let saved = Log::open(&writer, &admitted)
            .unwrap()
            .apply(&writer, &admitted, change, Author::Composer)
            .unwrap();
        let log = dir.path("turnover.kinewright-decisions.jsonl");
        let before = fs::read(&log).unwrap();
        let error = write_local_file(&io, bytes.as_bytes(), Some(&refused), true).unwrap_err();
        assert!(error.to_string().contains("decisions"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
        assert_eq!(fs::read(&log).unwrap(), before);
        assert!(saved.view(&writer).is_ok());
        let new_bytes = format!("{bytes} ");
        write_local_file(&io, new_bytes.as_bytes(), Some(&refused), false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), new_bytes.as_bytes());
        let paired = saved
            .after_save(&writer, &writer, new_bytes.as_bytes())
            .unwrap();
        assert_eq!(paired.view(&writer).unwrap().1.len(), 1);
        let paired_bytes = fs::read(&log).unwrap();
        write_local_file(&io, new_bytes.as_bytes(), None, true).unwrap();
        assert_eq!(fs::read(&log).unwrap(), paired_bytes);
        let replaced = read_local_project(&writer).unwrap();
        assert!(
            Log::open(&writer, &replaced)
                .unwrap()
                .view(&writer)
                .is_err()
        );
    }

    /// N6.1/J6: a permission/sharing rename failure falls back to the
    /// pre-H12 in-place write — never worse than before H12 — while any
    /// other rename error still propagates. The failure is injected: no
    /// portable fixture fails a real rename.
    #[test]
    fn project_atomic_write_falls_back_when_rename_is_refused() {
        let dir = TempDirectory::new("in2b-j6-fallback");
        let file = dir.path("edit.kinewright");
        fs::write(&file, b"old").expect("the file writes");
        let refused = |_: &Path, _: &Path| -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected sharing violation",
            ))
        };
        let alias = dir.path("alias.kinewright");
        std::os::unix::fs::symlink(&file, &alias).unwrap();
        write_file_atomic_with_rename(&alias, b"new", Some(&refused))
            .expect("the fallback lands the bytes");
        assert!(alias.is_symlink());
        assert_eq!(
            fs::read(&file).expect("the file reads"),
            b"new",
            "the in-place fallback lands the bytes"
        );
        let torn = |_: &Path, _: &Path| -> std::io::Result<()> {
            Err(std::io::Error::other("injected unsplittable failure"))
        };
        assert!(
            write_file_atomic_with_rename(&file, b"third", Some(&torn)).is_err(),
            "a non-permission rename error still propagates"
        );
        assert_eq!(
            fs::read(&file).expect("the file re-reads"),
            b"new",
            "the propagated failure writes nothing"
        );
        for entry in fs::read_dir(dir.root()).expect("the dir reads") {
            let entry = entry.expect("a readable entry");
            assert!(
                entry.path().extension().is_none_or(|ext| ext != "tmp"),
                "no temp litter: {}",
                entry.file_name().to_string_lossy()
            );
        }
    }

    /// The in-place fallback empties the old file before writing the new one.
    /// If that write fails, the new version must still be on disk somewhere
    /// and the person must be told where.
    #[test]
    fn a_failed_in_place_save_keeps_the_new_version_and_names_it() {
        let dir = TempDirectory::new("save-fallback-keeps-copy");
        let project = dir.path("edit.kinewright");
        fs::write(&project, b"old").expect("the file writes");
        // A directory cannot be opened for writing, on any system.
        let blocked = dir.path("blocked");
        fs::create_dir(&blocked).expect("the directory is made");
        let refused = |_: &Path, _: &Path| -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        let error = write_file_at(&project, &blocked, b"new", Some(&refused))
            .expect_err("the fallback cannot land");
        let kept = fs::read_dir(dir.root())
            .expect("the dir reads")
            .map(|entry| entry.expect("a readable entry").path())
            .find(|path| path.extension().is_some_and(|extension| extension == "tmp"))
            .expect("the synced copy stays");
        assert_eq!(fs::read(&kept).expect("the copy reads"), b"new");
        assert!(
            error.to_string().contains(&kept.display().to_string()),
            "{error}"
        );
        assert_eq!(
            fs::read(&project).expect("the project reads"),
            b"old",
            "and the saved project is untouched"
        );
    }

    /// Studio's record quotas are not for ordinary projects. A long edit must
    /// open, and so save, whatever its size.
    #[test]
    fn a_large_ordinary_project_is_admitted_past_the_studio_quota() {
        let clips = (0..60_000_i64)
            .map(|index| {
                serde_json::json!({
                    "id": index + 1, "asset": 0,
                    "source_range": {"start": 0, "end": 30},
                    "content": {"solid": {"r": 0, "g": 0, "b": 255}},
                    "timeline_start": index * 30, "effects": [], "transition_in": null,
                })
            })
            .collect::<Vec<_>>();
        let mut project = serde_json::to_value(Document::default()).expect("a document");
        project["format_version"] = kinewright_core::PROJECT_FORMAT_VERSION.into();
        project["duration"] = (60_000 * 30).into();
        project["tracks"] = serde_json::json!([{"id": 1, "kind": "Video", "clips": clips}]);
        let bytes = serde_json::to_vec(&project).expect("the project serialises");
        let admitted = crate::bundle::BundleWriteAdmission::from_bytes(None, bytes)
            .expect("an ordinary project has no record quota");
        let document = admitted.legacy_document().expect("it reads back");
        assert_eq!(document.tracks[0].clips.len(), 60_000);
    }

    /// F4: the identity resolves an existing file fully, a missing target
    /// via its canonical parent, a relative spelling against the working
    /// dir — and falls back to the raw path when nothing resolves.
    #[test]
    fn canonical_identity_pins_existing_missing_and_unresolvable() {
        let identity = |path: &Path| canonical_project_identity(path).expect("an identity");
        let dir = TempDirectory::new("aw1-f4-identity");
        let real = dir.path("edit.kinewright");
        fs::write(&real, b"{}").expect("the project writes");
        assert_eq!(
            identity(&real),
            fs::canonicalize(&real).expect("the real path resolves")
        );
        let missing = dir.path("new.kinewright");
        assert_eq!(
            identity(&missing),
            fs::canonicalize(dir.root())
                .expect("the parent resolves")
                .join("new.kinewright")
        );
        let nowhere = Path::new("/no/such/kinewright-dir/edit.kinewright");
        assert_eq!(identity(nowhere), nowhere.to_path_buf());
        let relative = identity(Path::new("missing.kinewright"));
        assert!(
            relative.is_absolute(),
            "relative resolves against the working dir"
        );
        assert_eq!(
            relative.file_name().expect("a file name"),
            "missing.kinewright"
        );
    }

    /// G8: a dangling symlink leaf shares its target's identity.
    #[cfg(unix)]
    #[test]
    fn g8_dangling_leaf_unifies() {
        let dir = TempDirectory::new("aw1-g8-dangling");
        let target = dir.path("real").join("new.kinewright");
        let alias = dir.path("alias.kinewright");
        std::os::unix::fs::symlink(&target, &alias).expect("the dangling link plants");
        assert_eq!(
            canonical_project_identity(&alias),
            canonical_project_identity(&target),
            "a dangling alias shares its target's identity"
        );
    }

    /// H5: a dangling chain of N relative links (`link0 → link1 → … →
    /// missing`) unifies with its target up to the kernel's 40 hops — the
    /// 40th hop's non-link terminal resolves normally — and 41 refuses
    /// typed, as does a cycle: never a silent fallback identity.
    #[cfg(unix)]
    #[test]
    fn h5_link_chain_depth_unifies_to_40_and_refuses_past_it() {
        let dir = TempDirectory::new("aw1-h5-depth");
        let target = canonical_project_identity(&dir.path("missing.kinewright"))
            .expect("the target identity");
        for links in [0_usize, 1, 39, 40, 41] {
            let chain = dir.path(&format!("chain-{links}"));
            fs::create_dir(&chain).expect("the chain dir creates");
            for hop in 0..links {
                let next = if hop + 1 == links {
                    Path::new("..").join("missing.kinewright")
                } else {
                    PathBuf::from(format!("link{}", hop + 1))
                };
                std::os::unix::fs::symlink(next, chain.join(format!("link{hop}")))
                    .expect("a relative link plants");
            }
            let head = if links == 0 {
                dir.path("missing.kinewright")
            } else {
                chain.join("link0")
            };
            let got = canonical_project_identity(&head);
            if links <= 40 {
                assert_eq!(got.as_ref(), Ok(&target), "{links} links unify");
            } else {
                assert_eq!(got, Err(ProjectIdentityError { path: head }), "41 refuse");
            }
        }
        let loop_a = dir.path("loop-a");
        let loop_b = dir.path("loop-b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).expect("loop a plants");
        std::os::unix::fs::symlink(&loop_a, &loop_b).expect("loop b plants");
        assert!(
            canonical_project_identity(&loop_a).is_err(),
            "a cycle refuses typed"
        );
        let refused = crate::lockfile::acquire_project_lock_with_policy(
            &dir.path("chain-41").join("link0"),
            crate::lockfile::LockMode::Headless,
            "http://127.0.0.1:9/mcp",
            &dir.path("recovery"),
            1,
            std::time::Duration::ZERO,
        );
        assert!(
            matches!(refused, Err(crate::lockfile::LockfileError::Identity(_))),
            "the lock refuses typed, creating nothing"
        );
    }

    fn document_with_video_clip() -> Document {
        use kinewright_core::{
            AssetId, MediaAsset, MediaKind, MediaSourceFingerprint, Operation, Rational, TimeCode,
            Track, TrackId, TrackKind, Transition,
        };
        let mut doc = Document {
            fps: Rational::new(30, 1).expect("30 fps"),
            ..Document::default()
        };
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("a1.mp4"),
            name: "a1".to_owned(),
            duration: TimeCode(600),
            fps: Rational::new(30, 1).expect("30 fps"),
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let track = Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        Operation::AddTrack { track }
            .apply(&mut doc)
            .expect("the track adds");
        Operation::AddAsset { asset }
            .apply(&mut doc)
            .expect("the asset adds");
        for at in [0, 60, 120, 180] {
            Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(at),
                source: TimeCode(0)..TimeCode(60),
            }
            .apply(&mut doc)
            .expect("the clip adds");
        }
        let ids: Vec<_> = doc.tracks[0].clips.iter().map(|clip| clip.id).collect();
        for (clip, name) in
            ids.into_iter()
                .skip(1)
                .zip(["crossfade", "fade_from_black", "fade_from_white"])
        {
            Operation::AddTransition {
                clip,
                transition: Transition {
                    name: name.into(),
                    duration: TimeCode(10),
                },
            }
            .apply(&mut doc)
            .expect("an M20 transition adds");
        }
        doc
    }

    /// The four MO2 R7 features on `document_with_video_clip`, each with the clip
    /// that carries it: an adjustment, a solid, a non-`normal` blend and a
    /// geometric transition.
    fn mo2_feature_documents() -> Vec<(&'static str, Document, kinewright_core::ClipId)> {
        use kinewright_core::{BlendMode, Operation, SolidColor, TimeCode, TrackId, Transition};
        let v1 = document_with_video_clip();
        let first = v1.tracks[0].clips[0].id;
        let features = [
            (
                "adjustment",
                Operation::AddAdjustmentClip {
                    track: TrackId(1),
                    timeline_start: TimeCode(240),
                    duration: TimeCode(30),
                    effects: Vec::new(),
                },
            ),
            (
                "solid",
                Operation::AddSolidClip {
                    track: TrackId(1),
                    timeline_start: TimeCode(240),
                    duration: TimeCode(30),
                    color: SolidColor { r: 1, g: 2, b: 3 },
                },
            ),
            (
                "blend",
                Operation::SetClipBlendMode {
                    clip: first,
                    blend_mode: BlendMode::Screen,
                },
            ),
            (
                "transition",
                Operation::AddTransition {
                    clip: first,
                    transition: Transition {
                        name: "push_left".into(),
                        duration: TimeCode(10),
                    },
                },
            ),
        ];
        features
            .into_iter()
            .map(|(name, feature)| {
                let mut doc = v1.clone();
                feature.apply(&mut doc).expect("the MO2 feature applies");
                let carrier = doc.tracks[0]
                    .clips
                    .iter()
                    .find(|clip| {
                        clip.content != kinewright_core::ClipContent::Media
                            || !clip.blend_mode.is_normal()
                            || clip
                                .transition_in
                                .as_ref()
                                .is_some_and(|transition| transition.name.as_ref() == "push_left")
                    })
                    .expect("one clip carries the feature")
                    .id;
                (name, doc, carrier)
            })
            .collect()
    }

    /// An unknown field on a clip refuses before projection, and the refused file keeps its bytes.
    #[test]
    fn unknown_blend_field_is_refused_and_the_file_is_untouched() {
        let (_, blended, _) = mo2_feature_documents()
            .into_iter()
            .find(|(name, ..)| *name == "blend")
            .unwrap();
        let saved = serialize_project_document(&blended).unwrap();
        assert!(saved.contains("\"blend_mode\": \"screen\""));
        let bytes = saved.replace("\"blend_mode\": \"screen\"", "\"future_blend\": \"screen\"");
        let directory = TempDirectory::new("unknown-blend-field");
        let path = directory.path("edit.kinewright");
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
    }
}

#[cfg(test)]
mod current_format_tests {
    use super::*;
    #[test]
    fn current_project_envelope_refuses_unknown_fields() {
        let mut wire: serde_json::Value =
            serde_json::from_str(&serialize_project_document(&Document::default()).unwrap())
                .unwrap();
        wire.as_object_mut()
            .unwrap()
            .insert("unexpected_root".into(), true.into());
        let error = serde_json::from_value::<ProjectFile>(wire).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unknown field `unexpected_root`")
        );
    }

    #[test]
    fn a_project_with_a_shot_open_is_written_from_its_main_timeline() {
        use kinewright_core::{
            CompositeId, Operation, SolidColor, TimeCode, Track, TrackId, TrackKind, apply_batch,
        };
        let track = TrackId(1);
        let mut project = Document::default();
        apply_batch(
            &mut project,
            &[
                Operation::AddTrack {
                    track: Track {
                        id: track,
                        kind: TrackKind::Video,
                        name: None,
                        sync_lock: true,
                        clips: Vec::new(),
                    },
                },
                Operation::AddSolidClip {
                    track,
                    timeline_start: TimeCode(30),
                    duration: TimeCode(60),
                    color: SolidColor { r: 9, g: 9, b: 9 },
                },
            ],
        )
        .unwrap();
        let clips = vec![project.tracks[0].clips[0].id];
        apply_batch(
            &mut project,
            &[Operation::MakeComposite {
                composite: CompositeId(1),
                name: "Shot".into(),
                clips,
            }],
        )
        .unwrap();
        let open = project.opened_at(CompositeId(1)).unwrap();
        assert_ne!(open.tracks, project.tracks);
        let written = serialize_project_document(&open).unwrap();
        assert_eq!(written, serialize_project_document(&project).unwrap());
        let read: ProjectFile = serde_json::from_str(&written).unwrap();
        assert_eq!(read.document, project);
        read.document.validate().unwrap();
    }

    #[test]
    fn plain_writer_stamps_the_current_version() {
        let encoded = serialize_project_document(&Document::default()).unwrap();
        let current: ProjectFile = serde_json::from_str(&encoded).unwrap();
        assert_eq!(current.format_version, PROJECT_FORMAT_VERSION);
        assert_eq!(current.document, Document::default());
    }
}
