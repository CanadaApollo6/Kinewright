//! Headless save orchestration (AW1 §2): serialize → sidecar flush →
//! project bytes. No journal step: headless owns no journals, and only a
//! session that replayed recovery data may retire one (AF3) — an
//! unreplayed pending journal always survives a headless save.

use std::path::Path;

use kinewright_core::{Document, TimelineRevision};
use kinewright_media::LutStore;

use crate::{
    lockfile::LockfileHandle,
    project::{ProjectSaveError, ProjectSaveReport, serialize_project_document},
    session::{SidecarSession, rollback_sidecar_write, snapshot_sidecar_rollback},
    sidecar::{
        FlushOutcome, digest_bytes, refuse_sidecar, sidecar_path_for_project,
        sidecar_write_failed_observation,
    },
};

/// What one headless save did.
pub struct HeadlessSaveReport {
    pub project: ProjectSaveReport,
    /// The sidecar flush: `Err` holds a failed flush's IO error, which
    /// never fails the save (`IN2B` §2 rule 6).
    pub sidecar: Result<FlushOutcome, String>,
}

/// Save a document headless (joining flush on every save, R6). Refuses
/// fail-closed for an unloaded session. `lock` is the held project lock,
/// verified before any write (G9) — including a save to a fresh path (a
/// save-as/first-save transfer): a journal for an identity is created or
/// renamed only while holding that identity's lock (G10). With `None`, this
/// call claims and retains the real writer before any mutation.
/// # Errors
/// `SessionNotLoaded`, `Serialize`, `Write`, or `LockLost`.
#[allow(clippy::too_many_arguments)]
pub fn save_headless(
    document: &Document,
    admission: &crate::bundle::BundleWriteAdmission,
    path: &Path,
    previous_store: Option<&LutStore>,
    sidecar: &mut SidecarSession,
    previous_digest: &str,
    revision: TimelineRevision,
    recovery_dir: &Path,
    lock: Option<&LockfileHandle>,
) -> Result<HeadlessSaveReport, ProjectSaveError> {
    if lock.is_some_and(|writer| writer.verify().is_err()) {
        return Err(ProjectSaveError::LockLost {
            path: path.to_path_buf(),
        });
    }
    admission.authorize_legacy_write(path)?;
    if sidecar.established.is_empty() {
        return Err(ProjectSaveError::SessionNotLoaded);
    }
    let existing = sidecar
        .authority
        .as_ref()
        .filter(|writer| writer.names_project(path));
    let inherited = lock.or(existing);
    let temporary = inherited.is_none();
    let writer = match inherited {
        Some(writer) => writer.clone(),
        None => {
            crate::lockfile::acquire_gui_project_lock(path)
                .map_err(|e| ProjectSaveError::Write(e.to_string()))?
                .handle
        }
    };
    if writer.verify().is_err() || !writer.names_project(path) {
        if temporary {
            release_temporary_writer(writer);
        }
        return Err(ProjectSaveError::LockLost {
            path: path.to_path_buf(),
        });
    }
    #[cfg(any(test, feature = "test-util"))]
    crate::test_hook("legacy_save_verified");
    let old_authority = sidecar.authority.replace(writer.clone());
    let prior_decisions = sidecar.decisions.clone();
    let borrowed = if old_authority.is_none() {
        sidecar
            .decisions
            .open_source(&writer, admission, recovery_dir)
    } else {
        None
    };
    let source = old_authority.as_ref().or(borrowed.as_ref()).or_else(|| {
        admission
            .source()
            .filter(|path| writer.names_project(path))
            .map(|_| &writer)
    });
    if let Some(source) = source {
        sidecar.decisions.load(source, admission);
    }
    let result = save_legacy_owned(
        document,
        previous_store,
        sidecar,
        previous_digest,
        revision,
        &writer,
        source,
    );
    if let Some(source) = borrowed {
        release_temporary_writer(source);
    }
    if result.is_err() {
        sidecar.authority = old_authority;
        if temporary {
            release_temporary_writer(writer);
        }
        sidecar.decisions = prior_decisions;
    } else if let Some(previous) = old_authority {
        previous.release_if_last();
    }
    result.map(|mut report| {
        report.project.path = path.to_path_buf();
        report
    })
}

fn release_temporary_writer(writer: LockfileHandle) {
    if let Err(error) = writer.release() {
        eprintln!("Could not release the temporary project claim. {error}");
    }
}

