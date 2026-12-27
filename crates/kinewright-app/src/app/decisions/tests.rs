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
        editor.app.active_thread_mut().input = format!("/decisions {command}");
        editor.app.start_agent_turn();
        assert!(editor.app.active_thread_mut().input.is_empty());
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
    let receiver = capture(&mut editor);
    let fresh = turn(&mut editor, &receiver);
    assert!(fresh.contains("Hold for six frames"));
    assert!(fresh.contains("It hid the pass"));
    assert!(!fresh.contains("Hold after the pass"));
    assert_eq!(fresh, turn(&mut editor, &receiver));
    let history = lookup(&editor, serde_json::json!({"id": 5}));
    assert_eq!(
        history["events"][2]["text"], "Cut after the pass",
        "{history}"
    );
    assert_eq!(history["events"][1]["why"], "Show who caught the pass");
    record(&mut editor, "retire d5.3 | The next cut supplies the beat");
    let after = turn(&mut editor, &receiver);
    assert!(!after.contains("Hold for six frames"));
    assert!(after.contains("It hid the pass"));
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
        let shared = lookup(&editor, serde_json::json!({}));
        assert_eq!(shared["standing"][0]["text"], "Show the pass");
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
    let original = lookup(&editor, serde_json::json!({}));
    assert_eq!(
        original["standing"][0]["text"], "Leave the pauses",
        "{original}"
    );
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

use crate::chat_ui::{ChatEntry, listen as capture};

fn turn(editor: &mut Bench, rx: &crossbeam_channel::Receiver<(String, String)>) -> String {
    let message = "Check the pass";
    editor.app.active_thread_mut().input = message.to_owned();
    editor.app.start_agent_turn();
    let thread = editor.app.active_thread_mut();
    assert!(thread.running);
    thread.running = false;
    let (raw, context) = rx.try_recv().unwrap();
    assert_eq!(raw, message);
    assert_eq!(thread.name, message);
    assert!(matches!(thread.chat.last(),Some(ChatEntry::User(text)) if text==message));
    let provenance = serde_json::to_value(&thread.provenance).unwrap();
    assert_eq!(
        provenance["events"].as_array().unwrap().last().unwrap()["detail"],
        message
    );
    context
}

#[test]
fn the_project_brief_tracks_each_local_turn_without_entering_the_chat() {
    let dir = TempDirectory::new("decisions-each-turn");
    let mut editor = Bench::on(project());
    editor
        .app
        .write_project(&dir.path("cut.kinewright"))
        .unwrap();
    let rx = capture(&mut editor);
    assert_eq!(turn(&mut editor, &rx), "");
    record(
        &mut editor,
        "avoid A freeze \"at the pass\" | Hides the receiver",
    );
    let first = turn(&mut editor, &rx);
    assert!(first.len() <= 6 * 1024);
    assert!(first.contains("quoted editorial data"));
    let data = first.lines().nth(1).unwrap();
    let standing: serde_json::Value = serde_json::from_str(data).unwrap();
    assert_eq!(standing[0]["text"], r#"A freeze "at the pass""#);
    assert_eq!(standing[0]["why"], "Hides the receiver");
    assert!(first.ends_with("Current user request follows.\n"));
    assert_eq!(turn(&mut editor, &rx), first);
    record(
        &mut editor,
        "revise d1.1 Holding on the receiver | Breaks the rhythm",
    );
    let revised = turn(&mut editor, &rx);
    assert!(!revised.contains("Hides the receiver"));
    assert!(revised.contains("Breaks the rhythm"));
    record(&mut editor, "retire d1.2 | Different shot");
    let clear = turn(&mut editor, &rx);
    assert!(clear.contains("\n[]\n"));
    assert!(!clear.contains("Breaks the rhythm"));
    assert_eq!(
        turn(&mut editor, &rx),
        "",
        "the session has already cleared its list"
    );
    record(&mut editor, "style Lower case");
    assert!(turn(&mut editor, &rx).contains("Lower case"));
    std::fs::remove_file(dir.path("cut.kinewright-decisions.jsonl")).unwrap();
    assert_eq!(turn(&mut editor, &rx), clear);
    assert_eq!(turn(&mut editor, &rx), "");
}

fn lookup(editor: &Bench, args: serde_json::Value) -> serde_json::Value {
    lookup_response(editor, args).unwrap()
}

fn lookup_response(editor: &Bench, args: serde_json::Value) -> Result<serde_json::Value, String> {
    use rmcp::{
        ServiceExt as _, model::CallToolRequestParams, transport::StreamableHttpClientTransport,
    };
    let project = editor.app.focused();
    let endpoint = project.threads[0]
        .mcp_server
        .as_ref()
        .unwrap()
        .endpoint()
        .to_owned();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let client = ().serve(StreamableHttpClientTransport::from_uri(endpoint)).await.unwrap();
            let request = serde_json::Map::from_iter([
                ("name".into(), "get_project_decisions".into()),
                ("arguments".into(), args),
            ]);
            let result = client
                .call_tool(CallToolRequestParams::new("invoke_capability").with_arguments(request))
                .await
                .unwrap();
            client.cancel().await.unwrap();
            if result.is_error == Some(true) {
                assert!(result.structured_content.is_none());
                Err(result.content[0].as_text().unwrap().text.clone())
            } else {
                Ok(result.structured_content.unwrap())
            }
        })
}

