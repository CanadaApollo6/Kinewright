use super::*;
use crate::{
    decisions::{Request, parse, read_local_project},
    lockfile::acquire_gui_project_lock,
};
use kinewright_media::test_support::TempDirectory;
use serde_json::json;
use std::{fs, os::unix::fs::MetadataExt as _, path::PathBuf};

struct Project {
    _dir: TempDirectory,
    path: PathBuf,
    log: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = TempDirectory::new("decision-log");
        let path = dir.path("turnover.kinewright");
        fs::write(
            &path,
            crate::serialize_project_document(&kinewright_core::Document::default()).unwrap(),
        )
        .unwrap();
        let log = dir.path("turnover.kinewright-decisions.jsonl");
        Self {
            _dir: dir,
            path,
            log,
        }
    }

    fn claim(&self) -> (LockfileHandle, BundleWriteAdmission) {
        let writer = acquire_gui_project_lock(&self.path).unwrap().handle;
        let admission = read_local_project(&writer).unwrap();
        (writer, admission)
    }
}

fn change(command: &str) -> Change {
    let Request::Change(change) = parse(command).unwrap() else {
        panic!("{command}")
    };
    change
}

#[test]
fn editor_and_terminal_share_versions_and_reject_late_confirmations() {
    let project = Project::new();
    let (editor, first) = project.claim();
    let empty = Log::open(&editor, &first).unwrap();
    assert!(!project.log.exists());
    let added = empty
        .apply(
            &editor,
            &first,
            change("avoid Freeze | Hides the pass"),
            Author::Composer,
        )
        .unwrap();
    assert!(empty.view(&editor).is_err());
    let (head, _) = added.view(&editor).unwrap();
    let on_disk = fs::read(&project.log).unwrap();
    assert!(
        empty
            .apply(&editor, &first, change("goal Other"), Author::Terminal)
            .is_err()
    );
    assert_eq!(fs::read(&project.log).unwrap(), on_disk);
    editor.release().unwrap();
    let (terminal, second) = project.claim();
    assert!(added.view(&terminal).is_err());
    let seen = Log::open(&terminal, &second).unwrap();
    assert_eq!(seen.view(&terminal).unwrap().0, head);
    let updated = seen
        .apply(
            &terminal,
            &second,
            change("revise d1.1 Freeze during play | Keep the ball moving"),
            Author::Terminal,
        )
        .unwrap();
    let (next, history) = updated.view(&terminal).unwrap();
    assert_ne!(next, head);
    assert_eq!(
        history.standing(),
        json!([{"handle":"d1.2","kind":"avoid","text":"Freeze during play","why":"Keep the ball moving","via":"terminal"}])
    );
    let page = history.page(Some(1), 0).unwrap();
    assert_eq!(page["events"][1]["via"], "composer");
    assert_eq!(page["events"][1]["why"], "Hides the pass");
    assert_eq!(fs::read(&project.path).unwrap(), first.raw_bytes());
}

#[test]
fn the_same_bytes_on_another_project_are_inspectable_only_for_explicit_recovery() {
    let a = Project::new();
    let b = Project::new();
    let (writer, source) = a.claim();
    let (other, target) = b.claim();
    assert_eq!(source.raw_bytes(), target.raw_bytes());
    let log = Log::open(&writer, &source)
        .unwrap()
        .apply(
            &writer,
            &source,
            change("goal Show the pass"),
            Author::Terminal,
        )
        .unwrap();
    let (head, original) = log.view(&writer).unwrap();
    assert!(Log::open(&other, &source).is_err());
    fs::copy(&a.log, &b.log).unwrap();
    let detached = Log::open(&other, &target).unwrap();
    assert!(detached.view(&other).is_err());
    assert!(
        detached
            .apply(&other, &target, change("style Quiet"), Author::Composer)
            .is_err()
    );
    assert_eq!(
        detached.detached_history(&other).unwrap().encode(),
        original.encode()
    );
    assert!(detached.reattach(&other, &source).is_err());
    let restored = detached.reattach(&other, &target).unwrap();
    assert!(detached.reattach(&other, &target).is_err());
    assert!(restored.detached_history(&other).is_err());
    let (new_head, reopened) = restored.view(&other).unwrap();
    assert_ne!(new_head, head);
    assert_eq!(reopened.encode(), original.encode());
    assert_eq!(log.view(&writer).unwrap().0, head);
}

#[test]
fn intact_envelopes_with_invalid_history_are_never_accepted_or_reattached() {
    let project = Project::new();
    let (owner, admission) = project.claim();
    let snapshot = Snapshot::read(&owner, admission.raw_bytes()).unwrap();
    snapshot.replace(&owner, b"{\"id\":1}\n").unwrap();
    let bytes = fs::read(&project.log).unwrap();
    assert!(Log::open(&owner, &admission).is_err());
    crate::write_file_atomic(&project.path, admission.raw_bytes()).unwrap();
    assert!(Log::open(&owner, &admission).is_err());
    assert_eq!(fs::read(&project.log).unwrap(), bytes);
}

