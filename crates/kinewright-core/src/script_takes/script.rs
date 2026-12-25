//! Reading a script into spoken lines.
//!
//! Headings, comments and known bracketed cues are kept apart from speech and
//! stay visible as cues. Text with more than one reading, such as an unknown
//! bracket, is never dropped and never searched as speech: its line waits until
//! the caller says which it is.

use std::ops::Range;

use super::words::tokens;

/// The largest accepted script, in bytes.
pub const SCRIPT_MAX_BYTES: usize = 1024 * 1024;
/// The most spoken lines in one script.
pub const SCRIPT_MAX_LINES: usize = 2_000;
/// The most comparable words in one script.
pub const SCRIPT_MAX_WORDS: usize = 50_000;
const PASSAGE_CHARACTERS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptFormat {
    /// Each line break starts a new line of speech.
    PlainText,
    /// Wrapped lines are one paragraph. Lists, headings and links are understood.
    Markdown,
}

/// What an unclear passage turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PassageRole {
    Cue,
    Speech,
}

/// The answer for every unclear passage reported with exactly this text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PassageAnswer {
    pub text: String,
    pub role: PassageRole,
}

/// One sentence to speak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptLine {
    /// The words to speak, without markup or cues.
    pub text: String,
    /// Byte range in the given script.
    pub span: Range<usize>,
    /// The paragraph or list item this line belongs to, from zero.
    pub beat: usize,
    /// Passages that must be classified before this line can be searched. Text
    /// over 200 characters is cut short, and the cut text is what to answer.
    pub unclear: Vec<String>,
}

/// Something in the script that is not spoken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCue {
    pub kind: CueKind,
    pub text: String,
    pub span: Range<usize>,
    /// The line this cue is in or before. After the last line, the line count.
    pub line: usize,
    /// How many words of that line come first.
    pub word: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CueKind {
    Heading,
    Pause,
    Direction,
    Comment,
    Image,
    /// A rule, or a line of punctuation without words.
    Divider,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    pub lines: Vec<ScriptLine>,
    pub cues: Vec<ScriptCue>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    #[error("the script is {0} bytes; the limit is {SCRIPT_MAX_BYTES}")]
    TooLarge(usize),
    #[error("the script has more than {SCRIPT_MAX_LINES} spoken lines; search it in parts")]
    TooManyLines,
    #[error("the script has more than {SCRIPT_MAX_WORDS} words; search it in parts")]
    TooManyWords,
}

/// Read a script. `answers` classifies passages an earlier reading left unclear.
///
/// # Errors
///
/// Returns an error when the script is larger than the stated limits.
pub fn parse_script(
    source: &str,
    format: ScriptFormat,
    answers: &[PassageAnswer],
) -> Result<Script, ScriptError> {
    if source.len() > SCRIPT_MAX_BYTES {
        return Err(ScriptError::TooLarge(source.len()));
    }
    let mut reader = Reader {
        source,
        format,
        answers,
        script: Script::default(),
        beat: 0,
        paragraph: Vec::new(),
        list: None,
    };
    reader.read();
    let script = reader.script;
    if script.lines.len() > SCRIPT_MAX_LINES {
        return Err(ScriptError::TooManyLines);
    }
    let words = script.lines.iter().map(|line| line.tokens().len());
    if words.sum::<usize>() > SCRIPT_MAX_WORDS {
        return Err(ScriptError::TooManyWords);
    }
    Ok(script)
}

impl ScriptLine {
    pub(super) fn tokens(&self) -> Vec<super::words::Token> {
        tokens(self.text.split_whitespace())
    }
}

struct Reader<'a> {
    source: &'a str,
    format: ScriptFormat,
    answers: &'a [PassageAnswer],
    script: Script,
    beat: usize,
    /// Source ranges of the open paragraph, one for each source line.
    paragraph: Vec<Range<usize>>,
    /// The number of the last ordered list item, or zero in a bullet list.
    list: Option<u64>,
}

