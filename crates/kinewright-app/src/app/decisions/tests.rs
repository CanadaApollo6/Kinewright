use crate::{graphic_copy_ui::tests::Bench, shapes_ui::tests::project};
use kinewright_core::{Marker, MarkerId, Operation, TimeCode};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::decisions::{Request, parse};

fn record(editor: &mut Bench, text: &str) {
    let Request::Change(change) = parse(text).unwrap() else {
        unreachable!()
    };
    editor.app.focused_mut().record_decision(change).unwrap();
}

fn check_turnover(editor: &Bench) {
    let history = editor.app.focused().standing_decisions().unwrap();
    let active = history.standing();
    assert_eq!(active[0]["kind"], "goal");
    assert_eq!(active[1]["text"], "Use sentence case for player names");
    assert_eq!(active[2]["text"], "Leave the pause before the replay");
    assert_eq!(active[3]["kind"], "avoid");
    assert_eq!(active[3]["why"], "It hid the pass");
    assert_eq!(active[4]["handle"], "d5.3");
    assert_eq!(active[4]["text"], "Hold for six frames");
    let page = history.page(Some(5), 0).unwrap();
    assert_eq!(page["events"][2]["text"], "Cut after the pass");
    assert_eq!(page["events"][1]["why"], "Show who caught the pass");
}

