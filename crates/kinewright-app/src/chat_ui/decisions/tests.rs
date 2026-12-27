use std::path::PathBuf;

use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{Event, Key, Modifiers};
use kinewright_core::HarnessId;
use kinewright_media::test_support::TempDirectory;
use kinewright_project::decisions::History;

use super::super::*;
use crate::{
    graphic_copy_ui::tests::{Bench, Draw},
    shapes_ui::tests::project,
};

const PANEL: Draw = KinewrightApp::agent_panel;
const LOG: &str = "cut.kinewright-decisions.jsonl";

/// An agent session that only notes what it was sent.
struct Listener {
    sent: Sender<String>,
    events: Receiver<AgentEvent>,
}

impl AgentSession for Listener {
    fn send_user_message(&mut self, text: String) -> Result<(), AgentError> {
        self.sent.send(text).unwrap();
        Ok(())
    }

    fn events(&self) -> Receiver<AgentEvent> {
        self.events.clone()
    }

    fn interrupt(&mut self) {}
}

fn unsaved() -> Bench {
    let mut bench = Bench::on(project());
    bench.screen = egui::vec2(900.0, 1_800.0);
    bench
}

fn saved(dir: &TempDirectory) -> Bench {
    let mut bench = unsaved();
    let path = dir.path("cut.kinewright");
    bench.app.write_project(&path).unwrap();
    bench
}