impl Reader<'_> {
    fn read(&mut self) {
        let mut at = if self.source.starts_with('\u{feff}') {
            3
        } else {
            0
        };
        while at < self.source.len() {
            let end = line_end(self.source, at);
            at = self.line(at..end);
        }
        self.finish_paragraph();
    }

    /// Read one source line and return where the next one starts. A code block
    /// or comment takes all of its lines at once.
    fn line(&mut self, range: Range<usize>) -> usize {
        let next = range.end + usize::from(range.end < self.source.len());
        let range = self.trim(range);
        let text = &self.source[range.clone()];
        if text.is_empty() {
            self.finish_paragraph();
            return next;
        }
        let hashes = text.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&hashes) && text[hashes..].starts_with([' ', '\t']) {
            self.finish_paragraph();
            let start = range.start + hashes;
            let title = self.trim(start..range.end);
            let title = self.source[title].trim_end_matches('#').trim_end();
            self.cue(CueKind::Heading, title.to_owned(), range);
            self.list = None;
            return next;
        }
        if self.format == ScriptFormat::PlainText {
            self.paragraph.push(range);
            self.finish_paragraph();
            return next;
        }
        self.markdown_line(range, next)
    }

    fn markdown_line(&mut self, range: Range<usize>, next: usize) -> usize {
        let source = self.source;
        let text = &source[range.clone()];
        let line_start = source[..range.start].rfind('\n').map_or(0, |at| at + 1);
        let indent: usize = source[line_start..range.start]
            .chars()
            .map(|character| if character == '\t' { 4 } else { 1 })
            .sum();
        if text.starts_with("<!--") {
            self.finish_paragraph();
            let end = source[range.start..]
                .find("-->")
                .map(|at| range.start + at + 3);
            let whole = range.start..end.unwrap_or(source.len());
            if end.is_some() {
                let body = source[whole.start + 4..whole.end - 3].trim().to_owned();
                self.cue(CueKind::Comment, body, whole.clone());
            } else {
                self.unclear_block(whole.clone());
            }
            return whole.end;
        }
        let fence = ["```", "~~~"]
            .iter()
            .find(|fence| text.starts_with(**fence));
        if let Some(fence) = fence {
            self.finish_paragraph();
            return self.fenced(next, fence);
        }
        let underline = text.bytes().all(|b| b == b'=') || text.bytes().all(|b| b == b'-');
        if underline && !self.paragraph.is_empty() {
            let title = self.paragraph[0].start..self.paragraph[self.paragraph.len() - 1].end;
            self.paragraph.clear();
            let text = source[title.clone()]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            self.cue(CueKind::Heading, text, title.start..range.end);
            return next;
        }
        if is_rule(text) {
            self.finish_paragraph();
            self.cue(CueKind::Divider, text.to_owned(), range);
            return next;
        }
        let code = indent >= 4 && self.paragraph.is_empty() && self.list.is_none();
        if code || text.starts_with('|') {
            self.finish_paragraph();
            self.unclear_block(range);
            return next;
        }
        let quoted = text.trim_start_matches(['>', ' ']);
        let mut start = range.end - quoted.len();
        if let Some((length, number)) = self.list_marker(quoted) {
            self.finish_paragraph();
            self.list = Some(number);
            start += length;
        } else if indent == 0 && self.paragraph.is_empty() {
            self.list = None;
        }
        let hard_break = quoted.ends_with('\\') || source[range.end..].starts_with("  ");
        let end = range.end - usize::from(quoted.ends_with('\\'));
        self.paragraph.push(start.min(end)..end);
        if hard_break {
            self.finish_paragraph();
        }
        next
    }

    /// The length and number of a list marker. A number only counts as a marker
    /// at one or right after the item before it, so "18. Players" keeps its 18.
    fn list_marker(&self, text: &str) -> Option<(usize, u64)> {
        if text.starts_with(['-', '*', '+']) && text[1..].starts_with([' ', '\t']) {
            return Some((2, 0));
        }
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let rest = text[digits..].strip_prefix(['.', ')'])?;
        let number: u64 = text[..digits].parse().ok()?;
        let follows = number == 1 || self.list.is_some_and(|last| last > 0 && number == last + 1);
        (rest.starts_with([' ', '\t']) && follows).then_some((digits + 2, number))
    }

    /// Code can be quoted speech or material for a card, so it always waits.
    fn fenced(&mut self, body: usize, fence: &str) -> usize {
        let mut at = body;
        while at < self.source.len() {
            let end = line_end(self.source, at);
            let next = end + usize::from(end < self.source.len());
            if self.source[at..end].trim().starts_with(fence) {
                self.unclear_block(body..at);
                return next;
            }
            at = next;
        }
        self.unclear_block(body..self.source.len());
        self.source.len()
    }

    fn unclear_block(&mut self, range: Range<usize>) {
        let range = self.trim(range);
        if range.is_empty() {
            return;
        }
        let mut speech = Speech::default();
        let characters = self.characters(std::slice::from_ref(&range));
        self.unclear(&characters, &mut speech);
        self.finish(speech);
    }

    fn cue(&mut self, kind: CueKind, text: String, span: Range<usize>) {
        self.script.cues.push(ScriptCue {
            kind,
            text,
            span,
            line: self.script.lines.len(),
            word: 0,
        });
    }

    fn trim(&self, range: Range<usize>) -> Range<usize> {
        let text = &self.source[range.clone()];
        let start = range.start + (text.len() - text.trim_start().len());
        let end = start + text.trim().len();
        start..end
    }

    /// The characters of some source ranges, with a space between ranges.
    fn characters(&self, ranges: &[Range<usize>]) -> Vec<(usize, char)> {
        let mut characters = Vec::new();
        for (index, range) in ranges.iter().enumerate() {
            if index > 0 {
                characters.push((ranges[index - 1].end, ' '));
            }
            characters.extend(
                self.source[range.clone()]
                    .char_indices()
                    .map(|(at, character)| (range.start + at, character)),
            );
        }
        characters
    }

    fn finish_paragraph(&mut self) {
        if self.paragraph.is_empty() {
            return;
        }
        let ranges = std::mem::take(&mut self.paragraph);
        let characters = self.characters(&ranges);
        let mut speech = Speech::default();
        self.inline(&characters, &mut speech);
        self.finish(speech);
    }

    fn inline(&self, text: &[(usize, char)], speech: &mut Speech) {
        let markdown = self.format == ScriptFormat::Markdown;
        let quotes = Quotes::find(text);
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let character = rest[0].1;
            at += match character {
                '\\' if markdown && rest.get(1).is_some_and(|(_, c)| c.is_ascii_punctuation()) => {
                    speech.text.push(rest[1]);
                    2
                }
                '`' if markdown => code_span(rest, speech),
                '<' if markdown => self.angle(rest, speech),
                '~' if markdown && starts(rest, "~~") => match find(&rest[2..], "~~") {
                    Some(end) => {
                        self.unclear(&rest[..end + 4], speech);
                        end + 4
                    }
                    None => 2,
                },
                '*' | '_' if markdown && is_emphasis(text, at) => 1,
                '!' if markdown && starts(rest, "![") => {
                    if let Some((label, length)) = link(&rest[1..]) {
                        speech.cue(CueKind::Image, plain(&rest[2..=label]), &rest[..=length]);
                        length + 1
                    } else {
                        speech.text.push(rest[0]);
                        1
                    }
                }
                '[' if !quotes.closed(at) => {
                    let sure = quotes.open.is_none_or(|open| open > at)
                        && (at == 0 || !text[at - 1].1.is_alphanumeric());
                    self.bracket(rest, sure, speech)
                }
                ']' if !quotes.closed(at) => {
                    self.unclear(&rest[..1], speech);
                    1
                }
                _ => {
                    speech.text.push(rest[0]);
                    1
                }
            };
        }
    }

    /// Read a bracket and return its length. `sure` is false where the bracket
    /// may be literal, as in `a[0]` or after a quotation mark that never closes.
    fn bracket(&self, rest: &[(usize, char)], sure: bool, speech: &mut Speech) -> usize {
        let (mut depth, mut nested, mut close) = (0, false, None);
        for (at, (_, character)) in rest.iter().enumerate() {
            match character {
                '[' => {
                    depth += 1;
                    nested |= depth > 1;
                }
                ']' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                close = Some(at);
                break;
            }
        }
        let Some(close) = close else {
            self.unclear(rest, speech);
            return rest.len();
        };
        let inner = &rest[1..close];
        let cue = cue_kind(&plain(inner));
        let after = rest.get(close + 1).map(|(_, character)| *character);
        if self.format == ScriptFormat::Markdown && sure && !nested && after == Some('(') {
            let length = link(rest).map_or(close + 1, |(_, length)| length);
            if cue.is_none() && length > close + 1 {
                self.inline(inner, speech);
            } else {
                self.unclear(&rest[..length], speech);
            }
            return length;
        }
        match cue {
            Some(kind) if sure && !nested && after != Some('[') => {
                speech.cue(kind, plain(inner), &rest[..=close]);
            }
            _ => self.unclear(&rest[..=close], speech),
        }
        close + 1
    }

    /// Comments, web addresses and tags.
    fn angle(&self, rest: &[(usize, char)], speech: &mut Speech) -> usize {
        if starts(rest, "<!--")
            && let Some(end) = find(&rest[4..], "-->")
        {
            speech.cue(CueKind::Comment, plain(&rest[4..4 + end]), &rest[..end + 7]);
            return end + 7;
        }
        let tag = rest
            .get(1)
            .is_some_and(|(_, c)| c.is_ascii_alphabetic() || matches!(c, '/' | '!'));
        if tag && let Some(end) = find(rest, ">") {
            self.unclear(&rest[..=end], speech);
            return end + 1;
        }
        speech.text.push(rest[0]);
        1
    }

    fn unclear(&self, passage: &[(usize, char)], speech: &mut Speech) {
        let mut text = plain(passage);
        if let Some((at, _)) = text.char_indices().nth(PASSAGE_CHARACTERS) {
            text.truncate(at);
            text.push('\u{2026}');
        }
        let role = self
            .answers
            .iter()
            .find(|answer| answer.text.trim() == text)
            .map(|answer| answer.role);
        match role {
            Some(PassageRole::Cue) => speech.cue(CueKind::Direction, text, passage),
            Some(PassageRole::Speech) => speech.text.extend(passage),
            None => {
                let start = speech.text.len();
                speech.text.extend(passage);
                speech.unclear.push((start..speech.text.len(), text));
            }
        }
    }

    /// Split a paragraph into sentences and place its cues.
    fn finish(&mut self, speech: Speech) {
        let first_line = self.script.lines.len();
        let mut lines: Vec<Range<usize>> = Vec::new();
        for range in sentences(&speech.text) {
            let text = plain(&speech.text[range.clone()]);
            let unclear: Vec<String> = speech
                .unclear
                .iter()
                .filter(|(at, _)| at.start < range.end && range.start < at.end)
                .map(|(_, text)| text.clone())
                .collect();
            let start = speech.text[range.start].0;
            let (last, character) = speech.text[range.end - 1];
            let line = ScriptLine {
                text,
                span: start..last + character.len_utf8(),
                beat: self.beat,
                unclear,
            };
            if line.unclear.is_empty() && line.tokens().is_empty() {
                self.cue(CueKind::Divider, line.text, line.span);
                continue;
            }
            self.script.lines.push(line);
            lines.push(range);
        }
        for (at, mut cue) in speech.cues {
            let index = lines
                .iter()
                .position(|range| at < range.end)
                .or_else(|| lines.len().checked_sub(1));
            cue.line = first_line + index.unwrap_or(0);
            cue.word = index.map_or(0, |index| {
                let start = lines[index].start;
                let before = &speech.text[start..at.clamp(start, lines[index].end)];
                plain(before).split_whitespace().count()
            });
            self.script.cues.push(cue);
        }
        self.script.cues.sort_by_key(|cue| cue.span.start);
        if self.script.lines.len() > first_line {
            self.beat += 1;
        }
    }
}

