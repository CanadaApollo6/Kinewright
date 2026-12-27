//! The editorial decisions recorded for one project: its goal, style, standing
//! choices and rejected alternatives, with every earlier version.
//!
//! [`History`] is an append-only log of events. A new item takes the next id,
//! and each revision or retirement names the version that stands and advances
//! it, so `d5.2` is the second version of the fifth item. Every string is
//! data. [`Author`] records the channel a change came through and says nothing
//! about who used it.
//!
//! Edits and decoding replay events through one set of rules, so a stored log
//! that breaks a limit is refused rather than repaired or truncated.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;

mod admission;
mod command;
mod local;
mod log;
#[cfg(test)]
mod tests;

pub(crate) use admission::read_candidate;
pub use admission::read_local_project;
pub use command::{Request, parse};
pub use local::Local;
pub use log::Log;

/// Events and standing entries together never exceed this, which leaves one
/// event free to retire each standing entry.
pub const MAX_EVENTS: usize = 256;
pub const MAX_BODY_BYTES: usize = 512 * 1024;
/// One event line with its newline.
pub const MAX_LINE_BYTES: usize = 2 * 1024;
pub const MAX_FIELD_BYTES: usize = 256;
/// Compact JSON of [`History::standing`].
pub const MAX_STANDING_BYTES: usize = 4096;
pub const MAX_PAGE_EVENTS: usize = 8;
/// Compact JSON of one [`History::page`].
pub const MAX_PAGE_BYTES: usize = 7168;
/// The end of the year 9999.
const LAST_UNIX_SECOND: u64 = 253_402_300_799;

// Room for an event is room for its bytes, so only events need a reserve.
const _: () = assert!(MAX_EVENTS * MAX_LINE_BYTES <= MAX_BODY_BYTES);

/// The channel a change was entered through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Author {
    Composer,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Goal,
    Style,
    Choice,
    Avoid,
}

/// One version of one item, shown as `d5.2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub id: u32,
    pub version: u32,
}

