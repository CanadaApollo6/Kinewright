use std::{
    fs,
    os::unix::fs::{MetadataExt as _, symlink},
    path::PathBuf,
    sync::Barrier,
};

use kinewright_media::test_support::TempDirectory;
use serde_json::json;

use super::Snapshot;
use crate::{LockfileHandle, lockfile::acquire_gui_project_lock};

const GOAL: &[u8] = b"{\"goal\":\"Show the turnover first\"}\n";
const STYLE: &[u8] = b"{\"style\":\"Sentence case\"}\n";

struct Project {
    _dir: TempDirectory,
    path: PathBuf,
    log: PathBuf,
    bytes: Vec<u8>,
}

impl Project {
    fn new() -> Self {
        let dir = TempDirectory::new("decision-file");
        let path = dir.path("edit.v1.kinewright");
        let log = dir.path("edit.v1.kinewright-decisions.jsonl");
        let bytes = crate::serialize_project_document(&kinewright_core::Document::default())
            .unwrap()
            .into_bytes();
        fs::write(&path, &bytes).unwrap();
        Self {
            _dir: dir,
            path,
            log,
            bytes,
        }
    }

    fn lock(&self) -> LockfileHandle {
        acquire_gui_project_lock(&self.path).unwrap().handle
    }

    fn read(&self, writer: &LockfileHandle) -> Snapshot {
        Snapshot::read(writer, &self.bytes).unwrap()
    }
}

#[test]
fn absence_survives_saves_and_never_overwrites_a_late_arrival() {
    let project = Project::new();
    let writer = project.lock();
    let empty = project.read(&writer);
    assert!(empty.is_bound());
    assert!(!empty.exists());
    assert_eq!(empty.body(), b"");
    assert!(empty.reattach(&writer).is_err());
    empty.verify(&writer).unwrap();
    crate::write_file_atomic(&project.path, &project.bytes).unwrap();
    let saved = empty.after_save(&writer, &writer, &project.bytes).unwrap();
    assert!(!saved.exists());
    assert!(!project.log.exists());
    let copy = Project::new();
    let destination = copy.lock();
    let fork = saved
        .after_save(&writer, &destination, &copy.bytes)
        .unwrap();
    assert!(!fork.exists());
    assert!(!copy.log.exists());
    fs::write(&copy.log, b"unrelated").unwrap();
    assert!(
        saved
            .after_save(&writer, &destination, &copy.bytes)
            .is_err()
    );
    assert!(fork.verify(&destination).is_err());
    assert!(fork.replace(&destination, GOAL).is_err());
    assert_eq!(fs::read(&copy.log).unwrap(), b"unrelated");
}

#[test]
fn private_log_survives_reopening_but_snapshots_cannot_change_claims() {
    let project = Project::new();
    let writer = project.lock();
    let original = project.read(&writer);
    let empty_log = original.replace(&writer, b"").unwrap();
    assert!(empty_log.exists());
    assert_eq!(empty_log.body(), b"");
    assert!(original.verify(&writer).is_err());
    let saved = empty_log.replace(&writer, GOAL).unwrap();
    assert_ne!(empty_log.head(), saved.head());
    assert_eq!(fs::metadata(&project.log).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read(&project.path).unwrap(), project.bytes);
    writer.release().unwrap();
    let next = project.lock();
    assert!(saved.verify(&next).is_err());
    assert!(saved.replace(&next, STYLE).is_err());
    assert!(saved.after_save(&next, &next, &project.bytes).is_err());
    let reopened = project.read(&next);
    assert!(reopened.exists() && reopened.is_bound());
    assert_eq!(reopened.head(), saved.head());
    assert_eq!(reopened.body(), GOAL);
    assert_eq!(reopened.warning(), None);
    assert!(reopened.head().len() <= 128);
    reopened.verify(&next).unwrap();
}