/// A paragraph with its markup resolved.
#[derive(Default)]
struct Speech {
    text: Vec<(usize, char)>,
    cues: Vec<(usize, ScriptCue)>,
    unclear: Vec<(Range<usize>, String)>,
}

impl Speech {
    fn cue(&mut self, kind: CueKind, text: String, passage: &[(usize, char)]) {
        let (Some(first), Some(last)) = (passage.first(), passage.last()) else {
            return;
        };
        self.cues.push((
            self.text.len(),
            ScriptCue {
                kind,
                text,
                span: first.0..last.0 + last.1.len_utf8(),
                line: 0,
                word: 0,
            },
        ));
        // Removing a cue never glues the words around it together.
        self.text.push((last.0, ' '));
    }
}

/// Which characters sit inside a closed quotation, and where one never closes.
struct Quotes {
    ranges: Vec<Range<usize>>,
    open: Option<usize>,
}

impl Quotes {
    fn find(text: &[(usize, char)]) -> Self {
        let (mut ranges, mut open) = (Vec::new(), None);
        for (at, (_, character)) in text.iter().enumerate() {
            match (character, open) {
                ('"' | '\u{201c}', None) => open = Some(at),
                ('"' | '\u{201d}', Some(start)) => {
                    ranges.push(start..at);
                    open = None;
                }
                _ => {}
            }
        }
        Self { ranges, open }
    }