#[test]
fn a_new_chat_can_read_the_history_and_never_another_projects_page() {
    use serde_json::json;
    let dir = TempDirectory::new("decisions-two-projects");
    let mut editor = Bench::on(crate::app::default_project_document());
    let a = dir.path("original.kinewright");
    let b = dir.path("alternate.kinewright");
    editor.app.write_project(&a).unwrap();
    record(&mut editor, "avoid A freeze | The pass disappears");
    record(&mut editor, "choice Cut early");
    record(&mut editor, "revise d2.1 Hold the shot | Show the receiver");
    let original = lookup(&editor, json!({"id":2}));
    assert_eq!(original["events"][1]["text"], "Cut early", "{original}");
    assert_eq!(original["events"][0]["why"], "Show the receiver");
    let head = &original["head"];
    assert!(head.is_string());
    editor.app.exit_fix1_branch_action("close");
    let current = lookup(&editor, json!({}));
    assert_eq!(current["head"], *head);
    assert_eq!(current["standing"][0]["why"], "The pass disappears");
    assert_eq!(current["standing"][1]["text"], "Hold the shot");
    editor.app.new_project();
    editor.app.write_project(&b).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    record(&mut editor, "goal Watch the scorer");
    record(&mut editor, "choice Follow the bench");
    let second = lookup(&editor, json!({}));
    assert_eq!(second["standing"][0]["text"], "Watch the scorer");
    assert_ne!(second["head"], *head);
    let cursor = json!({"id":2,"offset":1,"head":head});
    let denied = lookup_response(&editor, cursor.clone()).unwrap_err();
    assert!(denied.contains("changed"), "{denied}");
    assert!(!denied.contains("Cut early"));
    editor.app.focus_project(0);
    assert_eq!(lookup(&editor, cursor)["events"][0]["text"], "Cut early");
    let reader = editor
        .app
        .focused()
        .decision_view
        .as_ref()
        .unwrap()
        .reader();
    let fork = dir.path("short.kinewright");
    editor.app.write_project(&fork).unwrap();
    assert!(reader(None, None).is_none());
    let copied = lookup(&editor, json!({}));
    assert_ne!(copied["head"], *head);
    assert_eq!(copied["standing"], current["standing"]);
    record(&mut editor, "retire d2.2 | Different pace");
    let now = lookup(&editor, json!({}));
    assert_eq!(now["standing"].as_array().unwrap().len(), 1);
    assert_eq!(now["standing"][0]["why"], "The pass disappears");
    editor.app.focused().source_admission.revoke_legacy_media();
    let refused = lookup_response(&editor, json!({})).unwrap_err();
    assert!(!refused.contains("pass disappears"));
}