#[test]
fn identical_project_replacement_detaches_until_explicit_reattachment() {
    let project = Project::new();
    let writer = project.lock();
    let saved = project.read(&writer).replace(&writer, GOAL).unwrap();
    let prior = fs::read(&project.log).unwrap();
    crate::write_file_atomic(&project.path, &project.bytes).unwrap();
    assert!(saved.verify(&writer).is_err());
    assert!(saved.replace(&writer, STYLE).is_err());
    let detached = project.read(&writer);
    detached.verify(&writer).unwrap();
    assert!(detached.exists() && !detached.is_bound());
    assert_eq!(detached.body(), GOAL);
    assert!(detached.replace(&writer, STYLE).is_err());
    assert!(
        detached
            .after_save(&writer, &writer, &project.bytes)
            .is_err()
    );
    let copy = Project::new();
    assert!(
        detached
            .after_save(&writer, &copy.lock(), &copy.bytes)
            .is_err()
    );
    assert!(!copy.log.exists());
    assert_eq!(fs::read(&project.log).unwrap(), prior);
    let attached = detached.reattach(&writer).unwrap();
    assert_ne!(attached.head(), saved.head());
    assert_eq!(attached.body(), GOAL);
    assert!(project.read(&writer).is_bound());
    assert!(detached.reattach(&writer).is_err());
    assert!(attached.reattach(&writer).is_err());
}

#[test]
fn save_rebinds_atomic_and_in_place_publications_without_advancing_history() {
    let mut project = Project::new();
    let writer = project.lock();
    let mut saved = project.read(&writer).replace(&writer, GOAL).unwrap();
    let head = saved.head();
    project.bytes.push(b' ');
    crate::write_file_atomic(&project.path, &project.bytes).unwrap();
    saved = saved.after_save(&writer, &writer, &project.bytes).unwrap();
    assert_eq!(saved.head(), head);
    saved.verify(&writer).unwrap();
    let before = fs::metadata(&project.path).unwrap();
    *project.bytes.last_mut().unwrap() = b'\n';
    crate::project::observe_refused_rename(&project.path, &project.bytes).unwrap();
    assert_eq!(fs::metadata(&project.path).unwrap().ino(), before.ino());
    let mut wrong = project.bytes.clone();
    *wrong.last_mut().unwrap() = b' ';
    assert!(Snapshot::read(&writer, &wrong).is_err());
    assert!(saved.after_save(&writer, &writer, &wrong).is_err());
    assert!(saved.replace(&writer, STYLE).is_err());
    assert!(!project.read(&writer).is_bound());
    saved = saved.after_save(&writer, &writer, &project.bytes).unwrap();
    assert_eq!(saved.body(), GOAL);
    assert_eq!(saved.head(), head);
    assert!(project.read(&writer).is_bound());
    saved.verify(&writer).unwrap();
}

#[test]
fn save_as_forks_once_and_keeps_the_original_independent() {
    let project = Project::new();
    let writer = project.lock();
    let saved = project.read(&writer).replace(&writer, GOAL).unwrap();
    let copy = Project::new();
    let destination = copy.lock();
    assert!(
        saved
            .after_save(&destination, &destination, &copy.bytes)
            .is_err()
    );
    assert!(saved.after_save(&writer, &destination, b"wrong").is_err());
    let fork = saved
        .after_save(&writer, &destination, &copy.bytes)
        .unwrap();
    assert_eq!(fork.body(), saved.body());
    assert_ne!(fork.head(), saved.head());
    assert_eq!(fork.head(), copy.read(&destination).head());
    assert!(
        saved
            .after_save(&writer, &destination, &copy.bytes)
            .is_err()
    );
    fork.replace(&destination, STYLE).unwrap();
    saved.verify(&writer).unwrap();
    assert_eq!(project.read(&writer).body(), GOAL);
    assert_eq!(copy.read(&destination).body(), STYLE);
}

#[test]
fn stale_writes_and_saves_refuse_a_changed_or_replaced_log() {
    let project = Project::new();
    let writer = project.lock();
    let old = project.read(&writer).replace(&writer, GOAL).unwrap();
    let current = old.clone().replace(&writer, STYLE).unwrap();
    let bytes = fs::read(&project.log).unwrap();
    assert!(old.verify(&writer).is_err());
    assert!(old.replace(&writer, GOAL).is_err());
    assert!(old.after_save(&writer, &writer, &project.bytes).is_err());
    let other = Project::new();
    assert!(
        old.after_save(&writer, &other.lock(), &other.bytes)
            .is_err()
    );
    assert!(!other.log.exists());
    assert_eq!(fs::read(&project.log).unwrap(), bytes);
    crate::write_file_atomic(&project.log, &bytes).unwrap();
    assert!(current.verify(&writer).is_err());
    assert!(current.replace(&writer, GOAL).is_err());
    assert!(
        current
            .after_save(&writer, &writer, &project.bytes)
            .is_err()
    );
    fs::remove_file(&project.log).unwrap();
    assert!(current.replace(&writer, GOAL).is_err());
    assert!(!project.log.exists());
}