    fn closed(&self, at: usize) -> bool {
        self.ranges.iter().any(|range| range.contains(&at))
    }
}

fn line_end(source: &str, at: usize) -> usize {
    source[at..].find('\n').map_or(source.len(), |end| at + end)
}

fn is_rule(text: &str) -> bool {
    ['-', '*', '_'].iter().any(|mark| {
        text.matches(*mark).count() >= 3 && text.chars().all(|c| c == *mark || c == ' ')
    })
}

fn plain(characters: &[(usize, char)]) -> String {
    let text: String = characters.iter().map(|(_, character)| character).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn starts(text: &[(usize, char)], pattern: &str) -> bool {
    let mut characters = text.iter().map(|(_, character)| *character);
    pattern
        .chars()
        .all(|wanted| characters.next() == Some(wanted))
}

fn find(text: &[(usize, char)], pattern: &str) -> Option<usize> {
    (0..text.len()).find(|&at| starts(&text[at..], pattern))
}

/// Code in a sentence is literal speech.
fn code_span(rest: &[(usize, char)], speech: &mut Speech) -> usize {
    let ticks = rest.iter().take_while(|(_, c)| *c == '`').count();
    let mut at = ticks;
    while at < rest.len() {
        let run = rest[at..].iter().take_while(|(_, c)| *c == '`').count();
        if run == ticks {
            speech.text.extend(&rest[ticks..at]);
            return at + ticks;
        }
        at += run.max(1);
    }
    speech.text.extend(&rest[..ticks]);
    ticks
}

fn is_emphasis(text: &[(usize, char)], at: usize) -> bool {
    let neighbour = |index: Option<usize>| {
        index
            .and_then(|index| text.get(index))
            .map_or(' ', |(_, character)| *character)
    };
    let (before, after) = (neighbour(at.checked_sub(1)), neighbour(Some(at + 1)));
    if text[at].1 == '_' {
        !(before.is_alphanumeric() && after.is_alphanumeric())
    } else {
        !(before.is_whitespace() && after.is_whitespace())
    }
}

/// For `[label](address)`: the index of `]` and the whole length.
fn link(rest: &[(usize, char)]) -> Option<(usize, usize)> {
    let label = find(rest, "](")?;
    let end = find(&rest[label..], ")")?;
    Some((label, label + end + 1))
}

/// Brackets with a known cue word are directions. Everything else must be asked.
fn cue_kind(text: &str) -> Option<CueKind> {
    const NAMES: [&str; 16] = [
        "chart",
        "card",
        "graphic",
        "graphics",
        "title",
        "b-roll",
        "broll",
        "image",
        "video",
        "clip",
        "music",
        "sound",
        "sfx",
        "camera",
        "note",
        "direction",
    ];
    let text = text.to_lowercase();
    let name = text.split_once(':').map(|(name, _)| name.trim());
    if text.trim() == "pause" || name == Some("pause") {
        Some(CueKind::Pause)
    } else if name.is_some_and(|name| NAMES.contains(&name)) {
        Some(CueKind::Direction)
    } else {
        None
    }
}

/// Sentence ranges, without surrounding space. An ellipsis and a common
/// abbreviation do not end a sentence, so an unsure case stays one longer line.
fn sentences(text: &[(usize, char)]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < text.len() {
        if !matches!(text[at].1, '.' | '!' | '?') {
            at += 1;
            continue;
        }
        let marks = at;
        while at < text.len() && matches!(text[at].1, '.' | '!' | '?') {
            at += 1;
        }
        let dots = text[marks..at]
            .iter()
            .all(|(_, character)| *character == '.');
        while at < text.len() && matches!(text[at].1, '"' | '\'' | '\u{201d}' | '\u{2019}' | ')') {
            at += 1;
        }
        let rest = &text[at..];
        if !rest.first().is_some_and(|(_, c)| c.is_whitespace()) {
            continue;
        }
        let opening =
            |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\u{201c}' | '\u{2018}' | '(');
        let Some((_, next)) = rest.iter().find(|(_, c)| !opening(*c)) else {
            continue;
        };
        let word: String = text[start..marks]
            .iter()
            .rev()
            .map(|(_, character)| *character)
            .take_while(|character| character.is_alphanumeric() || *character == '.')
            .collect();
        let word: String = word.chars().rev().collect();
        let ellipsis =
            dots && at > marks + 1 && text.get(marks + 1).is_some_and(|(_, c)| *c == '.');
        // "18. Players" opens with its number.
        let number_first = plain(&text[start..marks])
            .bytes()
            .all(|byte| byte.is_ascii_digit());
        if next.is_lowercase()
            || ellipsis
            || number_first
            || (dots && is_abbreviation(&word, *next))
        {
            continue;
        }
        found.push(start..at);
        start = at;
    }
    found.push(start..text.len());
    found
        .into_iter()
        .filter_map(|range| {
            let slice = &text[range.clone()];
            let first = slice.iter().position(|(_, c)| !c.is_whitespace())?;
            let last = slice.iter().rposition(|(_, c)| !c.is_whitespace())?;
            Some(range.start + first..range.start + last + 1)
        })
        .collect()
}

fn is_abbreviation(word: &str, next: char) -> bool {
    const TITLES: [&str; 20] = [
        "mr", "mrs", "ms", "dr", "prof", "st", "vs", "etc", "jr", "sr", "gen", "gov", "sen", "rep",
        "lt", "sgt", "capt", "fig", "approx", "inc",
    ];
    let lower = word.to_lowercase();
    let initial = word.chars().count() == 1 && word != "I" && word.chars().all(char::is_uppercase);
    TITLES.contains(&lower.as_str())
        || initial
        || word.contains('.') && word.chars().any(char::is_alphabetic)
        || (lower == "no" && next.is_ascii_digit())
}