/// Connects an installed agent, so only the composer can hold a command back.
fn listen(bench: &mut Bench) -> Receiver<String> {
    let harness = bench.app.active_thread().harness;
    bench.app.harness[harness.index()].info = Some(HarnessInfo {
        id: HarnessId(harness.key().into()),
        executable: PathBuf::from("listener"),
        version: None,
        authentication: AuthenticationStatus::Authenticated,
        subscription_tier: None,
    });
    let (sent, heard) = unbounded();
    bench.app.active_thread_mut().session = Some(Box::new(Listener {
        sent,
        events: unbounded().1,
    }));
    heard
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn enter() -> Event {
    key(Key::Enter, Modifiers::NONE)
}

fn write(bench: &mut Bench, text: &str) {
    bench.write_in("agent-composer", text, PANEL);
}

#[derive(Clone, Copy, Debug)]
enum By {
    Enter,
    Send,
}

fn submit(bench: &mut Bench, by: By) {
    match by {
        By::Enter => bench.frame(vec![enter()], PANEL),
        By::Send => bench.press("agent-send", PANEL),
    }
    // The stream reaches its new end a frame after it grows.
    for _ in 0..2 {
        bench.frame(Vec::new(), PANEL);
    }
}

fn run(bench: &mut Bench, by: By, text: &str) {
    write(bench, text);
    submit(bench, by);
}

fn input(bench: &Bench) -> &str {
    &bench.app.active_thread().input
}

fn history(bench: &Bench) -> Arc<History> {
    bench.app.focused().standing_decisions().unwrap()
}

fn prompts(bench: &Bench) -> Vec<&str> {
    let chat = bench.app.active_thread().chat.iter();
    chat.filter_map(|entry| match entry {
        ChatEntry::User(text) => Some(text.as_str()),
        _ => None,
    })
    .collect()
}

fn undo_history(bench: &Bench) -> serde_json::Value {
    serde_json::to_value(bench.app.focused().core.export_history().unwrap()).unwrap()
}

#[test]
fn enter_and_send_record_decisions_with_no_agent_or_server() {
    for by in [By::Enter, By::Send] {
        let dir = TempDirectory::new("composer-decisions");
        let mut bench = saved(&dir);
        let server = bench.app.active_thread_mut().mcp_server.take().unwrap();
        bench.app.retirement.server(server);
        let bytes = std::fs::read(dir.path("cut.kinewright")).unwrap();
        let revision = bench.app.focused().revision;
        let undo = undo_history(&bench);
        let name = bench.app.active_thread().name.clone();
        let status = bench.app.status.clone();

        for (command, shown) in [
            (
                "goal Show the turnover before explaining it",
                "d1.1 goal · add · composer · 2",
            ),
            (
                "style Use sentence case for player names",
                "Use sentence case for player names",
            ),
            (
                "choice Leave the pause after the defender glances back",
                "d3.1 choice",
            ),
            (
                "avoid A freeze during the pass | It hid the pass",
                "A freeze during the pass\n| It hid the pass",
            ),
            ("choice Play through the pass without a hold", "d5.1 choice"),
            (
                "revise d5.1 Hold briefly after the pass | Show the receiver",
                "d5.2 choice · revise · composer · 2",
            ),
        ] {
            run(&mut bench, by, &format!("/decisions {command}"));
            assert_eq!(input(&bench), "", "{by:?} {command}");
            assert!(bench.shows(shown), "{by:?} {command}");
        }

        run(&mut bench, by, "/decisions");
        assert_eq!(input(&bench), "");
        assert!(bench.shows(
            "d4.1 avoid · composer\nA freeze during the pass\n| It hid the pass\n\
             d5.2 choice · composer\nHold briefly after the pass\n| Show the receiver"
        ));

        let standing = history(&bench).standing();
        assert_eq!(standing.as_array().unwrap().len(), 5);
        assert_eq!(standing[3]["why"], "It hid the pass");
        assert_eq!(standing[4]["handle"], "d5.2");
        assert_eq!(standing[4]["via"], "composer");

        let thread = bench.app.active_thread();
        assert!(thread.session.is_none() && !thread.running);
        assert!(thread.provenance.is_empty());
        assert_eq!(thread.name, name);
        assert_eq!(prompts(&bench), Vec::<&str>::new());
        assert_eq!(bench.app.status, status);
        assert_eq!(bench.app.focused().revision, revision);
        assert!(!bench.app.focused().edit_dirty());
        assert_eq!(undo_history(&bench), undo);
        assert_eq!(std::fs::read(dir.path("cut.kinewright")).unwrap(), bytes);
        for file in std::fs::read_dir(dir.root()).unwrap() {
            let path = file.unwrap().path();
            if path.is_file() && !path.ends_with(LOG) {
                let bytes = std::fs::read(&path).unwrap();
                let found = String::from_utf8_lossy(&bytes).contains("the turnover before");
                assert!(!found, "{}", path.display());
            }
        }
    }
}

#[test]
fn a_refused_command_keeps_its_text_and_never_reaches_the_agent() {
    let dir = TempDirectory::new("composer-decisions-refused");
    let mut bench = saved(&dir);
    let heard = listen(&mut bench);
    run(&mut bench, By::Enter, "/decisions goal Show the pass");
    let chat = bench.app.active_thread().chat.len();
    let control = "Use one line without control characters.";
    for (text, reason) in [
        ("/decisions decide nothing", "Use goal, style, choice"),
        ("/decisions avoid A freeze", "Use avoid Text | Reason"),
        ("/decisions goal A second goal", "Goal d1.1 stands."),
        ("/decisions revise d1.1 New goal", "Use revise d5.1"),
        ("/decisions retire d1.2 | Done", "d1.2 is not current."),
        ("/decisions history d9", "There is no decision d9."),
        ("/decisions list now", "Use list on its own."),
        ("/decisions choice One\nTwo", control),
        ("/decisions\nchoice One", control),
        ("/decisions choice One\n", control),
        ("/decisions choice One\r\n", control),
        ("\n/decisions choice One", control),
        ("/decisions\n", control),
        ("/decisions\tchoice One", control),
        ("/decisions choice One\u{202e}Two", control),
        ("/decisions\u{202e}choice One", control),
        ("\u{2066}/decisions choice One\u{2069}", control),
        ("/decisions\u{0}", control),
    ] {
        for by in [By::Enter, By::Send] {
            run(&mut bench, by, text);
            assert_eq!(input(&bench), text, "{by:?}");
            assert!(bench.shows(reason), "{by:?} {text:?}");
            assert_eq!(bench.app.active_thread().chat.len(), chat + 1, "{text:?}");
        }
    }
    assert_eq!(history(&bench).len(), 1);
    assert_eq!(heard.try_iter().count(), 0);
    assert!(bench.app.active_thread().provenance.is_empty());

    run(&mut bench, By::Enter, "/decisions choice One");
    assert_eq!(input(&bench), "");
    assert!(!bench.shows(control));
    assert_eq!(history(&bench).len(), 2);
    assert_eq!(heard.try_iter().count(), 0);
}

#[test]
fn an_unsaved_project_refuses_and_the_next_prompt_goes_alone() {
    let mut bench = unsaved();
    let heard = listen(&mut bench);
    for by in [By::Enter, By::Send] {
        for text in ["/decisions", "/decisions goal Show the pass"] {
            run(&mut bench, by, text);
            assert_eq!(input(&bench), text);
            assert!(bench.shows("Save the project to record decisions."));
        }
    }
    assert_eq!(heard.try_iter().count(), 0);

    run(&mut bench, By::Enter, "  Tighten the opening\n");
    assert_eq!(
        heard.try_iter().collect::<Vec<_>>(),
        ["Tighten the opening"]
    );
    assert_eq!(prompts(&bench), ["Tighten the opening"]);
    let thread = bench.app.active_thread();
    assert_eq!(thread.name, "Tighten the opening");
    assert!(thread.running && thread.input.is_empty());
}

#[test]
fn shift_enter_adds_a_line_and_enter_sends_every_line() {
    let dir = TempDirectory::new("composer-decisions-lines");
    let mut bench = saved(&dir);
    let heard = listen(&mut bench);
    let shift_enter = || key(Key::Enter, Modifiers::SHIFT);

    write(&mut bench, "/decisions goal Show the pass");
    bench.frame(vec![shift_enter()], PANEL);
    assert_eq!(input(&bench), "/decisions goal Show the pass\n");
    submit(&mut bench, By::Enter);
    assert_eq!(input(&bench), "/decisions goal Show the pass\n");
    assert!(history(&bench).is_empty());

    write(&mut bench, "Tighten the opening");
    let second = Event::Paste("Keep the whistle".into());
    bench.frame(vec![shift_enter(), second], PANEL);
    assert_eq!(heard.try_iter().count(), 0);
    submit(&mut bench, By::Enter);
    assert_eq!(
        heard.try_iter().collect::<Vec<_>>(),
        ["Tighten the opening\nKeep the whistle"]
    );
}

#[test]
fn enter_runs_the_text_as_it_stands_and_not_an_earlier_suggestion() {
    let dir = TempDirectory::new("composer-decisions-paste");
    let mut bench = saved(&dir);
    let heard = listen(&mut bench);
    write(&mut bench, "/");
    assert!(bench.shows("/cut-silences"));
    let rest = Event::Paste("decisions goal Show the pass".into());
    bench.frame(vec![rest, enter()], PANEL);
    assert_eq!(history(&bench).standing()[0]["text"], "Show the pass");
    assert_eq!(input(&bench), "");

    write(&mut bench, "/");
    let rest = Event::Paste("decisions goal\nTwo".into());
    bench.frame(vec![rest, enter()], PANEL);
    assert_eq!(input(&bench), "/decisions goal\nTwo");
    assert_eq!(history(&bench).len(), 1);
    assert_eq!(heard.try_iter().count(), 0);

    write(&mut bench, "/");
    bench.frame(vec![Event::Paste("help".into()), enter()], PANEL);
    assert_eq!(prompts(&bench), ["/help"]);
    assert_eq!(heard.try_iter().count(), 0);
}

#[test]
fn history_shows_reasons_channel_and_time_and_how_to_read_further_back() {
    let dir = TempDirectory::new("composer-decisions-history");
    let mut bench = saved(&dir);
    for number in 1..=9 {
        let command = format!("/decisions choice Beat number {number}");
        run(&mut bench, By::Enter, &command);
    }
    run(
        &mut bench,
        By::Enter,
        "/decisions revise d5.1 Hold after the pass | Show the receiver",
    );
    run(
        &mut bench,
        By::Send,
        "/decisions retire d5.2 | The next cut supplies the beat",
    );
    assert!(bench.shows("d5.3 choice · retire · composer · 2"));

    for number in 0..30 {
        bench
            .app
            .active_thread_mut()
            .chat
            .push(ChatEntry::Text(format!("Filler {number}")));
    }
    run(&mut bench, By::Enter, "/decisions history");
    assert!(bench.shows("d9.1 choice · add · composer · 2"));
    assert!(bench.shows("\n/decisions history 8"));
    assert!(!bench.shows("Beat number 3\n"));
    run(&mut bench, By::Enter, "/decisions history 8");
    assert!(bench.shows("Beat number 3\n"));
    assert!(bench.shows("Beat number 1"));
    run(&mut bench, By::Enter, "/decisions history 11");
    assert!(bench.shows("No history."));

    run(&mut bench, By::Enter, "/decisions history d5");
    assert!(bench.shows(" UTC\n| The next cut supplies the beat\nd5.2 choice · revise"));
    assert!(bench.shows(" UTC\nHold after the pass\n| Show the receiver\nd5.1 choice · add"));

    run(&mut bench, By::Enter, "/decisions list");
    assert!(!history(&bench).standing().to_string().contains("d5."));
    assert!(bench.shows("d4.1 choice · composer\nBeat number 4\nd6.1 choice"));
}

#[test]
fn long_item_histories_continue_with_the_same_item() {
    let dir = TempDirectory::new("composer-decisions-item-pages");
    let mut bench = saved(&dir);
    run(&mut bench, By::Enter, "/decisions choice Version 1");
    for version in 1..=9 {
        let next = version + 1;
        let command =
            format!("/decisions revise d1.{version} Version {next} | Match cut number {next}");
        run(&mut bench, By::Enter, &command);
    }
    run(&mut bench, By::Enter, "/decisions history d1");
    assert!(bench.shows("\n/decisions history d1 8"));
    run(&mut bench, By::Enter, "/decisions history d1 8");
    assert!(bench.shows("| Match cut number 2\nd1.1 choice · add"));
}

#[test]
fn suggestions_and_longer_words_keep_their_own_meaning() {
    let dir = TempDirectory::new("composer-decisions-words");
    let mut bench = saved(&dir);
    let heard = listen(&mut bench);

    run(&mut bench, By::Enter, "/dec");
    assert_eq!(input(&bench), "");
    assert!(bench.shows("No standing decisions."));

    write(&mut bench, "/help");
    bench.press("slash-suggestion", PANEL);
    assert_eq!(prompts(&bench), ["/help"]);

    write(&mut bench, "/decisions");
    bench.press("slash-suggestion", PANEL);
    assert!(matches!(
        bench.app.active_thread().chat.last(),
        Some(ChatEntry::Decisions(Ok(_)))
    ));
    assert_eq!(input(&bench), "");
    assert_eq!(prompts(&bench), ["/help"]);
    assert_eq!(heard.try_iter().count(), 0);

    run(&mut bench, By::Enter, "/decisionsXYZ goal Show the pass");
    assert_eq!(
        heard.try_iter().collect::<Vec<_>>(),
        ["/decisionsXYZ goal Show the pass"]
    );
    assert!(history(&bench).is_empty());
}

#[test]
fn a_new_thread_shows_its_first_result_and_keeps_its_own_title() {
    let dir = TempDirectory::new("composer-decisions-thread");
    let mut bench = saved(&dir);
    run(&mut bench, By::Enter, "/decisions goal Show the pass");
    bench.app.add_agent_thread();
    let heard = listen(&mut bench);
    run(&mut bench, By::Enter, "/decisions");
    assert!(bench.shows("d1.1 goal · composer\nShow the pass"));
    assert_eq!(bench.app.active_thread().name, "Thread 2");
    let fps = bench.document().fps;
    let snippet = latest_activity_snippet(&bench.app.active_thread().chat, fps);
    assert_eq!(snippet, "New session");
    run(&mut bench, By::Enter, "Tighten the opening");
    assert_eq!(heard.try_iter().count(), 1);
    assert_eq!(bench.app.active_thread().name, "Tighten the opening");
}

#[test]
fn times_are_shown_as_utc_dates_across_leap_days_and_year_ends() {
    for (seconds, shown) in [
        (1, "1970-01-01 00:00 UTC"),
        (951_782_399, "2000-02-28 23:59 UTC"),
        (951_782_400, "2000-02-29 00:00 UTC"),
        (951_868_800, "2000-03-01 00:00 UTC"),
        (1_735_689_599, "2024-12-31 23:59 UTC"),
        (4_107_542_400, "2100-03-01 00:00 UTC"),
        (253_402_300_799, "9999-12-31 23:59 UTC"),
    ] {
        assert_eq!(super::utc(seconds), shown);
    }
}

#[test]
fn completing_a_decision_suggestion_keeps_pasted_line_breaks_for_validation() {
    let dir = TempDirectory::new("composer-decisions-short");
    let mut bench = saved(&dir);
    let heard = listen(&mut bench);
    for text in ["\n/dec", "/dec\n", "/dec\t", "/dec\r\n"] {
        run(&mut bench, By::Enter, text);
        assert_eq!(input(&bench), text);
        assert!(bench.shows("Use one line"), "{text:?}");
    }
    write(&mut bench, "/dec\n");
    bench.press("slash-suggestion", PANEL);
    assert_eq!(input(&bench), "/dec\n");
    run(&mut bench, By::Enter, "/dec");
    assert!(input(&bench).is_empty());
    assert!(bench.shows("No standing decisions."));
    assert_eq!(heard.try_iter().count(), 0);
}
