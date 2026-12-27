//! `/decisions` in the composer. A command is recorded and shown in its thread
//! and never becomes part of an agent turn.
use std::fmt::Write as _;

use kinewright_project::decisions::{Request, parse};
use serde_json::Value;

use super::ChatEntry;
use crate::{app::KinewrightApp, project::ProjectSession};

pub(super) const COMMAND: &str = "/decisions";

/// What follows `/decisions`, or `None` for any other text.
///
/// Whatever comes before the slash is kept, so a pasted line break or control
/// character is refused by `parse` wherever it sits.
pub(super) fn command(input: &str) -> Option<String> {
    let (before, rest) = input.split_at(input.find(|c| !separates(c))?);
    let tail = rest.strip_prefix(COMMAND)?;
    tail.chars()
        .next()
        .is_none_or(separates)
        .then(|| format!("{before}{tail}"))
}

/// Whether a character ends the word before it. The direction controls are
/// invisible, so they cannot make `/decisions` an ordinary prompt.
fn separates(character: char) -> bool {
    character.is_whitespace()
        || character.is_control()
        || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

impl KinewrightApp {
    /// Runs the composer's `/decisions` command. Returns `false` when it holds
    /// other text. A refused command stays in the composer.
    pub(crate) fn submit_decision(&mut self) -> bool {
        let Some(command) = command(&self.active_thread().input) else {
            return false;
        };
        self.show_decision(&command);
        true
    }

    pub(super) fn complete_decision(&mut self) {
        let input = &self.active_thread().input;
        let prefix = input.trim();
        if prefix.starts_with('/') && COMMAND.starts_with(prefix) {
            // Remove only the matched word. The parser must see pasted line breaks.
            self.show_decision(&input.replacen(prefix, "", 1));
        }
    }

    fn show_decision(&mut self, command: &str) {
        let result = run(self.focused_mut(), command);
        let thread = self.active_thread_mut();
        if result.is_ok() {
            thread.input.clear();
        }
        if let Some(ChatEntry::Decisions(Err(_))) = thread.chat.last() {
            thread.chat.pop();
        }
        thread.chat.push(ChatEntry::Decisions(result));
    }
}

fn run(project: &mut ProjectSession, command: &str) -> Result<String, String> {
    match parse(command)? {
        Request::List => {
            let standing = project.standing_decisions()?.standing();
            Ok(lines(&standing).unwrap_or_else(|| "No standing decisions.".into()))
        }
        Request::History { id, offset } => {
            let page = project.standing_decisions()?.page(id, offset)?;
            let mut text = lines(&page["events"]).unwrap_or_else(|| "No history.".into());
            if let Some(next) = page["next_offset"].as_u64() {
                let item = id.map(|id| format!(" d{id}")).unwrap_or_default();
                let _ = write!(text, "\n{COMMAND} history{item} {next}");
            }
            Ok(text)
        }
        Request::Change(change) => {
            project.record_decision(change)?;
            // The change is stored, so a failed read must not invite a retry.
            Ok(project
                .standing_decisions()
                .and_then(|history| history.page(None, 0))
                .map_or_else(
                    |error| format!("Recorded. {error}"),
                    |page| entry(&page["events"][0]),
                ))
        }
    }
}

fn lines(entries: &Value) -> Option<String> {
    let entries = entries.as_array().filter(|entries| !entries.is_empty())?;
    Some(entries.iter().map(entry).collect::<Vec<_>>().join("\n"))
}

/// One decision as its handle and source, its text, then its reason after `|`
/// as it is typed.
fn entry(entry: &Value) -> String {
    let field = |name: &str| entry[name].as_str();
    let mut text = format!(
        "{} {}",
        field("handle").unwrap_or_default(),
        field("kind").unwrap_or_default()
    );
    let time = entry["unix_seconds"].as_u64().map(utc);
    for part in [field("action"), field("via"), time.as_deref()]
        .into_iter()
        .flatten()
    {
        text += " · ";
        text += part;
    }
    if let Some(words) = field("text") {
        text += "\n";
        text += words;
    }
    if let Some(why) = field("why") {
        text += "\n| ";
        text += why;
    }
    text
}

fn utc(unix_seconds: u64) -> String {
    const DAY: u64 = 86_400;
    // Counting from 1 March of the year 0 puts a leap day at the end of its year.
    let days = unix_seconds / DAY + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    let minutes = unix_seconds % DAY / 60;
    let (hour, minute) = (minutes / 60, minutes % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests;
