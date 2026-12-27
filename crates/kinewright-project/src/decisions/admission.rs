use std::path::Path;

use crate::{LockfileHandle, bundle::BundleWriteAdmission, storage_budget::StorageLimits};

/// Reads the saved local project for a standalone decisions command.
///
/// # Errors
///
/// Refuses a lost writer, an unsupported project, a pending Studio activation,
/// or a file beyond the terminal reader's size limit.
pub fn read_local_project(owner: &LockfileHandle) -> Result<BundleWriteAdmission, String> {
    owner.verify().map_err(|e| e.to_string())?;
    let admission = read_candidate(&owner.io_path(), owner.resolved_identity())?;
    owner.verify().map_err(|e| e.to_string())?;
    Ok(admission)
}

pub(crate) fn read_candidate(path: &Path, identity: &Path) -> Result<BundleWriteAdmission, String> {
    let file = crate::recovery::open_regular(path, false)
        .map_err(|e| e.to_string())?
        .ok_or("Choose a regular project file.")?;
    let limit = StorageLimits::default().control_bytes;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err("Choose a project file without hard links.".into());
    }
    if metadata.len() > limit {
        return Err("This project is too large for the decisions command.".into());
    }
    let bytes = crate::bundle_recovery::bounded_bytes(file, limit).map_err(|e| e.to_string())?;
    let admission = BundleWriteAdmission::from_bytes(Some(identity.into()), bytes)
        .map_err(|e| e.to_string())?;
    check_local(identity, &admission)?;
    Ok(admission)
}

pub(super) fn check(
    owner: &LockfileHandle,
    admission: &BundleWriteAdmission,
) -> Result<(), String> {
    owner.verify().map_err(|e| e.to_string())?;
    if !admission
        .source()
        .is_some_and(|source| owner.names_project(source))
    {
        return Err("Decisions require the saved project.".into());
    }
    check_local(owner.resolved_identity(), admission)
}

fn check_local(identity: &Path, admission: &BundleWriteAdmission) -> Result<(), String> {
    admission.require_supported().map_err(|e| e.to_string())?;
    if admission.is_studio() {
        return Err("Decisions are unavailable in Studio.".into());
    }
    crate::bundle::refuse_activation_journal(identity).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lockfile::acquire_gui_project_lock;
    use kinewright_core::Document;
    use kinewright_media::test_support::TempDirectory;
    use std::{fs, os::unix::fs::symlink};

    fn project(directory: &TempDirectory) -> LockfileHandle {
        let path = directory.path("turnover.kinewright");
        let bytes = crate::serialize_project_document(&Document::default()).unwrap();
        fs::write(&path, bytes).unwrap();
        acquire_gui_project_lock(&path).unwrap().handle
    }

    #[test]
    fn decisions_require_a_supported_local_file_and_no_pending_studio_activation() {
        let directory = TempDirectory::new("decision-admission");
        let writer = project(&directory);
        let admitted = read_local_project(&writer).unwrap();
        assert_eq!(admitted.source(), Some(writer.resolved_identity()));
        assert_eq!(admitted.raw_bytes(), fs::read(writer.io_path()).unwrap());
        let mut newer: crate::ProjectFile = serde_json::from_slice(admitted.raw_bytes()).unwrap();
        newer.format_version = u32::MAX;
        fs::write(writer.io_path(), serde_json::to_vec(&newer).unwrap()).unwrap();
        assert!(read_local_project(&writer).is_err());

        fs::write(writer.io_path(), admitted.raw_bytes()).unwrap();
        let journal = directory.path("turnover.kinewright-assets/studio/recovery/inventory");
        fs::create_dir_all(&journal).unwrap();
        assert!(read_local_project(&writer).unwrap_err().contains("Studio"));
    }

    #[test]
    fn a_supported_studio_bundle_cannot_open_a_local_decision_log() {
        let directory = TempDirectory::new("decision-studio");
        let writer = project(&directory);
        let studio = include_bytes!(
            "../../../kinewright-agent/tests/fixtures/ja/s1-v3-bundle/studio.kinewright"
        );
        fs::write(writer.io_path(), studio).unwrap();
        let admission = BundleWriteAdmission::read(writer.resolved_identity()).unwrap();
        assert!(admission.is_studio());
        let err = crate::decisions::Log::open(&writer, &admission).unwrap_err();
        assert_eq!(err, "Decisions are unavailable in Studio.");
        assert_eq!(read_local_project(&writer).unwrap_err(), err);
        assert!(
            !directory
                .path("turnover.kinewright-decisions.jsonl")
                .exists()
        );
    }

    #[test]
    fn a_replacement_link_cannot_redirect_the_project_read() {
        let directory = TempDirectory::new("decision-redirect");
        let writer = project(&directory);
        let other = directory.path("other.kinewright");
        fs::rename(writer.io_path(), &other).unwrap();
        symlink(other, writer.io_path()).unwrap();
        assert!(read_local_project(&writer).is_err());
    }

    #[test]
    fn a_large_project_is_refused_before_decoding_for_the_terminal() {
        let directory = TempDirectory::new("decision-read-limit");
        let writer = project(&directory);
        fs::File::create(writer.io_path())
            .unwrap()
            .set_len(StorageLimits::default().control_bytes + 1)
            .unwrap();
        assert!(
            read_local_project(&writer)
                .unwrap_err()
                .contains("too large")
        );
    }
}