#[test]
fn replacing_a_project_view_invalidates_readers_even_if_a_lookup_owns_the_old_view() {
    let dir = TempDirectory::new("decisions-late-read");
    let original = dir.path("cut.kinewright");
    let copy = dir.path("copy.kinewright");
    let mut editor = Bench::on(project());
    assert!(editor.app.focused().decision_view.is_none());
    editor.app.write_project(&original).unwrap();
    record(&mut editor, "choice Hold before the pass");
    let old = std::sync::Arc::clone(editor.app.focused().decision_view.as_ref().unwrap());
    let reader = old.reader();
    assert_eq!(
        reader(None, None).unwrap().1[0]["text"],
        "Hold before the pass"
    );
    record(
        &mut editor,
        "revise d1.1 Wait for the receiver | The whistle comes later",
    );
    assert!(reader(None, None).is_none());
    let revised = std::sync::Arc::clone(editor.app.focused().decision_view.as_ref().unwrap());
    let revised_reader = revised.reader();
    assert_eq!(
        revised_reader(None, None).unwrap().1[0]["text"],
        "Wait for the receiver"
    );
    editor.app.write_project(&copy).unwrap();
    assert!(revised_reader(None, None).is_none());
    assert!(
        !kinewright_project::discovery_path_for_project(Some(&original))
            .unwrap()
            .exists()
    );
    assert!(old.owner.lock().unwrap().is_none());
    assert!(revised.owner.lock().unwrap().is_none());
}

#[test]
fn an_interrupted_close_restores_decisions_to_new_threads_only() {
    let dir = TempDirectory::new("decisions-close-retry");
    let mut editor = Bench::on(project());
    editor
        .app
        .write_project(&dir.path("match.kinewright"))
        .unwrap();
    record(&mut editor, "goal Follow the pass");
    let session = editor.app.focused_mut();
    let previous = std::sync::Arc::clone(session.decision_view.as_ref().unwrap());
    let old_reader = previous.reader();
    assert_eq!(
        old_reader(None, None).unwrap().1[0]["text"],
        "Follow the pass"
    );

    let pause = session.core.pause_unowned().unwrap();
    let prepared = session.request_close("closing the project");
    assert!(prepared == crate::project::ClosePreparation::Ready);
    assert!(old_reader(None, None).is_none());
    assert!(!session.finish_close(prepared, None));
    pause.resume().unwrap();

    editor.app.exit_fix1_branch_action("close");
    assert_eq!(
        lookup(&editor, serde_json::json!({}))["standing"][0]["text"],
        "Follow the pass"
    );
    assert!(old_reader(None, None).is_none());
}

fn restore_turnover(dir: &TempDirectory) -> Bench {
    use kinewright_core::{JournalCommand, PROJECT_FORMAT_VERSION};
    let path = dir.path("turnover.kinewright");
    let mut editor = Bench::on(project());
    editor.app.write_project(&path).unwrap();
    record(
        &mut editor,
        "avoid Freeze the first touch | The freeze hid the pass",
    );
    let id = editor.app.focused().id;
    let header = serde_json::json!({
        "format_version": PROJECT_FORMAT_VERSION,
        "project_path": path,
        "initial_document": editor.document().as_ref(),
    });
    let unsaved = JournalCommand::Do(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(921),
            position: TimeCode(1),
            label: "The catch".into(),
            color_token: 0,
        },
    });
    editor.app.new_project();
    editor.app.close_project(id);
    assert!(editor.app.projects.iter().all(|session| session.id != id));
    let journal = dir.path("turnover.journal");
    let mut bytes = kinewright_project::JOURNAL_MAGIC.to_vec();
    bytes.extend(serde_json::to_vec(&header).unwrap());
    bytes.push(b'\n');
    bytes.extend(serde_json::to_vec(&unsaved).unwrap());
    bytes.push(b'\n');
    std::fs::write(&journal, bytes).unwrap();
    let recovery = &mut editor.app.projects[0].recovery;
    recovery.capture_pending_for_test(&journal);
    let request = recovery.pending_restore_for_test(&journal);
    assert!(request.damage.is_none());
    editor.app.apply_restore_request(request);
    assert_eq!(editor.document().markers.last().unwrap().id, MarkerId(921));
    assert!(!editor.app.focused().recovery_suspended);
    assert!(editor.app.focused().standing_decisions().is_err());
    assert!(lookup_response(&editor, serde_json::json!({})).is_err());
    editor
}