#[test]
fn header_tamper_body_tamper_and_complete_record_loss_fail_closed() {
    let project = Project::new();
    let writer = project.lock();
    let body = [GOAL, STYLE].concat();
    let saved = project.read(&writer).replace(&writer, &body).unwrap();
    let bytes = fs::read(&project.log).unwrap();
    let (header, _) = bytes.split_at(bytes.len() - body.len());
    let mut header: serde_json::Value = serde_json::from_slice(header).unwrap();
    let serialize =
        |header: &serde_json::Value| [header.to_string().as_bytes(), b"\n", &body].concat();
    header["extra"] = json!(0);
    let extra = serialize(&header);
    header.as_object_mut().unwrap().remove("extra");
    let id = header["log_id"].as_str().unwrap().as_bytes();
    let mut changed_id = bytes.clone();
    let start = bytes.windows(id.len()).position(|w| w == id).unwrap();
    changed_id[start] = if id[0] == b'a' { b'b' } else { b'a' };
    let mut edited = bytes.clone();
    let index = edited.len() - 4;
    edited[index] = b'!';
    let mut oversized_header = vec![b' '; 2048];
    oversized_header.push(b'\n');
    for damaged in [
        extra,
        changed_id,
        edited,
        bytes[..bytes.len() - STYLE.len()].to_vec(),
        bytes[..bytes.len() - 1].to_vec(),
        vec![],
        oversized_header,
        vec![0; 512 * 1024 + 2049],
    ] {
        fs::write(&project.log, &damaged).unwrap();
        assert!(Snapshot::read(&writer, &project.bytes).is_err());
        assert!(saved.replace(&writer, STYLE).is_err());
        assert_eq!(fs::read(&project.log).unwrap(), damaged);
    }
}

#[test]
fn exact_body_budget_round_trips_and_overflows_leave_the_log_alone() {
    let project = Project::new();
    let writer = project.lock();
    let line = format!("{{\"text\":\"{}\"}}\n", "a".repeat(2036));
    assert_eq!(line.len(), 2048);
    let body = line.repeat(256);
    let full = project
        .read(&writer)
        .replace(&writer, body.as_bytes())
        .unwrap();
    assert_eq!(project.read(&writer).body(), body.as_bytes());
    let before = fs::read(&project.log).unwrap();
    for invalid in [
        b"{}\n".repeat(257),
        line.replacen('a', "aa", 1).into_bytes(),
        b"{}".to_vec(),
        b"{}\n\n".to_vec(),
        b"{} {}\n".to_vec(),
        b"{\n".to_vec(),
        b"{}\r\n".to_vec(),
        [body.as_bytes(), b"{}\n"].concat(),
    ] {
        assert!(full.replace(&writer, &invalid).is_err());
    }
    assert_eq!(fs::read(&project.log).unwrap(), before);
}

#[test]
fn links_and_nonregular_files_are_never_treated_as_absence() {
    let project = Project::new();
    let writer = project.lock();
    let empty = project.read(&writer);
    let saved = empty.replace(&writer, GOAL).unwrap();
    let other = project.path.with_extension("other");
    fs::rename(&project.log, &other).unwrap();
    let original = fs::read(&other).unwrap();
    symlink(&other, &project.log).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    assert!(saved.replace(&writer, STYLE).is_err());
    assert!(project.log.is_symlink());
    fs::remove_file(&project.log).unwrap();
    fs::hard_link(&other, &project.log).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    assert!(empty.replace(&writer, STYLE).is_err());
    assert_eq!(fs::read(&other).unwrap(), original);
    fs::remove_file(&project.log).unwrap();
    fs::create_dir(&project.log).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    fs::remove_dir(&project.log).unwrap();
    symlink("missing", &project.log).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    assert!(empty.replace(&writer, GOAL).is_err());
    assert!(project.log.is_symlink());
    fs::remove_file(&project.log).unwrap();
    let alias = project.path.with_extension("alias");
    fs::hard_link(&project.path, &alias).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    fs::remove_file(&project.path).unwrap();
    symlink(&alias, &project.path).unwrap();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    assert!(empty.replace(&writer, GOAL).is_err());
    assert!(!project.log.exists());
}