fn save_legacy_owned(
    document: &Document,
    previous_store: Option<&LutStore>,
    sidecar: &mut SidecarSession,
    previous_digest: &str,
    revision: TimelineRevision,
    writer: &LockfileHandle,
    source: Option<&LockfileHandle>,
) -> Result<HeadlessSaveReport, ProjectSaveError> {
    let path = writer.project_path();
    let json = serialize_project_document(document)?;
    let new_digest = digest_bytes(json.as_bytes());
    // N6/H12+J2 (as in `write_project`): snapshot for rollback.
    let rollback_sidecar = sidecar_path_for_project(Some(path));
    let mut rollback_snapshot = snapshot_sidecar_rollback(rollback_sidecar.as_deref(), sidecar);
    let sidecar_outcome =
        match sidecar.flush_incidents(Some(path), &new_digest, previous_digest, |_| None) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                let mut log = sidecar
                    .incidents
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = log.observe(sidecar_write_failed_observation(
                    error.to_string(),
                    revision,
                ));
                Err(error.to_string())
            }
        };
    // G3 preserve-and-replace (as in `write_project`): an occupied stem's
    // foreign history moves aside with the reopen path's `.bak` naming,
    // then the paired sidecar flushes onto the fresh stem. Either structural
    // failure fails the save — never an unpaired success.
    let sidecar_outcome = match sidecar_outcome {
        Ok(FlushOutcome::Occupied) => {
            let stem = sidecar_path_for_project(Some(&writer.io_path())).ok_or_else(|| {
                ProjectSaveError::Write("an occupied flush derived no stem".into())
            })?;
            let moved = refuse_sidecar(&stem)
                .map_err(|error| ProjectSaveError::Write(error.to_string()))?;
            rollback_snapshot.note_moved_aside(moved);
            match sidecar.flush_incidents(Some(path), &new_digest, previous_digest, |_| None) {
                Ok(FlushOutcome::Written(report)) => Ok(FlushOutcome::Written(report)),
                Err(error) => {
                    let mut log = sidecar
                        .incidents
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = log.observe(sidecar_write_failed_observation(
                        error.to_string(),
                        revision,
                    ));
                    Err(error.to_string())
                }
                Ok(_) => {
                    return Err(ProjectSaveError::Write(
                        "the sidecar stem was re-occupied during Save As; \
                         not writing an unpaired project"
                            .to_owned(),
                    ));
                }
            }
        }
        outcome => outcome,
    };
    let project = match crate::project::write_local_project(
        &json,
        document,
        writer,
        previous_store,
        &[],
        source,
        &mut sidecar.decisions,
    ) {
        Ok(report) => report,
        Err(error) => {
            rollback_sidecar_write(rollback_snapshot, sidecar);
            return Err(error);
        }
    };
    // Landed bytes establish the stem (as in `adopt_saved_path`), even past
    // a benign skipped flush — later saves pair.
    if let Some(stem) = sidecar_path_for_project(Some(path)) {
        sidecar.established.insert(stem);
    }
    new_digest.clone_into(&mut sidecar.saved_digest);
    // Headless never retires an unreplayed journal.
    Ok(HeadlessSaveReport {
        project,
        sidecar: sidecar_outcome,
    })
}

/// Save an explicitly activated Studio bundle without a GUI/sidecar session.
/// Capability and raw admission precede Core replay and every store mutation.
/// # Errors
/// Refuses unsupported profiles, source/destination changes, incomplete inputs or graph publication.
pub fn save_headless_bundle(
    path: &Path,
    admission: crate::bundle::BundleWriteAdmission,
    core: &crate::operation_actor::Core,
    inputs: Option<&crate::bundle_records::ObjectRef>,
) -> Result<crate::bundle::BundleSaveReport, crate::bundle::BundleError> {
    crate::editing_session::Ja1EditingSession::activate(path, admission, core, inputs)?
        .save_active()
}

#[cfg(test)]
mod tests {
    use kinewright_core::{IncidentCode, IncidentObservation, IncidentSubject, LabelIncident};
    use kinewright_media::test_support::TempDirectory;

    use crate::{
        project::{ProjectSaveError, load_document, write_project_document},
        recovery::{journal_file_name, pending_journal_for_project},
        session::LoadedSidecarSession,
        sidecar::{
            FlushOutcome, SidecarLoad, SidecarMode, build_sidecar_bytes, digest_bytes,
            load_sidecar, sidecar_path_for_project,
        },
    };

    use super::*;