#[test]
fn restoring_the_original_rebinds_its_decisions_only_when_saved() {
    let dir = TempDirectory::new("restore-original-decisions");
    let path = dir.path("turnover.kinewright");
    let mut editor = restore_turnover(&dir);
    let report = editor.app.write_project(&path).unwrap();
    assert_eq!(report.decision_notice, None);
    let current = lookup(&editor, serde_json::json!({}));
    assert_eq!(current["standing"][0]["why"], "The freeze hid the pass");
    record(&mut editor, "style Use sentence case");
    let id = editor.app.focused().id;
    editor.app.close_project(id);
    assert!(editor.app.projects.iter().all(|session| session.id != id));
    editor.app.open_project(&path);
    assert_eq!(editor.document().markers.last().unwrap().id, MarkerId(921));
    let history = editor.app.focused().standing_decisions().unwrap();
    assert_eq!(history.standing()[0]["why"], "The freeze hid the pass");
    assert_eq!(history.standing()[1]["text"], "Use sentence case");
}

#[test]
fn restoring_to_a_copy_leaves_the_original_decisions_behind() {
    let dir = TempDirectory::new("restore-separate-decisions");
    let original = dir.path("turnover.kinewright");
    let log = dir.path("turnover.kinewright-decisions.jsonl");
    let mut editor = restore_turnover(&dir);
    let before = std::fs::read(&log).unwrap();
    let report = editor
        .app
        .write_project(&dir.path("alternative.kinewright"))
        .unwrap();
    assert_eq!(report.decision_notice, None);
    assert!(!dir.path("alternative.kinewright-decisions.jsonl").exists());
    assert_eq!(std::fs::read(&log).unwrap(), before);
    let claim =
        kinewright_project::lockfile::acquire_decisions_lock(&original, &dir.path("")).unwrap();
    assert!(claim.reclaimed.is_none());
    assert!(!claim.reclaimed_unreadable);
    let admitted = kinewright_project::decisions::read_local_project(&claim.handle).unwrap();
    let log = kinewright_project::decisions::Log::open(&claim.handle, &admitted).unwrap();
    let (_, history) = log.view(&claim.handle).unwrap();
    claim.handle.release().unwrap();
    assert_eq!(history.standing()[0]["why"], "The freeze hid the pass");
}

#[test]
fn restoring_never_adopts_a_log_replaced_before_save() {
    let dir = TempDirectory::new("restore-changed-decisions");
    let log = dir.path("turnover.kinewright-decisions.jsonl");
    let mut editor = restore_turnover(&dir);
    let original = std::fs::read(&log).unwrap();
    std::fs::rename(&log, dir.path("previous")).unwrap();
    std::fs::write(&log, &original).unwrap();
    let report = editor
        .app
        .write_project(&dir.path("turnover.kinewright"))
        .unwrap();
    assert!(report.decision_notice.is_some());
    assert_eq!(std::fs::read(&log).unwrap(), original);
    assert!(editor.app.focused().standing_decisions().is_err());
}