#[test]
fn turnover_decisions_survive_two_hundred_edits_and_a_reopen() {
    let dir = TempDirectory::new("turnover-decisions-lifetime");
    let path = dir.path("turnover.kinewright");
    let mut editor = Bench::on(project());
    editor.app.write_project(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let revision = editor.app.focused().revision;
    for command in [
        "goal Show the turnover before explaining it",
        "style Use sentence case for player names",
        "choice Leave the pause before the replay",
        "avoid Freeze on the first touch | It hid the pass",
        "choice Cut after the pass",
        "revise d5.1 Hold after the pass | Show who caught the pass",
        "revise d5.2 Hold for six frames | Match the whistle",
    ] {
        record(&mut editor, command);
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(editor.app.focused().revision, revision);
    assert!(!editor.app.focused().edit_dirty());
    check_turnover(&editor);
    let count = editor.document().markers.len();
    for index in 1..=200 {
        editor.app.send_operation(Operation::AddMarker {
            marker: Marker {
                id: MarkerId(index),
                position: TimeCode(1),
                label: format!("Cut {index}"),
                color_token: 0,
            },
        });
        editor.settle();
    }
    assert_eq!(editor.document().markers.len(), count + 200);
    editor.app.undo();
    editor.settle();
    assert_eq!(editor.document().markers.len(), count + 199);
    editor.app.redo();
    editor.settle();
    assert_eq!(editor.document().markers.len(), count + 200);
    check_turnover(&editor);
    assert_eq!(
        editor.app.write_project(&path).unwrap().decision_notice,
        None
    );
    let id = editor.app.focused().id;
    editor.app.new_project();
    editor.app.close_project(id);
    assert!(editor.app.projects.iter().all(|s| s.id != id));
    editor.app.open_project(&path);
    assert_eq!(editor.document().markers.len(), count + 200);
    check_turnover(&editor);
    record(&mut editor, "retire d5.3 | The next cut supplies the beat");
    let active = editor
        .app
        .focused()
        .standing_decisions()
        .unwrap()
        .standing();
    assert_eq!(active.as_array().unwrap().len(), 4);
    assert_eq!(active[3]["why"], "It hid the pass");
}

#[test]
fn a_failed_save_keeps_the_current_decisions_and_a_fork_can_revise_them() {
    let dir = TempDirectory::new("turnover-decisions-fork");
    let original = dir.path("cut.kinewright");
    let copy = dir.path("alternate.kinewright");
    let mut editor = Bench::on(project());
    editor.app.write_project(&original).unwrap();
    record(&mut editor, "goal Explain the pass");
    let original_log = dir.path("cut.kinewright-decisions.jsonl");
    let bytes = std::fs::read(&original_log).unwrap();
    std::fs::create_dir(&copy).unwrap();
    assert!(editor.app.write_project(&copy).is_err());
    let history = editor.app.focused().standing_decisions().unwrap();
    assert_eq!(history.standing()[0]["text"], "Explain the pass");
    std::fs::remove_dir(&copy).unwrap();
    assert_eq!(
        editor.app.write_project(&copy).unwrap().decision_notice,
        None
    );
    record(
        &mut editor,
        "revise d1.1 Focus on the receiver | For the short version",
    );
    assert_eq!(std::fs::read(original_log).unwrap(), bytes);
    assert!(
        !kinewright_project::discovery_path_for_project(Some(&original))
            .unwrap()
            .exists(),
        "Original claim survived Save As"
    );
    editor.app.open_project(&original);
    let reopened = editor.app.focused().standing_decisions().unwrap();
    assert_eq!(reopened.encode(), history.encode());
    editor.app.focus_project(0);
    assert_eq!(
        editor
            .app
            .focused()
            .standing_decisions()
            .unwrap()
            .standing()[0]["text"],
        "Focus on the receiver"
    );
}

#[test]
fn losing_the_decision_file_does_not_claim_the_timeline_failed_to_save() {
    let dir = TempDirectory::new("turnover-decisions-damaged");
    let path = dir.path("cut.kinewright");
    let mut editor = Bench::on(project());
    editor.app.write_project(&path).unwrap();
    record(&mut editor, "choice Keep the whistle");
    editor.add_marker();
    editor.settle();
    let log = dir.path("cut.kinewright-decisions.jsonl");
    std::fs::write(&log, b"interrupted").unwrap();
    assert!(editor.app.focused().standing_decisions().is_err());
    assert!(editor.app.save_project(false));
    assert!(
        editor.app.status.contains("Decisions unavailable"),
        "{}",
        editor.app.status
    );
    assert_eq!(std::fs::read(log).unwrap(), b"interrupted");
    assert_eq!(
        kinewright_project::load_document(&path).unwrap().0,
        *editor.document()
    );
    assert!(!editor.app.focused().edit_dirty());
    assert!(editor.app.focused().standing_decisions().is_err());
}

#[test]
fn discarding_and_merging_local_chat_edits_leave_decisions_alone() {
    let dir = TempDirectory::new("decisions-branches");
    let mut editor = Bench::on(project());
    editor
        .app
        .write_project(&dir.path("cut.kinewright"))
        .unwrap();
    record(&mut editor, "goal Show the pass");
    let file = dir.path("cut.kinewright-decisions.jsonl");
    let decisions = std::fs::read(&file).unwrap();
    let count = editor.document().markers.len();
    for (action, added) in [("discard", 0), ("apply", 1)] {
        let branch = editor.app.active_thread_mut().branch.clone();
        let marker = Marker {
            id: MarkerId(51),
            position: TimeCode(1),
            label: "The pass".into(),
            color_token: 0,
        };
        branch
            .core()
            .request(kinewright_core::Command::Do(Operation::AddMarker {
                marker,
            }))
            .unwrap();
        assert_eq!(editor.document().markers.len(), count);
        editor.app.exit_fix1_branch_action(action);
        editor.settle();
        assert_eq!(editor.document().markers.len(), count + added);
        assert_eq!(std::fs::read(&file).unwrap(), decisions);
        assert_eq!(
            editor
                .app
                .focused()
                .standing_decisions()
                .unwrap()
                .standing()[0]["text"],
            "Show the pass"
        );
    }
}

#[test]
fn a_busy_save_as_releases_its_claim_and_preserves_the_original_project() {
    let dir = TempDirectory::new("decisions-busy");
    let mut editor = Bench::on(project());
    let old = dir.path("original.kinewright");
    let new = dir.path("copy.kinewright");
    editor.app.write_project(&old).unwrap();
    record(&mut editor, "style Leave the pauses");
    let slot = std::sync::Arc::clone(&editor.app.focused().agent_project_path);
    let busy = slot.read().unwrap();
    let error = editor.app.write_project(&new).unwrap_err();
    assert!(error.to_string().contains("busy"), "{error}");
    assert_eq!(busy.as_ref(), Some(&old));
    drop(busy);
    assert!(!new.exists());
    let discovery = kinewright_project::lockfile::discovery_path_for_project(Some(&new)).unwrap();
    assert!(
        !discovery.exists(),
        "Save As left its temporary claim behind"
    );
    let history = editor.app.focused().standing_decisions().unwrap();
    assert_eq!(history.standing()[0]["text"], "Leave the pauses");
    editor.app.write_project(&new).unwrap();
    let log = editor.app.focused().sidecar.decisions.log().unwrap();
    assert_eq!(log.warning(), None);
    assert_eq!(
        editor
            .app
            .focused()
            .standing_decisions()
            .unwrap()
            .standing(),
        history.standing()
    );
}