#[test]
fn lost_lock_blocks_absent_reads_writes_and_save_pairing() {
    let project = Project::new();
    let writer = project.lock();
    let empty = project.read(&writer);
    fs::remove_file(&writer.path).unwrap();
    let successor = project.lock();
    assert!(Snapshot::read(&writer, &project.bytes).is_err());
    assert!(empty.verify(&writer).is_err());
    assert!(empty.replace(&writer, GOAL).is_err());
    assert!(empty.after_save(&writer, &writer, &project.bytes).is_err());
    assert!(!project.log.exists());
    let saved = project.read(&successor).replace(&successor, GOAL).unwrap();
    fs::remove_file(&successor.path).unwrap();
    assert!(saved.replace(&successor, STYLE).is_err());
    assert!(
        saved
            .after_save(&successor, &successor, &project.bytes)
            .is_err()
    );
    assert!(fs::read(&project.log).unwrap().ends_with(GOAL));
}

#[test]
fn two_clones_cannot_both_publish_over_the_same_snapshot() {
    let project = Project::new();
    let writer = project.lock();
    for exists in [false, true] {
        let snapshot = project.read(&writer);
        assert_eq!(snapshot.exists(), exists);
        let start = Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let tasks = [GOAL, STYLE].map(|body| {
                let (snapshot, writer, start) = (snapshot.clone(), writer.clone(), &start);
                scope.spawn(move || {
                    start.wait();
                    snapshot.replace(&writer, body).map(|_| body)
                })
            });
            tasks.map(|task| task.join().unwrap())
        });
        let winners: Vec<_> = results.into_iter().flatten().collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(project.read(&writer).body(), winners[0]);
    }
}

#[test]
fn reclaim_warnings_preserve_only_time_and_pid_or_unreadable() {
    let project = Project::new();
    let first = project.lock();
    let pid = first.claim.pid;
    let discovery = first.discovery.clone();
    drop(first);
    let second = project.lock();
    let known = json!({
        "code": "lock_reclaimed", "claimed_at_unix": second.claim.started_at_unix,
        "previous_pid": pid
    });
    let saved = project.read(&second).replace(&second, GOAL).unwrap();
    assert_eq!(saved.warning(), Some(known.clone()));
    let copy = Project::new();
    let destination = copy.lock();
    let fork = saved
        .after_save(&second, &destination, &copy.bytes)
        .unwrap();
    assert_eq!(fork.body(), GOAL);
    assert_eq!(fork.warning(), None);
    assert_eq!(copy.read(&destination).warning(), None);
    let recovered = Project::new();
    let initial = recovered.lock();
    let old = initial.discovery.clone();
    drop(initial);
    fs::write(old, b"{").unwrap();
    let successor = recovered.lock();
    let repaired = saved
        .after_save(&second, &successor, &recovered.bytes)
        .unwrap();
    assert_eq!(repaired.warning().unwrap()["previous_unreadable"], true);
    assert_eq!(project.read(&second).warning(), Some(known.clone()));
    second.release().unwrap();
    let third = project.lock();
    let normal = project.read(&third).replace(&third, STYLE).unwrap();
    assert_eq!(normal.warning(), Some(known));
    third.release().unwrap();
    fs::write(discovery, b"{").unwrap();
    let fourth = project.lock();
    let refreshed = project.read(&fourth).replace(&fourth, STYLE).unwrap();
    assert_eq!(normal.head(), refreshed.head());
    assert_eq!(
        project.read(&fourth).warning(),
        Some(json!({
            "code": "lock_reclaimed", "claimed_at_unix": fourth.claim.started_at_unix,
            "previous_unreadable": true
        }))
    );
    let file = fs::read_to_string(&project.log).unwrap();
    assert!(!file.contains("hostname") && !file.contains("endpoint"));
}

#[test]
fn racing_creation_after_the_last_absence_check_cannot_be_clobbered() {
    let project = Project::new();
    let writer = project.lock();
    let snapshot = project.read(&writer);
    let result = super::storage::publish(
        &project.log,
        GOAL,
        false,
        || Ok(()),
        || {
            snapshot.verify(&writer)?;
            fs::write(&project.log, b"arrived concurrently").unwrap();
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&project.log).unwrap(), b"arrived concurrently");
    assert!(
        fs::read_dir(project.path.parent().unwrap())
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .ends_with(b".tmp"))
    );
}