    #[test]
    fn headless_decisions_survive_a_save_and_fork_with_their_project() {
        use crate::decisions::{Author, Log, Request, parse, read_local_project};
        let dir = TempDirectory::new("headless-decisions");
        let path = dir.path("turnover.kinewright");
        let second = dir.path("alternate.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        let doc = Document::default();
        write_project_document(&doc, &path, None).unwrap();
        let writer = crate::lockfile::acquire_gui_project_lock(&path)
            .unwrap()
            .handle;
        let (mut sidecar, admission) = loaded_session(&path);
        let Request::Change(change) =
            parse("avoid Freeze during the pass | Hides the ball").unwrap()
        else {
            unreachable!()
        };
        let log = Log::open(&writer, &admission)
            .unwrap()
            .apply(&writer, &admission, change, Author::Terminal)
            .unwrap();
        let (head, history) = log.view(&writer).unwrap();
        sidecar.authority = Some(writer.clone());

        for target in [&path, &second] {
            let prev = sidecar.saved_digest.clone();
            let report = save_headless(
                &doc,
                &admission,
                target,
                None,
                &mut sidecar,
                &prev,
                TimelineRevision::default(),
                &recovery,
                None,
            )
            .unwrap();
            assert_eq!(report.project.decision_notice, None);
            let owner = sidecar.authority.as_ref().unwrap();
            let admitted = read_local_project(owner).unwrap();
            let (token, events) = Log::open(owner, &admitted).unwrap().view(owner).unwrap();
            assert_eq!(token == head, target == &path);
            assert_eq!(events.encode(), history.encode());
        }
        assert!(
            writer.discovery.exists(),
            "the caller still holds the source"
        );
        let on_disk = read_local_project(&writer).unwrap();
        assert_eq!(
            Log::open(&writer, &on_disk)
                .unwrap()
                .view(&writer)
                .unwrap()
                .0,
            head
        );
    }

    #[test]
    fn save_as_releases_the_source_held_by_the_session_alone() {
        let dir = TempDirectory::new("decisions-save-retire");
        let path = dir.path("original.kinewright");
        let second = dir.path("copy.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        let doc = Document::default();
        write_project_document(&doc, &path, None).unwrap();
        let (mut sidecar, mut admission) = loaded_session(&path);
        for target in [&path, &second] {
            let prev = sidecar.saved_digest.clone();
            let report = save_headless(
                &doc,
                &admission,
                target,
                None,
                &mut sidecar,
                &prev,
                TimelineRevision::default(),
                &recovery,
                None,
            )
            .unwrap();
            assert_eq!(report.project.decision_notice, None);
            let owner = sidecar.authority.as_ref().unwrap();
            assert!(owner.discovery.exists());
            admission = crate::decisions::read_local_project(owner).unwrap();
        }
        let reopened = crate::lockfile::acquire_gui_project_lock(&path).unwrap();
        assert!(
            reopened.reclaimed.is_none(),
            "Save As left the source claim behind"
        );
        reopened.handle.release().unwrap();
    }

    #[test]
    fn headless_save_as_keeps_occupied_decisions_separate_and_reports_the_saved_timeline() {
        let dir = TempDirectory::new("headless-assigned-stem");
        let path = dir.path("old.kinewright");
        let target = dir.path("new.kinewright");
        let log = dir.path("new.kinewright-decisions.jsonl");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        let doc = Document::default();
        write_project_document(&doc, &path, None).unwrap();
        let (mut session, admission) = loaded_session(&path);
        session.authority = Some(
            crate::lockfile::acquire_gui_project_lock(&path)
                .unwrap()
                .handle,
        );
        std::fs::write(&log, b"keep this file").unwrap();
        let report = save_headless(
            &doc,
            &admission,
            &target,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .unwrap();
        assert!(report.project.decision_notice.is_some());
        assert_eq!(std::fs::read(log).unwrap(), b"keep this file");
        assert_eq!(load_document(&target).unwrap().0, doc);
    }

    #[test]
    fn headless_save_as_can_claim_the_source_before_its_first_save() {
        use crate::decisions::{Author, Log, Request, parse, read_local_project};
        let dir = TempDirectory::new("decisions-save-as-source");
        let a = dir.path("source.kinewright");
        let b = dir.path("copy.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        let doc = Document::default();
        write_project_document(&doc, &a, None).unwrap();
        let (mut sidecar, admission) = loaded_session(&a);
        assert!(sidecar.authority.is_none());
        let writer = crate::lockfile::acquire_gui_project_lock(&a)
            .unwrap()
            .handle;
        let Request::Change(change) = parse("style Sentence case").unwrap() else {
            unreachable!()
        };
        let initial = Log::open(&writer, &admission)
            .unwrap()
            .apply(&writer, &admission, change, Author::Composer)
            .unwrap();
        let (head, entries) = initial.view(&writer).unwrap();
        writer.release().unwrap();
        let before = std::fs::read(dir.path("source.kinewright-decisions.jsonl")).unwrap();
        let source_claim = crate::lockfile::discovery_path_for_project(Some(&a)).unwrap();
        let target_claim = crate::lockfile::discovery_path_for_project(Some(&b)).unwrap();
        let result = crate::io_observer::fail_once("project_rename", || {
            save_headless(
                &doc,
                &admission,
                &b,
                None,
                &mut sidecar,
                "",
                TimelineRevision::default(),
                &recovery,
                None,
            )
        });
        assert!(
            matches!(result, Err(ProjectSaveError::Write(ref message)) if message.contains("project_rename"))
        );
        assert!(sidecar.authority.is_none());
        assert!(
            !source_claim.exists(),
            "temporary source lock after failed Save As"
        );
        assert!(
            !target_claim.exists(),
            "temporary destination lock after failed Save As"
        );
        assert!(!b.exists());
        let report = save_headless(
            &doc,
            &admission,
            &b,
            None,
            &mut sidecar,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .unwrap();
        assert_eq!(report.project.decision_notice, None);
        let target = sidecar.authority.as_ref().unwrap();
        let (actual, copied) = Log::open(target, &read_local_project(target).unwrap())
            .unwrap()
            .view(target)
            .unwrap();
        assert!(
            !source_claim.exists(),
            "temporary source lock after Save As"
        );
        assert!(target_claim.exists());
        assert_eq!(sidecar.decisions.log().unwrap().warning(), None);
        assert_ne!(actual, head);
        assert_eq!(copied.encode(), entries.encode());
        assert_eq!(
            std::fs::read(dir.path("source.kinewright-decisions.jsonl")).unwrap(),
            before
        );
    }

    #[test]
    fn an_unsaved_or_busy_source_cannot_use_the_destination_as_its_own_writer() {
        let dir = TempDirectory::new("decisions-busy-source");
        let source = dir.path("original.kinewright");
        let target = dir.path("alternate.kinewright");
        let log = dir.path("alternate.kinewright-decisions.jsonl");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        write_project_document(&Document::default(), &target, None).unwrap();
        std::fs::write(&log, b"other history").unwrap();
        let before = std::fs::read(&target).unwrap();
        for busy in [false, true] {
            let owner = busy.then(|| {
                write_project_document(&Document::default(), &source, None).unwrap();
                crate::lockfile::acquire_gui_project_lock(&source)
                    .unwrap()
                    .handle
            });
            let (mut sidecar, admission) = loaded_session(&source);
            let result = crate::io_observer::fail_native_once(
                "project_rename",
                rustix::io::Errno::ACCESS.raw_os_error(),
                || {
                    save_headless(
                        &Document::default(),
                        &admission,
                        &target,
                        None,
                        &mut sidecar,
                        "",
                        TimelineRevision::default(),
                        &recovery,
                        None,
                    )
                },
            );
            assert!(
                matches!(result, Err(ProjectSaveError::Write(ref reason)) if reason.contains("decisions"))
            );
            assert!(sidecar.authority.is_none());
            assert_eq!(std::fs::read(&target).unwrap(), before);
            assert_eq!(std::fs::read(&log).unwrap(), b"other history");
            if let Some(owner) = owner {
                owner.verify().unwrap();
                owner.release().unwrap();
            }
        }
    }

    #[test]
    fn saving_a_suspended_session_keeps_local_decisions_unavailable() {
        let dir = TempDirectory::new("decisions-suspended");
        let project = dir.path("cut.kinewright");
        let doc = Document::default();
        write_project_document(&doc, &project, None).unwrap();
        let incidents = sidecar_path_for_project(Some(&project)).unwrap();
        std::fs::write(&incidents, b"damaged").unwrap();
        let admission = crate::bundle::BundleWriteAdmission::read(&project).unwrap();
        let writer = crate::lockfile::acquire_gui_project_lock(&project)
            .unwrap()
            .handle;
        let digest = digest_bytes(&std::fs::read(&project).unwrap());
        let refused = |_: &Path, _: &Path| Err(std::io::ErrorKind::PermissionDenied.into());
        let mut sidecar = SidecarSession::load_owned(
            &SidecarMode::Load {
                project_digest: digest.clone(),
            },
            Some(&project),
            std::sync::Arc::new(std::sync::RwLock::new(
                kinewright_core::IncidentLog::with_start(std::time::Instant::now(), None),
            )),
            TimelineRevision::default(),
            None,
            Some(&refused),
            Some(writer.clone()),
        )
        .session;
        assert!(sidecar.sidecar_suspended);
        let report = save_headless(
            &doc,
            &admission,
            &project,
            None,
            &mut sidecar,
            &digest,
            TimelineRevision::default(),
            dir.root(),
            Some(&writer),
        )
        .unwrap();
        assert!(sidecar.decisions.log().is_err());
        assert!(report.project.decision_notice.is_some());
        assert_eq!(std::fs::read(incidents).unwrap(), b"damaged");
        assert!(!dir.path("cut.kinewright-decisions.jsonl").exists());
        writer.release().unwrap();
    }

    #[test]
    fn headless_save_with_damaged_decisions_does_not_replace_the_history() {
        let dir = TempDirectory::new("decisions-invalid-save");
        let project = dir.path("broken.kinewright");
        let log = dir.path("broken.kinewright-decisions.jsonl");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        write_project_document(&Document::default(), &project, None).unwrap();
        let (mut sidecar, _) = loaded_session(&project);
        std::fs::write(&log, b"truncated").unwrap();
        let mut changed = Document::default();
        changed.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(1),
            position: kinewright_core::TimeCode::ZERO,
            label: "New title".into(),
            color_token: 0,
        });
        for title in ["First edit", "Another edit"] {
            let admission = crate::bundle::BundleWriteAdmission::read(&project).unwrap();
            title.clone_into(&mut changed.markers[0].label);
            let previous = sidecar.saved_digest.clone();
            let report = crate::io_observer::fail_native_once(
                "project_rename",
                rustix::io::Errno::ACCESS.raw_os_error(),
                || {
                    save_headless(
                        &changed,
                        &admission,
                        &project,
                        None,
                        &mut sidecar,
                        &previous,
                        TimelineRevision::default(),
                        &recovery,
                        None,
                    )
                },
            )
            .unwrap();
            assert!(report.project.decision_notice.is_some());
            assert_eq!(std::fs::read(&log).unwrap(), b"truncated");
            assert_eq!(load_document(&project).unwrap().0, changed);
        }
    }

    fn exact_tree(path: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn visit(
            root: &Path,
            path: &Path,
            rows: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
        ) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() {
                    rows.insert(path.strip_prefix(root).unwrap().to_path_buf(), vec![]);
                    visit(root, &path, rows);
                } else {
                    assert!(metadata.is_file());
                    rows.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        std::fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut rows = std::collections::BTreeMap::new();
        visit(path, path, &mut rows);
        rows
    }
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "each refused route checks the full before and after inventory"
    )]
    fn current_studio_save_and_plain_save_as_refuse_before_any_mutation() {
        use crate::bundle::BundleWriteAdmission;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let temp = TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "ja-s1-headless-admission",
        );
        let recovery = temp.path("recovery");
        std::fs::create_dir(&recovery).unwrap();
        let control = temp.path("control.kinewright");
        write_project_document(&Document::default(), &control, None).unwrap();
        let (mut session, _) = loaded_session(&control);
        note(&session, "eligible pending sidecar record");
        let renames = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&renames);
        session.sidecar_writer.set_rename_hook(Arc::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        }));
        let legacy = serialize_project_document(&Document::default()).unwrap();
        let sample = include_bytes!(
            "../../kinewright-agent/tests/fixtures/ja/s1-v3-bundle/studio.kinewright"
        );
        for (case, source_bytes, dest_bytes, same) in [
            (
                "plain-studio",
                legacy.as_bytes(),
                Some(sample.as_slice()),
                false,
            ),
            ("studio-new", sample.as_slice(), None, false),
            (
                "studio-existing",
                sample.as_slice(),
                Some(legacy.as_bytes()),
                false,
            ),
            ("studio-same", sample.as_slice(), None, true),
        ] {
            let source = temp.path(&format!("{case}/source/studio.kinewright"));
            let target = if same {
                source.clone()
            } else {
                temp.path(&format!("{case}/target/studio.kinewright"))
            };
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&source, source_bytes).unwrap();
            if let Some(bytes) = dest_bytes {
                std::fs::write(&target, bytes).unwrap();
            }
            let admission = BundleWriteAdmission::read(&source).unwrap();
            let retained = admission.clone();
            for (index, path) in [&source, &target].into_iter().enumerate() {
                let assets = path.with_extension("kinewright-assets");
                std::fs::create_dir_all(&assets).unwrap();
                if std::fs::read(path).is_ok_and(|bytes| bytes.as_slice() == sample.as_slice()) {
                    let source_assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../kinewright-agent/tests/fixtures/ja/s1-v3-bundle/studio.kinewright-assets");
                    for (relative, bytes) in exact_tree(&source_assets) {
                        let destination = assets.join(&relative);
                        if source_assets.join(&relative).is_dir() {
                            std::fs::create_dir_all(destination).unwrap();
                        } else {
                            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
                            std::fs::write(destination, bytes).unwrap();
                        }
                    }
                }
                std::fs::write(
                    assets.join("distinct-owned-input"),
                    format!("{case}-{index}"),
                )
                .unwrap();
                std::fs::write(
                    sidecar_path_for_project(Some(path)).unwrap(),
                    format!("occupied-{case}-{index}"),
                )
                .unwrap();
            }
            let before = exact_tree(temp.root());
            let digest = session.saved_digest.clone();
            let established = session.established.clone();
            let generations = (
                session.last_written_gen,
                session.confirmed_written_gen,
                session.incidents.read().unwrap().generation(),
            );
            let (result, trace) = crate::io_observer::observe(|| {
                save_headless(
                    &Document::default(),
                    &admission,
                    &target,
                    None,
                    &mut session,
                    "",
                    TimelineRevision::default(),
                    &recovery,
                    None,
                )
            });
            assert!(
                matches!(result, Err(ProjectSaveError::UnsupportedBundle { .. })),
                "{case}"
            );
            assert_eq!(
                renames.load(Ordering::SeqCst),
                0,
                "ADMISSION_PRECEDES_SIDECAR {case}"
            );
            assert!(trace.events.is_empty(), "{case}: {:?}", trace.events);
            assert_eq!(exact_tree(temp.root()), before, "{case}");
            assert_eq!(admission, retained);
            assert_eq!(session.saved_digest, digest);
            assert_eq!(session.established, established);
            assert_eq!(
                (
                    session.last_written_gen,
                    session.confirmed_written_gen,
                    session.incidents.read().unwrap().generation()
                ),
                generations
            );
        }
        let admission = BundleWriteAdmission::read(&control).unwrap();
        let mut changed = Document::default();
        changed.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(1),
            position: kinewright_core::TimeCode::ZERO,
            label: "admitted control".into(),
            color_token: 0,
        });
        let previous = session.saved_digest.clone();
        save_headless(
            &changed,
            &admission,
            &control,
            None,
            &mut session,
            &previous,
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .unwrap();
        assert_eq!(load_document(&control).unwrap().0, changed);
        assert!(
            renames.load(Ordering::SeqCst) > 0,
            "the real sidecar write hook was armed"
        );
    }
    /// Observe one plain project incident into the session log.
    fn note(session: &SidecarSession, text: &str) {
        session
            .incidents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observe(IncidentObservation::plain(
                IncidentCode::Label(LabelIncident::Project),
                IncidentSubject::Project,
                text,
                TimelineRevision::default(),
            ));
    }

    /// A loaded headless session over `project`: the S4 open-then-save shape.
    fn loaded_session(
        project: &std::path::Path,
    ) -> (SidecarSession, crate::bundle::BundleWriteAdmission) {
        let admission = if project.is_file() {
            crate::bundle::BundleWriteAdmission::read(project).expect("source admission")
        } else {
            crate::bundle::BundleWriteAdmission::new_document()
        };
        let digest =
            std::fs::read(project).map_or_else(|_| String::new(), |bytes| digest_bytes(&bytes));
        let log = std::sync::Arc::new(std::sync::RwLock::new(
            kinewright_core::IncidentLog::with_start(
                std::time::Instant::now(),
                Some(std::time::SystemTime::now()),
            ),
        ));
        let LoadedSidecarSession { session, .. } = SidecarSession::load(
            &SidecarMode::Load {
                project_digest: digest,
            },
            Some(project),
            log,
            TimelineRevision::default(),
            None,
            None,
        );
        assert!(!session.established.is_empty(), "the headless open loads");
        (session, admission)
    }

    /// R1/R2/R5/R6: a headless save round-trips — the project re-loads
    /// identical, the sidecar pairs on the new digest, and the baseline
    /// advances. F5: an unreplayed pending journal survives the save —
    /// headless owns no journals, so it retires none.
    #[test]
    fn headless_save_preserves_an_unreplayed_journal() {
        let dir = TempDirectory::new("aw1-headless-round-trip");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        {
            let mut log = session
                .incidents
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.observe(IncidentObservation::plain(
                IncidentCode::Label(LabelIncident::Project),
                IncidentSubject::Project,
                "aw1 headless record",
                TimelineRevision::default(),
            ));
        }
        let stale = recovery.join(journal_file_name(&project));
        std::fs::write(&stale, b"stale crash bytes").expect("the stale journal writes");

        let mut document = Document::default();
        document.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(7),
            position: kinewright_core::TimeCode::ZERO,
            label: "headless edit".to_owned(),
            color_token: 0,
        });
        let report = save_headless(
            &document,
            &admission,
            &project,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the headless save lands");
        assert!(
            matches!(report.sidecar, Ok(FlushOutcome::Written(_))),
            "headless flushes on every save"
        );
        let (reloaded, version, digest) = load_document(&project).expect("the save re-loads");
        assert_eq!(reloaded, document, "the round trip is identical");
        assert_eq!(
            version,
            kinewright_core::PROJECT_FORMAT_VERSION,
            "the save stamps the current format"
        );
        assert_eq!(
            report.project.digest, digest,
            "one digest serves both files"
        );
        assert_eq!(session.saved_digest, digest, "the baseline advances");
        let sidecar = sidecar_path_for_project(Some(&project)).expect("a saved project derives");
        let SidecarLoad::Current(current) = load_sidecar(&sidecar) else {
            panic!("the headless sidecar parses");
        };
        assert_eq!(current.records.len(), 1, "the live log carried");
        assert_eq!(
            current.project_digest, digest,
            "the pair leads with the new digest"
        );
        assert!(
            current.previous_digest.is_empty(),
            "a first save has no previous"
        );
        assert!(
            pending_journal_for_project(&recovery, &project)
                .expect("the lookup lands")
                .is_some(),
            "the unreplayed journal survives the save"
        );
        assert!(stale.exists(), "headless retires nothing it did not replay");
    }

    /// G3/RB1 (headless): Save As with an empty log onto an occupied stem
    /// preserves-and-replaces — the foreign history moves to `.bak`, the
    /// stem pairs on the new (differing) document, and a reopen finds no
    /// `sidecar_refused` and no further `.bak`.
    #[test]
    fn g3_headless_occupied_save_as_preserves_and_pairs() {
        let dir = TempDirectory::new("aw1-g3-headless-occupied");
        let source = dir.path("source.kinewright");
        let occupied = dir.path("occupied.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        write_project_document(&Document::default(), &source, None).expect("source writes");
        write_project_document(&Document::default(), &occupied, None).expect("target writes");
        let foreign_digest = digest_bytes(&std::fs::read(&occupied).expect("the target reads"));
        let mut foreign = kinewright_core::IncidentLog::with_start(std::time::Instant::now(), None);
        foreign.observe(IncidentObservation::plain(
            IncidentCode::Label(LabelIncident::Project),
            IncidentSubject::Project,
            "foreign history",
            TimelineRevision::default(),
        ));
        let (records, _) = foreign.records(None, &std::collections::BTreeMap::new());
        let foreign_bytes = build_sidecar_bytes(&records, &foreign_digest, &foreign_digest)
            .expect("the foreign sidecar builds");
        let occupied_sidecar = sidecar_path_for_project(Some(&occupied)).expect("derived");
        std::fs::write(&occupied_sidecar, &foreign_bytes).expect("the foreign stem writes");
        let (mut session, admission) = loaded_session(&source);
        let mut changed = Document::default();
        changed.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(7),
            position: kinewright_core::TimeCode::ZERO,
            label: "g3 edit".to_owned(),
            color_token: 0,
        });
        let report = save_headless(
            &changed,
            &admission,
            &occupied,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("occupied Save As succeeds");
        assert!(
            matches!(report.sidecar, Ok(FlushOutcome::Written(_))),
            "the stem pairs, got {:?}",
            report.sidecar
        );
        let SidecarLoad::Current(current) = load_sidecar(&occupied_sidecar) else {
            panic!("the replaced sidecar parses");
        };
        assert_eq!(
            current.project_digest, report.project.digest,
            "paired on the new digest"
        );
        let mut bak = occupied_sidecar.as_os_str().to_owned();
        bak.push(".bak");
        assert_eq!(
            std::fs::read(std::path::PathBuf::from(bak)).expect("the .bak reads"),
            foreign_bytes,
            "the old history sits in the .bak"
        );
        // Reopen immediately: the pair gates clean.
        let digest = digest_bytes(&std::fs::read(&occupied).expect("the target re-reads"));
        let log = std::sync::Arc::new(std::sync::RwLock::new(
            kinewright_core::IncidentLog::with_start(
                std::time::Instant::now(),
                Some(std::time::SystemTime::now()),
            ),
        ));
        let LoadedSidecarSession { session, .. } = SidecarSession::load(
            &SidecarMode::Load {
                project_digest: digest,
            },
            Some(&occupied),
            log,
            TimelineRevision::default(),
            None,
            None,
        );
        let refused = session
            .incidents
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .all()
            .any(|incident| incident.code == IncidentCode::Label(LabelIncident::SidecarRefused));
        assert!(!refused, "no sidecar_refused on reopen");
        let baks = std::fs::read_dir(dir.root())
            .expect("the dir reads")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak"))
            .count();
        assert_eq!(baks, 1, "exactly the preserve .bak, no reopen refusal");
    }

    /// R6: a headless save refuses an unloaded session fail-closed instead
    /// of flushing without a baseline.
    #[test]
    fn headless_save_refuses_an_unloaded_session() {
        let dir = TempDirectory::new("aw1-headless-unloaded");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let log = std::sync::Arc::new(std::sync::RwLock::new(
            kinewright_core::IncidentLog::with_start(
                std::time::Instant::now(),
                Some(std::time::SystemTime::now()),
            ),
        ));
        let LoadedSidecarSession { session, .. } = SidecarSession::load(
            &SidecarMode::None,
            Some(&project),
            log,
            TimelineRevision::default(),
            None,
            None,
        );
        assert!(session.established.is_empty(), "no load ran");
        let mut session = session;
        let admission = crate::bundle::BundleWriteAdmission::new_document();
        assert!(
            matches!(
                save_headless(
                    &Document::default(),
                    &admission,
                    &project,
                    None,
                    &mut session,
                    "",
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::SessionNotLoaded)
            ),
            "an unloaded headless save refuses"
        );
        assert!(!project.exists(), "a refused save writes nothing");
    }

    /// `IN2B` §2 rule 6, headless: a failed sidecar flush notes once and the
    /// project save carries on — the report holds the IO error.
    #[test]
    fn headless_save_notes_sidecar_failure_and_saves_anyway() {
        let dir = TempDirectory::new("aw1-headless-write-failed");
        let project = dir.path("edit.kinewright");
        write_project_document(&Document::default(), &project, None).expect("project writes");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        let sidecar = sidecar_path_for_project(Some(&project)).expect("a saved project derives");
        std::fs::create_dir(&sidecar).expect("the sidecar path is occupied");
        let previous = session.saved_digest.clone();
        let report = save_headless(
            &Document::default(),
            &admission,
            &project,
            None,
            &mut session,
            &previous,
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the save succeeds despite the sidecar failure");
        assert!(report.sidecar.is_err(), "the report holds the IO error");
        assert!(project.is_file(), "the project bytes landed");
        let log = session
            .incidents
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(log.open_count(), 1, "exactly one failure note");
        assert_eq!(
            log.all().next().expect("the note landed").code,
            IncidentCode::Label(LabelIncident::SidecarWriteFailed)
        );
    }

    /// F6/H12 port: a project write that fails after the sidecar write
    /// rolls the sidecar back — the prior bytes return, the digest stays,
    /// and neither half litters a temp.
    #[test]
    fn f6_failed_project_write_restores_the_prior_sidecar() {
        let dir = TempDirectory::new("aw1-f6-h12-restore");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        note(&session, "aw1 f6 record one");
        let previous = session.saved_digest.clone();
        save_headless(
            &Document::default(),
            &admission,
            &project,
            None,
            &mut session,
            &previous,
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the first save lands");
        let sidecar = sidecar_path_for_project(Some(&project)).expect("a saved project derives");
        let before_sidecar = std::fs::read(&sidecar).expect("the sidecar reads");
        let saved_digest = session.saved_digest.clone();
        note(&session, "aw1 f6 record two");
        // A directory takes the project's place, failing temp + rename on
        // both lanes (a rename onto a directory never succeeds).
        let stash = dir.path("edit.kinewright.stashed");
        std::fs::rename(&project, &stash).expect("the project file moves aside");
        std::fs::create_dir(&project).expect("a directory takes its place");
        let previous = session.saved_digest.clone();
        assert!(
            matches!(
                save_headless(
                    &Document::default(),
                    &admission,
                    &project,
                    None,
                    &mut session,
                    &previous,
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::Write(_))
            ),
            "the project write fails"
        );
        assert_eq!(
            std::fs::read(&sidecar).expect("the sidecar re-reads"),
            before_sidecar,
            "the sidecar rolls back to its prior bytes"
        );
        assert_eq!(
            session.saved_digest, saved_digest,
            "the session keeps its old digest"
        );
        assert!(
            session.established.contains(&sidecar),
            "an earned stem survives the rollback"
        );
        for entry in std::fs::read_dir(dir.root()).expect("the dir reads") {
            let entry = entry.expect("a readable entry");
            assert!(
                !entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp")),
                "no temp litter: {}",
                entry.file_name().to_string_lossy()
            );
        }
        std::fs::remove_dir(&project).expect("cleanup");
    }

    /// F6/H12 port: when no sidecar bytes preceded the failed save, the
    /// rollback removes the flushed sidecar instead of restoring.
    #[test]
    fn f6_failed_save_as_removes_the_unpaired_sidecar() {
        let dir = TempDirectory::new("aw1-f6-h12-remove");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        note(&session, "aw1 f6 record one");
        let target = dir.path("target.kinewright");
        std::fs::create_dir(&target).expect("a directory takes the target");
        let sidecar = sidecar_path_for_project(Some(&target)).expect("derived");
        assert!(!sidecar.exists(), "no sidecar precedes the save");
        assert!(
            matches!(
                save_headless(
                    &Document::default(),
                    &admission,
                    &target,
                    None,
                    &mut session,
                    "",
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::Write(_))
            ),
            "the project write fails"
        );
        assert!(
            !sidecar.exists(),
            "the rollback removes the flushed sidecar"
        );
        assert!(
            !session.established.contains(&sidecar),
            "the rollback removes the unearned stem"
        );
        std::fs::remove_dir(&target).expect("cleanup");
    }

    /// F6/J2 port: note, save, note, failed save, close-flush. The failed
    /// save's flush must not advance the confirmed baseline past bytes
    /// that never landed, so the close flush rewrites both records.
    #[test]
    fn f6_failed_save_restores_the_close_flush_baseline() {
        let dir = TempDirectory::new("aw1-f6-j2-baseline");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        note(&session, "aw1 f6 record one");
        save_headless(
            &Document::default(),
            &admission,
            &project,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the save lands");
        note(&session, "aw1 f6 record two");
        let stash = dir.path("edit.kinewright.stashed");
        std::fs::rename(&project, &stash).expect("the project file moves aside");
        std::fs::create_dir(&project).expect("a directory takes its place");
        let previous = session.saved_digest.clone();
        assert!(
            matches!(
                save_headless(
                    &Document::default(),
                    &admission,
                    &project,
                    None,
                    &mut session,
                    &previous,
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::Write(_))
            ),
            "the project write fails"
        );
        std::fs::remove_dir(&project).expect("cleanup");
        std::fs::rename(&stash, &project).expect("the project file returns");
        // The close-flush analog: `flush_incidents_if_changed` is what the
        // app's close path calls.
        let outcome = session
            .flush_incidents_if_changed(Some(&project), |_| None)
            .expect("the close flush reports");
        assert!(
            matches!(outcome, FlushOutcome::Written(_)),
            "the close flush rewrites, got {outcome:?}"
        );
        let sidecar = sidecar_path_for_project(Some(&project)).expect("a saved project derives");
        let SidecarLoad::Current(current) = load_sidecar(&sidecar) else {
            panic!("the close left a current sidecar");
        };
        assert_eq!(
            current.records.len(),
            2,
            "the close flush rewrote both records"
        );
    }

    /// H6 (R2 S2): an EMPTY failed Save As onto an occupied stem takes
    /// G3's `.bak` branch; the rollback must move that backup back — the
    /// exact foreign stem, no leftover `.bak`, no unearned membership.
    #[test]
    fn rr2_g4_empty_failure_restores_backup() {
        let dir = TempDirectory::new("aw1-rr2-empty-rollback");
        let source = dir.path("source.kinewright");
        write_project_document(&Document::default(), &source, None).expect("source writes");
        let (mut session, admission) = loaded_session(&source);
        let target = dir.path("target.kinewright");
        std::fs::create_dir(&target).expect("a directory fails the project write");
        let stem = sidecar_path_for_project(Some(&target)).expect("derived");
        let foreign = b"foreign history preserved exactly";
        std::fs::write(&stem, foreign).expect("the foreign stem writes");
        let got = save_headless(
            &Document::default(),
            &admission,
            &target,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            dir.root(),
            None,
        );
        assert!(
            matches!(got, Err(ProjectSaveError::Write(_))),
            "the project write fails"
        );
        assert_eq!(
            std::fs::read(&stem).expect("the stem re-reads"),
            foreign,
            "the backup moves back onto the exact stem"
        );
        let baks = std::fs::read_dir(dir.root())
            .expect("the dir reads")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak"))
            .count();
        assert_eq!(baks, 0, "no leftover .bak from the failed save");
        assert!(!session.established.contains(&stem), "no unearned stem");
    }

    /// G4/RB2: a failed nonempty Save As onto an occupied stem restores the
    /// foreign bytes AND the establishment it never earned — and the
    /// empty-retry after the fix preserves-and-pairs instead of wiping.
    #[allow(clippy::too_many_lines)]
    #[test]
    fn g4_failed_save_as_restores_established_and_retry_preserves() {
        let dir = TempDirectory::new("aw1-g4-save-as-rollback");
        let source = dir.path("source.kinewright");
        let target = dir.path("target.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        write_project_document(&Document::default(), &source, None).expect("source writes");
        write_project_document(&Document::default(), &target, None).expect("target writes");
        let foreign_digest = digest_bytes(&std::fs::read(&target).expect("the target reads"));
        let mut foreign = kinewright_core::IncidentLog::with_start(std::time::Instant::now(), None);
        foreign.observe(IncidentObservation::plain(
            IncidentCode::Label(LabelIncident::Project),
            IncidentSubject::Project,
            "foreign history",
            TimelineRevision::default(),
        ));
        let (records, _) = foreign.records(None, &std::collections::BTreeMap::new());
        let foreign_bytes = build_sidecar_bytes(&records, &foreign_digest, &foreign_digest)
            .expect("the foreign sidecar builds");
        let target_sidecar = sidecar_path_for_project(Some(&target)).expect("derived");
        std::fs::write(&target_sidecar, &foreign_bytes).expect("the foreign stem writes");
        let (mut session, admission) = loaded_session(&source);
        note(&session, "aw1 g4 record one");
        assert!(
            !session.established.contains(&target_sidecar),
            "the target starts unestablished"
        );
        let stash = dir.path("target.kinewright.stashed");
        std::fs::rename(&target, &stash).expect("the target file moves aside");
        std::fs::create_dir(&target).expect("a directory takes its place");
        let mut changed = Document::default();
        changed.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(7),
            position: kinewright_core::TimeCode::ZERO,
            label: "g4 edit".to_owned(),
            color_token: 0,
        });
        assert!(
            matches!(
                save_headless(
                    &changed,
                    &admission,
                    &target,
                    None,
                    &mut session,
                    "",
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::Write(_))
            ),
            "the project write fails"
        );
        assert_eq!(
            std::fs::read(&target_sidecar).expect("the stem re-reads"),
            foreign_bytes,
            "the stem rolls back to the foreign bytes"
        );
        assert!(
            !session.established.contains(&target_sidecar),
            "the rollback removes the unearned stem"
        );
        let baks = std::fs::read_dir(dir.root())
            .expect("the dir reads")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak"))
            .count();
        assert_eq!(baks, 0, "no .bak litter from the failed save");
        std::fs::remove_dir(&target).expect("cleanup");
        std::fs::rename(&stash, &target).expect("the target file returns");
        *session
            .incidents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            kinewright_core::IncidentLog::with_start(std::time::Instant::now(), None);
        let report = save_headless(
            &changed,
            &admission,
            &target,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the retry succeeds");
        assert!(
            matches!(report.sidecar, Ok(FlushOutcome::Written(_))),
            "the retry pairs, got {:?}",
            report.sidecar
        );
        let SidecarLoad::Current(current) = load_sidecar(&target_sidecar) else {
            panic!("the retried sidecar parses");
        };
        assert_eq!(
            current.project_digest, report.project.digest,
            "the retry pairs on the new digest"
        );
        let mut bak = target_sidecar.as_os_str().to_owned();
        bak.push(".bak");
        assert_eq!(
            std::fs::read(std::path::PathBuf::from(bak)).expect("the .bak reads"),
            foreign_bytes,
            "the foreign history survives the retry in the .bak"
        );
        assert!(
            session.established.contains(&target_sidecar),
            "the landed retry establishes"
        );
    }

    /// F6/J3 port: only a missing sidecar reads as "no prior sidecar" —
    /// any other read error skips the rollback instead of deleting.
    #[cfg(unix)]
    #[test]
    fn f6_rollback_keeps_an_unreadable_sidecar() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDirectory::new("aw1-f6-j3-unreadable");
        // Root reads through 000: probe first.
        let probe = dir.path("probe");
        std::fs::write(&probe, b"probe").expect("the probe writes");
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        if std::fs::read(&probe).is_ok() {
            std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o600))
                .expect("chmod back");
            return;
        }
        std::fs::remove_file(&probe).expect("the probe removes");
        let project = dir.path("edit.kinewright");
        let recovery = dir.path("recovery");
        std::fs::create_dir(&recovery).expect("the recovery dir creates");
        let (mut session, admission) = loaded_session(&project);
        note(&session, "aw1 f6 record one");
        save_headless(
            &Document::default(),
            &admission,
            &project,
            None,
            &mut session,
            "",
            TimelineRevision::default(),
            &recovery,
            None,
        )
        .expect("the save lands");
        let sidecar = sidecar_path_for_project(Some(&project)).expect("derived");
        note(&session, "aw1 f6 record two");
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        let stash = dir.path("edit.kinewright.stashed");
        std::fs::rename(&project, &stash).expect("the project file moves aside");
        std::fs::create_dir(&project).expect("a directory takes its place");
        let previous = session.saved_digest.clone();
        assert!(
            matches!(
                save_headless(
                    &Document::default(),
                    &admission,
                    &project,
                    None,
                    &mut session,
                    &previous,
                    TimelineRevision::default(),
                    &recovery,
                    None,
                ),
                Err(ProjectSaveError::Write(_))
            ),
            "the project write fails"
        );
        std::fs::remove_dir(&project).expect("cleanup");
        assert!(
            sidecar.exists(),
            "the rollback never deletes a sidecar it could not read"
        );
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600))
            .expect("chmod back");
    }
}
