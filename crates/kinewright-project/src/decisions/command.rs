//! The `/decisions` command language, shared by the composer and the CLI.
use super::{Change, Handle, Kind, check_field, is_forbidden};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    List,
    /// `offset` counts matching events from the newest.
    History {
        id: Option<u32>,
        offset: usize,
    },
    Change(Change),
}

/// Reads the text after `/decisions`, or the joined CLI arguments.
///
/// # Errors
///
/// Describes how to correct a command that is not exactly one request.
pub fn parse(input: &str) -> Result<Request, String> {
    let input = input.trim();
    if input.contains(is_forbidden) {
        return Err("Use one line without control characters.".into());
    }
    let (verb, rest) = split_word(input);
    match verb {
        "" => Ok(Request::List),
        "list" if rest.is_empty() => Ok(Request::List),
        "list" => Err("Use list on its own.".into()),
        "history" => history(rest),
        "goal" => add(Kind::Goal, rest),
        "style" => add(Kind::Style, rest),
        "choice" => add(Kind::Choice, rest),
        "avoid" => add(Kind::Avoid, rest),
        "revise" => revise(rest),
        "retire" => retire(rest),
        _ => Err("Use goal, style, choice, avoid, revise, retire, list or history.".into()),
    }
}

fn split_word(input: &str) -> (&str, &str) {
    input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(word, rest)| (word, rest.trim_start()))
}

fn history(rest: &str) -> Result<Request, String> {
    let usage = || "Use history, history d5 or history d5 8.".to_owned();
    let (word, tail) = split_word(rest);
    let (id, offset) = match word.strip_prefix('d') {
        Some(id) => (Some(ordinal(id).ok_or_else(usage)?), tail),
        None => (None, rest),
    };
    let offset = match offset {
        "" | "0" => 0,
        digits => ordinal(digits).ok_or_else(usage)?,
    };
    Ok(Request::History { id, offset })
}

fn add(kind: Kind, rest: &str) -> Result<Request, String> {
    let (text, why) = split_reason(rest)?;
    check_field("Text", text)?;
    if kind == Kind::Avoid && why.is_none() {
        return Err("Add a reason, as in: avoid A freeze | It hid the pass".into());
    }
    Ok(Request::Change(Change::Add {
        kind,
        text: text.into(),
        why: why.map(Into::into),
    }))
}

fn revise(rest: &str) -> Result<Request, String> {
    let usage = || "Use revise d5.1 New text | Reason".to_owned();
    let (head, why) = split_reason(rest)?;
    let (handle, text) = split_word(head);
    let at = parse_handle(handle).ok_or_else(usage)?;
    let why = why.ok_or_else(usage)?;
    check_field("Text", text)?;
    Ok(Request::Change(Change::Revise {
        at,
        text: text.into(),
        why: why.into(),
    }))
}

fn retire(rest: &str) -> Result<Request, String> {
    let usage = || "Use retire d5.2 | Reason".to_owned();
    let (handle, why) = split_reason(rest)?;
    let at = parse_handle(handle).ok_or_else(usage)?;
    let why = why.ok_or_else(usage)?;
    Ok(Request::Change(Change::Retire {
        at,
        why: why.into(),
    }))
}

fn split_reason(rest: &str) -> Result<(&str, Option<&str>), String> {
    let Some((head, why)) = rest.split_once('|') else {
        return Ok((rest, None));
    };
    if why.contains('|') {
        return Err("Use | once, before the reason.".into());
    }
    let why = why.trim();
    check_field("Reason", why)?;
    Ok((head.trim_end(), Some(why)))
}

fn parse_handle(word: &str) -> Option<Handle> {
    let (id, version) = word.strip_prefix('d')?.split_once('.')?;
    Some(Handle {
        id: ordinal(id)?,
        version: ordinal(version)?,
    })
}

/// A positive number in the one spelling a handle is shown with.
fn ordinal<T: std::str::FromStr>(digits: &str) -> Option<T> {
    let canonical = !digits.starts_with('0') && digits.bytes().all(|byte| byte.is_ascii_digit());
    canonical.then(|| digits.parse().ok()).flatten()
}