impl fmt::Display for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "d{}.{}", self.id, self.version)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Add {
        kind: Kind,
        text: String,
        why: Option<String>,
    },
    Revise {
        at: Handle,
        text: String,
        why: String,
    },
    Retire {
        at: Handle,
        why: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Event {
    id: u32,
    version: u32,
    #[serde(flatten)]
    edit: Edit,
    via: Author,
    unix_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Edit {
    Add {
        kind: Kind,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    Revise {
        text: String,
        why: String,
    },
    Retire {
        why: String,
    },
}

/// The current version of an item. Ids are contiguous, so item `d5` is at index 4.
#[derive(Clone, Debug)]
struct Item {
    kind: Kind,
    /// Index of its newest event.
    latest: usize,
    standing: bool,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    events: Vec<Event>,
    items: Vec<Item>,
}

impl Edit {
    const fn action(&self) -> &'static str {
        match self {
            Self::Add { .. } => "add",
            Self::Revise { .. } => "revise",
            Self::Retire { .. } => "retire",
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Self::Add { text, .. } | Self::Revise { text, .. } => Some(text),
            Self::Retire { .. } => None,
        }
    }

    fn why(&self) -> Option<&str> {
        match self {
            Self::Add { why, .. } => why.as_deref(),
            Self::Revise { why, .. } | Self::Retire { why } => Some(why),
        }
    }
}

impl Event {
    const fn handle(&self) -> Handle {
        Handle {
            id: self.id,
            version: self.version,
        }
    }

    fn check(&self) -> Result<(), String> {
        if let Some(text) = self.edit.text() {
            check_field("Text", text)?;
        }
        if let Some(why) = self.edit.why() {
            check_field("Reason", why)?;
        }
        if !(1..=LAST_UNIX_SECOND).contains(&self.unix_seconds) {
            return Err("The recorded time is not valid.".into());
        }
        Ok(())
    }

    fn line(&self) -> String {
        serde_json::to_string(self).expect("strings and integers serialize")
    }

    /// The fields shared by the standing view and the history page.
    fn describe(&self, kind: Kind) -> Value {
        let mut entry = json!({"handle": self.handle().to_string(), "kind": kind, "via": self.via});
        if let Some(text) = self.edit.text() {
            entry["text"] = text.into();
        }
        if let Some(why) = self.edit.why() {
            entry["why"] = why.into();
        }
        entry
    }
}

/// Control characters, line separators and the bidirectional overrides that
/// can reorder a line on screen.
fn is_forbidden(character: char) -> bool {
    character.is_control() || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn check_field(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{name} is missing."));
    }
    if value.len() > MAX_FIELD_BYTES {
        let bytes = value.len();
        return Err(format!(
            "{name} is {bytes} bytes. The limit is {MAX_FIELD_BYTES}."
        ));
    }
    if value.trim() != value || value.contains(|c| c == '|' || is_forbidden(c)) {
        return Err(format!(
            "{name} must be one trimmed line without | or control characters."
        ));
    }
    Ok(())
}

impl History {
    /// Reads a stored log: event lines only, exactly as [`Self::encode`] writes them.
    ///
    /// # Errors
    ///
    /// Names the first line that is malformed or could not have followed the
    /// lines before it.
    pub fn decode(body: &[u8]) -> Result<Self, String> {
        let mut history = Self::default();
        if body.is_empty() {
            return Ok(history);
        }
        if body.len() > MAX_BODY_BYTES {
            return Err(format!("Decisions exceed {MAX_BODY_BYTES} bytes."));
        }
        let lines = std::str::from_utf8(body)
            .map_err(|_| "Decisions are not UTF-8.")?
            .strip_suffix('\n')
            .ok_or("The last decision is incomplete.")?;
        for (index, line) in lines.split('\n').enumerate() {
            let number = index + 1;
            // Only the written form is accepted. That rules out extra, repeated
            // and null fields, and keeps the byte limits exact.
            let event = (line.len() < MAX_LINE_BYTES)
                .then(|| serde_json::from_str::<Event>(line).ok())
                .flatten()
                .filter(|event| event.line() == line)
                .ok_or_else(|| format!("Line {number} is not a decision."))?;
            history = history
                .push(event)
                .map_err(|error| format!("Line {number}: {error}"))?;
        }
        Ok(history)
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        for event in &self.events {
            body.extend(event.line().bytes());
            body.push(b'\n');
        }
        body
    }

    /// The number of events, including revisions and retirements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Returns the history with one more event.
    ///
    /// # Errors
    ///
    /// Refuses invalid text, a version that no longer stands, a second standing
    /// goal, and any change that would pass a limit.
    pub fn apply(&self, change: Change, via: Author, unix_seconds: u64) -> Result<Self, String> {
        let (at, edit) = match change {
            Change::Add { kind, text, why } => (self.next_item(), Edit::Add { kind, text, why }),
            Change::Revise { at, text, why } => (self.advance(at)?, Edit::Revise { text, why }),
            Change::Retire { at, why } => (self.advance(at)?, Edit::Retire { why }),
        };
        self.clone().push(Event {
            id: at.id,
            version: at.version,
            edit,
            via,
            unix_seconds,
        })
    }

    /// The current version of every standing item, oldest item first.
    #[must_use]
    pub fn standing(&self) -> Value {
        self.items
            .iter()
            .filter(|item| item.standing)
            .map(|item| self.events[item.latest].describe(item.kind))
            .collect()
    }

    /// Events from newest to oldest, for one item or for all of them. An offset
    /// past the last event gives an empty page.
    ///
    /// # Errors
    ///
    /// Refuses an id that was never recorded.
    pub fn page(&self, id: Option<u32>, offset: usize) -> Result<Value, String> {
        if let Some(id) = id {
            self.item(id)?;
        }
        let mut matching = self
            .events
            .iter()
            .rev()
            .filter(|event| id.is_none_or(|id| event.id == id))
            .skip(offset);
        let mut events = Vec::new();
        // An offset has at most three digits, so `null` is the widest ending.
        let mut bytes = r#"{"events":[],"next_offset":null}"#.len();
        let next_offset = loop {
            let Some(event) = matching.next() else {
                break None;
            };
            let mut entry = event.describe(self.item(event.id)?.kind);
            entry["action"] = event.edit.action().into();
            entry["unix_seconds"] = event.unix_seconds.into();
            bytes += entry.to_string().len() + usize::from(!events.is_empty());
            if events.len() == MAX_PAGE_EVENTS || bytes > MAX_PAGE_BYTES {
                break Some(offset + events.len());
            }
            events.push(entry);
        };
        Ok(json!({"events": events, "next_offset": next_offset}))
    }

    /// The only way an event enters a history, whether typed or decoded.
    fn push(mut self, event: Event) -> Result<Self, String> {
        event.check()?;
        let expected = match &event.edit {
            Edit::Add { .. } => self.next_item(),
            Edit::Revise { .. } | Edit::Retire { .. } => self.advance(Handle {
                id: event.id,
                version: event.version.saturating_sub(1),
            })?,
        };
        if event.handle() != expected {
            return Err(format!("Expected {expected}, found {}.", event.handle()));
        }
        let latest = self.events.len();
        match &event.edit {
            Edit::Add { kind, why, .. } => {
                if *kind == Kind::Avoid && why.is_none() {
                    return Err("Avoid needs a reason.".into());
                }
                if *kind == Kind::Goal
                    && let Some(goal) = self
                        .items
                        .iter()
                        .find(|item| item.standing && item.kind == Kind::Goal)
                {
                    let goal = self.events[goal.latest].handle();
                    return Err(format!("Goal {goal} stands. Revise or retire it first."));
                }
                self.items.push(Item {
                    kind: *kind,
                    latest,
                    standing: true,
                });
            }
            Edit::Revise { .. } | Edit::Retire { .. } => {
                let standing = matches!(event.edit, Edit::Revise { .. });
                let item = self.item(event.id)?;
                self.items[index(event.id)] = Item {
                    kind: item.kind,
                    latest,
                    standing,
                };
            }
        }
        self.events.push(event);
        self.check_room()?;
        Ok(self)
    }

    /// Retiring frees as much as it uses, so it always passes from a history
    /// that passed before.
    fn check_room(&self) -> Result<(), String> {
        let standing = self.items.iter().filter(|item| item.standing).count();
        if self.events.len() + standing > MAX_EVENTS {
            return Err("Decision history has no room for this change.".into());
        }
        let bytes = self.standing().to_string().len();
        if bytes > MAX_STANDING_BYTES {
            return Err(format!(
                "Standing decisions would take {bytes} of {MAX_STANDING_BYTES} bytes. Shorten or retire one."
            ));
        }
        Ok(())
    }

    fn next_item(&self) -> Handle {
        // `check_room` keeps the count at or below MAX_EVENTS.
        let count = u32::try_from(self.items.len()).unwrap_or(u32::MAX);
        Handle {
            id: count.saturating_add(1),
            version: 1,
        }
    }

    /// The version that follows `at`, which must be the one that stands.
    fn advance(&self, at: Handle) -> Result<Handle, String> {
        let item = self.item(at.id)?;
        let current = self.events[item.latest].handle();
        if !item.standing {
            return Err(format!("d{} was retired at {current}.", at.id));
        }
        if at != current {
            return Err(format!("{at} is not current. {current} stands."));
        }
        Ok(Handle {
            id: at.id,
            version: at.version.saturating_add(1),
        })
    }

    fn item(&self, id: u32) -> Result<&Item, String> {
        self.items
            .get(index(id))
            .ok_or_else(|| format!("There is no decision d{id}."))
    }
}

/// Item ids start at 1. Zero maps past the end of any history.
fn index(id: u32) -> usize {
    id.checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .unwrap_or(usize::MAX)
}