#[test]
fn the_claimed_project_owns_the_log_even_when_opened_through_an_alias() {
    let real = Project::new();
    let unrelated = Project::new();
    let alias = real.path.with_file_name("current.kinewright");
    symlink(&real.path, &alias).unwrap();
    let writer = acquire_gui_project_lock(&alias).unwrap().handle;
    let saved = real.read(&writer).replace(&writer, GOAL).unwrap();
    assert!(real.log.exists());
    assert!(!alias.with_extension("kinewright-decisions.jsonl").exists());
    fs::remove_file(&alias).unwrap();
    symlink(&unrelated.path, &alias).unwrap();
    assert!(saved.verify(&writer).is_err());
    assert!(saved.replace(&writer, STYLE).is_err());
    assert!(!unrelated.log.exists());
    assert!(fs::read(&real.log).unwrap().ends_with(GOAL));
}

#[test]
fn pre_versioned_projects_keep_their_bytes_until_the_editor_saves() {
    let project = Project::new();
    let old = serde_json::to_vec(&kinewright_core::Document::default()).unwrap();
    fs::write(&project.path, &old).unwrap();
    let writer = project.lock();
    let (document, version, _) = crate::load_document(&project.path).unwrap();
    assert_eq!(version, 1);
    let empty = Snapshot::read(&writer, &old).unwrap();
    assert!(!empty.exists());
    let saved = empty.replace(&writer, GOAL).unwrap();
    assert_eq!(fs::read(&project.path).unwrap(), old);
    let current = crate::serialize_project_document(&document).unwrap();
    crate::project::write_project_bytes_owned(&current, &document, &writer, None).unwrap();
    let paired = saved
        .after_save(&writer, &writer, current.as_bytes())
        .unwrap();
    assert_eq!(saved.head(), paired.head());
    writer.release().unwrap();
    let reopened = Snapshot::read(&project.lock(), current.as_bytes()).unwrap();
    assert!(reopened.is_bound());
    assert_eq!(reopened.body(), GOAL);
}

#[test]
fn a_new_mount_number_does_not_detach_the_same_file_on_the_same_filesystem() {
    let project = Project::new();
    let writer = project.lock();
    let saved = project.read(&writer).replace(&writer, GOAL).unwrap();

    let mut remounted = saved.clone();
    remounted.project.stamp.device ^= 1;
    assert!(remounted.verify(&writer).is_err());
    assert_eq!(remounted.is_bound(), saved.project.filesystem != 0);

    let header =
        super::Envelope::encode(None, &writer.claim, &remounted.project, GOAL, true).unwrap();
    fs::write(&project.log, header.bytes).unwrap();
    let reopened = project.read(&writer);
    assert_eq!(reopened.is_bound(), saved.project.filesystem != 0);
    assert_eq!(reopened.body(), GOAL);
    reopened.verify(&writer).unwrap();

    let mut stored = saved.project.clone();
    stored.filesystem = 42;
    remounted.project.filesystem = 42;
    assert!(stored.matches(&remounted.project));
    remounted.project.filesystem = 43;
    assert!(!stored.matches(&remounted.project));
    stored.filesystem = 0;
    remounted.project.filesystem = 0;
    assert!(!stored.matches(&remounted.project));
}

#[test]
fn writes_recheck_the_filesystem_of_the_open_project() {
    let project = Project::new();
    let writer = project.lock();
    let mut observed = project.read(&writer);
    observed.project.filesystem ^= 1;
    assert!(observed.replace(&writer, GOAL).is_err());
    assert!(!project.log.exists());
}

#[test]
fn empty_histories_are_scoped_to_their_project_without_creating_files() {
    let project = Project::new();
    let writer = project.lock();
    let empty = project.read(&writer);
    let copy = Project::new();
    let destination = copy.lock();
    let fork = empty
        .after_save(&writer, &destination, &copy.bytes)
        .unwrap();
    assert_ne!(empty.head(), fork.head());
    assert_eq!(fork.head(), copy.read(&destination).head());
    assert_eq!(empty.head(), project.read(&writer).head());
    assert!(!copy.log.exists() && !project.log.exists());
}