#[test]
fn reclaim_without_a_decision_records_one_notice_and_no_standing_text() {
    let project = Project::new();
    let discovery = crate::discovery_path_for_project(Some(&project.path)).unwrap();
    fs::write(&discovery, b"interrupted").unwrap();
    let (owner, admission) = project.claim();
    let log = Log::open(&owner, &admission).unwrap();
    assert_eq!(log.warning().unwrap()["previous_unreadable"], true);
    let first = fs::metadata(&project.log).unwrap().ino();
    let again = Log::open(&owner, &admission).unwrap();
    assert_eq!(first, fs::metadata(&project.log).unwrap().ino());
    assert_eq!(again.view(&owner).unwrap().1.standing(), json!([]));
    owner.release().unwrap();
    let (another, next) = project.claim();
    assert_eq!(Log::open(&another, &next).unwrap().warning(), log.warning());
}

#[test]
fn save_as_needs_the_original_claim_and_preserves_independent_histories() {
    let a = Project::new();
    let b = Project::new();
    let (writer, first) = a.claim();
    let source = Log::open(&writer, &first)
        .unwrap()
        .apply(
            &writer,
            &first,
            change("goal Follow the ball"),
            Author::Composer,
        )
        .unwrap();
    let (head, _) = source.view(&writer).unwrap();
    let mut bytes = first.raw_bytes().to_vec();
    bytes.push(b' ');
    crate::write_file_atomic(&a.path, &bytes).unwrap();
    let saved = source.after_save(&writer, &writer, &bytes).unwrap();
    assert_eq!(saved.view(&writer).unwrap().0, head);
    assert!(
        saved
            .apply(&writer, &first, change("style Quiet"), Author::Terminal)
            .is_err()
    );

    let (target, second) = b.claim();
    assert!(
        saved
            .after_save(&target, &target, second.raw_bytes())
            .is_err()
    );
    assert!(!b.log.exists());
    let copy = saved
        .after_save(&writer, &target, second.raw_bytes())
        .unwrap();
    assert_ne!(copy.view(&target).unwrap().0, head);
    let changed = copy
        .apply(&target, &second, change("style Quiet"), Author::Terminal)
        .unwrap();
    assert_eq!(changed.view(&target).unwrap().1.len(), 2);
    assert_eq!(saved.view(&writer).unwrap().1.len(), 1);
    assert!(
        saved
            .after_save(&writer, &target, second.raw_bytes())
            .is_err()
    );
    assert!(Log::first_save(&target, second.raw_bytes()).is_err());

    writer.release().unwrap();
    let (other_claim, _) = a.claim();
    let c = Project::new();
    let (another, third) = c.claim();
    assert!(
        saved
            .after_save(&other_claim, &another, third.raw_bytes())
            .is_err()
    );
    assert!(!c.log.exists());
}

#[test]
fn losing_access_before_save_as_cannot_publish_old_decisions() {
    let a = Project::new();
    let b = Project::new();
    let (writer, first) = a.claim();
    let (target, second) = b.claim();
    let source = Log::open(&writer, &first)
        .unwrap()
        .apply(
            &writer,
            &first,
            change("choice Leave the pause"),
            Author::Composer,
        )
        .unwrap();
    fs::rename(&writer.path, a.path.with_extension("moved-lock")).unwrap();
    assert!(source.view(&writer).is_err());
    assert!(
        source
            .after_save(&writer, &target, second.raw_bytes())
            .is_err()
    );
    assert!(!b.log.exists());
}

#[test]
fn fork_of_an_empty_reclaimed_log_only_records_the_new_projects_own_warning() {
    let source = Project::new();
    drop(source.claim());
    let (owner, first) = source.claim();
    let log = Log::open(&owner, &first).unwrap();
    assert!(log.warning().is_some());
    let clean = Project::new();
    let (writer, second) = clean.claim();
    let fork = log.after_save(&owner, &writer, second.raw_bytes()).unwrap();
    assert!(fork.warning().is_none());
    assert!(!clean.log.exists());
    assert_eq!(fork.view(&writer).unwrap().1.standing(), json!([]));
    let reclaimed = Project::new();
    let discovery = crate::discovery_path_for_project(Some(&reclaimed.path)).unwrap();
    fs::write(discovery, b"interrupted").unwrap();
    let (new_owner, third) = reclaimed.claim();
    let repaired = log
        .after_save(&owner, &new_owner, third.raw_bytes())
        .unwrap();
    assert_eq!(repaired.warning().unwrap()["previous_unreadable"], true);
    assert_eq!(
        Log::open(&new_owner, &third).unwrap().warning(),
        repaired.warning()
    );
}

#[test]
fn same_path_save_refuses_a_different_source_claim() {
    let project = Project::new();
    let (writer, admission) = project.claim();
    let log = Log::first_save(&writer, admission.raw_bytes()).unwrap();
    let mut stale = writer.clone();
    stale.claim.claim_id.push('0');
    assert!(
        log.after_save(&stale, &writer, admission.raw_bytes())
            .is_err()
    );
    assert!(!project.log.exists());
    assert!(
        log.after_save(&writer, &writer, admission.raw_bytes())
            .is_ok()
    );
}
