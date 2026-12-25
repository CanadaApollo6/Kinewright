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
    let mut script = reader.script;
    script.cues.sort_by_key(|cue| cue.span.start);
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
        let before = &self.source[..range.start];
        // Text after a comment on the same line has no indentation of its own.
        let starts_line = before.is_empty() || before.ends_with(['\n', '\u{feff}']);
        let line_start = range.start;
        let range = self.trim(range);
        let indent: usize = if starts_line {
            self.source[line_start..range.start]
                .chars()
                .map(|character| if character == '\t' { 4 } else { 1 })
                .sum()
        } else {
            0
        };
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
        self.markdown_line(range, indent, next)
    }

    fn markdown_line(&mut self, range: Range<usize>, indent: usize, next: usize) -> usize {
        let source = self.source;
        let text = &source[range.clone()];
        if text.starts_with("<!--") {
            self.finish_paragraph();
            let body = range.start + 4;
            let end = source[body..].find("-->").map(|at| body + at + 3);
            let whole = range.start..end.unwrap_or(source.len());
            if end.is_some() {
                let text = source[body..whole.end - 3].trim().to_owned();
                self.cue(CueKind::Comment, text, whole.clone());
            } else {
                self.unclear_block(whole.clone());
            }
            return whole.end;
        }
        if let Some((fence, info)) = fence(text)
            // "```a[0]``` is first" starts with inline code.
            && !(fence.starts_with('`') && info.contains('`'))
        {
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
    fn fenced(&mut self, body: usize, opening: &str) -> usize {
        let mut at = body;
        while at < self.source.len() {
            let end = line_end(self.source, at);
            let next = end + usize::from(end < self.source.len());
            let closes = fence(self.source[at..end].trim())
                .is_some_and(|(marks, rest)| marks.starts_with(opening) && rest.is_empty());
            if closes {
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
        let closing = Closing::find(text);
        let mut markers = Vec::new();
        let mut removed = Vec::new();
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let character = rest[0].1;
            at += match character {
                '\\' if markdown && rest.get(1).is_some_and(|(_, c)| c.is_ascii_punctuation()) => {
                    speech.text.push(rest[1]);
                    2
                }
                '`' if markdown => code_span(rest, speech, &mut removed),
                '<' if markdown => self.angle(rest, &closing, at, speech),
                '~' if markdown && starts(rest, "~~") => {
                    if let Some(end) = find(&rest[2..], "~~") {
                        self.unclear(&rest[..end + 4], speech);
                        end + 4
                    } else {
                        speech.text.extend(&rest[..2]);
                        2
                    }
                }
                '*' | '_' if markdown => {
                    let marker = Marker::read(text, at, speech.text.len());
                    let length = marker.left;
                    speech.text.extend(&rest[..length]);
                    markers.push(marker);
                    length
                }
                '!' if closing.link.is_some_and(|last| at < last)
                    && markdown
                    && starts(rest, "![") =>
                {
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
                    let closes = closing.link.is_some_and(|last| at < last);
                    self.bracket(rest, sure, closes, speech, &mut removed)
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
        pair_markers(markers, &mut removed);
        speech.remove(&mut removed);
    }

    /// Read a bracket and return its length. `sure` is false where the bracket
    /// may be literal, as in `a[0]` or after a quotation mark that never closes.
    /// `closes` is false when no link can end after it. `removed` gets the place
    /// of a space that stands for a link's address.
    fn bracket(
        &self,
        rest: &[(usize, char)],
        sure: bool,
        closes: bool,
        speech: &mut Speech,
        removed: &mut Vec<usize>,
    ) -> usize {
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
            let link = closes.then(|| link(rest)).flatten();
            let length = link.map_or(close + 1, |(_, length)| length);
            if cue.is_none() && length > close + 1 {
                self.inline(inner, speech);
                removed.push(speech.text.len());
                speech.text.push((rest[length - 1].0, ' '));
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
    fn angle(
        &self,
        rest: &[(usize, char)],
        closing: &Closing,
        at: usize,
        speech: &mut Speech,
    ) -> usize {
        if closing.comment.is_some_and(|last| at < last)
            && starts(rest, "<!--")
            && let Some(end) = find(&rest[4..], "-->")
        {
            speech.cue(CueKind::Comment, plain(&rest[4..4 + end]), &rest[..end + 7]);
            return end + 7;
        }
        let tag = rest
            .get(1)
            .is_some_and(|(_, c)| c.is_ascii_alphabetic() || matches!(c, '/' | '!'));
        if tag
            && closing.tag.is_some_and(|last| at < last)
            && let Some(end) = find(rest, ">")
        {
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
            let first = (speech.unclear).partition_point(|(at, _)| at.end <= range.start);
            let unclear: Vec<String> = speech.unclear[first..]
                .iter()
                .take_while(|(at, _)| at.start < range.end)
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
        // The cues come in the order of the text, so its words are counted once.
        let space = |at: usize| speech.text[at].1.is_whitespace();
        let (mut index, mut next, mut words) = (0, 0, 0);
        for (at, mut cue) in speech.cues {
            while index + 1 < lines.len() && lines[index].end <= at {
                index += 1;
                words = 0;
            }
            if let Some(line) = lines.get(index) {
                next = line.start.max(next);
                while next < at.min(line.end) {
                    words += usize::from(!space(next) && (next == line.start || space(next - 1)));
                    next += 1;
                }
            }
            cue.line = first_line + index;
            cue.word = words;
            self.script.cues.push(cue);
        }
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
        // The space between two source lines is not a character of the source.
        let solid = |(_, character): &&(usize, char)| !character.is_whitespace();
        let (Some(first), Some(last)) =
            (passage.iter().find(solid), passage.iter().rev().find(solid))
        else {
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

    /// Take out markup at these places in the text, except where that would make
    /// one number out of two, as in "2*3*4" or "[2](address)3".
    fn remove(&mut self, places: &mut [usize]) {
        places.sort_unstable();
        let digit = |at: Option<usize>| {
            at.and_then(|at| self.text.get(at))
                .is_some_and(|(_, character)| character.is_numeric())
        };
        let removed: Vec<usize> = places
            .chunk_by(|left, right| left + 1 == *right)
            .filter(|run| !(digit(run[0].checked_sub(1)) && digit(Some(run[run.len() - 1] + 1))))
            .flatten()
            .copied()
            .collect();
        if removed.is_empty() {
            return;
        }
        let moved = |at: usize| at - removed.partition_point(|&place| place < at);
        for (at, _) in &mut self.cues {
            *at = moved(*at);
        }
        for (range, _) in &mut self.unclear {
            *range = moved(range.start)..moved(range.end);
        }
        let mut at = 0;
        self.text.retain(|_| {
            at += 1;
            removed.binary_search(&(at - 1)).is_err()
        });
    }
}

/// Where the last ends of comments, tags and links are. Markup that opens after
/// them never closes, so it is not searched for again and again.
struct Closing {
    comment: Option<usize>,
    tag: Option<usize>,
    link: Option<usize>,
}

impl Closing {
    fn find(text: &[(usize, char)]) -> Self {
        let last =
            |end: usize, pattern: &str| (0..end).rev().find(|&at| starts(&text[at..], pattern));
        Self {
            comment: last(text.len(), "-->"),
            tag: last(text.len(), ">"),
            link: last(text.len(), ")").and_then(|end| last(end, "](")),
        }
    }
}

/// A run of `*` or `_` that may start or end emphasis, by the `CommonMark` rules.
#[derive(Clone, Copy)]
struct Marker {
    character: char,
    /// The first unpaired character, as a place in the text of the speech.
    at: usize,
    /// How many characters are not paired yet.
    left: usize,
    /// The length of the whole run.
    length: usize,
    opens: bool,
    closes: bool,
}

impl Marker {
    fn read(text: &[(usize, char)], start: usize, at: usize) -> Self {
        let character = text[start].1;
        let run = text[start..].iter().take_while(|(_, c)| *c == character);
        let length = run.count();
        let neighbour = |index: Option<usize>| {
            index
                .and_then(|index| text.get(index))
                .map_or(' ', |(_, character)| *character)
        };
        let before = neighbour(start.checked_sub(1));
        let after = neighbour(Some(start + length));
        let mark = |c: char| !c.is_alphanumeric() && !c.is_whitespace();
        let left = !after.is_whitespace() && (!mark(after) || !before.is_alphanumeric());
        let right = !before.is_whitespace() && (!mark(before) || !after.is_alphanumeric());
        let word = character == '_';
        Self {
            character,
            at,
            left: length,
            length,
            opens: left && (!word || !right || mark(before)),
            closes: right && (!word || !left || mark(after)),
        }
    }

    /// "The rule of three": which runs may pair when one can open and close.
    fn pairs_with(&self, closer: &Self) -> bool {
        self.character == closer.character
            && (!(self.closes || closer.opens)
                || !(self.length + closer.length).is_multiple_of(3)
                || (self.length.is_multiple_of(3) && closer.length.is_multiple_of(3)))
    }
}

/// Pair the runs and collect the places of the paired characters.
fn pair_markers(markers: Vec<Marker>, removed: &mut Vec<usize>) {
    let mut open: Vec<Marker> = Vec::new();
    // For each kind of closing run, how many open runs are known not to fit it.
    let mut tried = [0; 12];
    for mut marker in markers {
        let kind = usize::from(marker.character == '_') * 6
            + usize::from(marker.opens) * 3
            + marker.length % 3;
        while marker.closes && marker.left > 0 {
            let from = tried[kind];
            let Some(found) = open[from..].iter().rposition(|o| o.pairs_with(&marker)) else {
                tried[kind] = open.len();
                break;
            };
            open.truncate(from + found + 1);
            let opener = &mut open[from + found];
            let length = opener.left.min(marker.left).min(2);
            opener.left -= length;
            removed.extend((0..length).map(|n| opener.at + opener.left + n));
            removed.extend((0..length).map(|n| marker.at + n));
            marker.at += length;
            marker.left -= length;
            if opener.left == 0 {
                open.pop();
            }
            for tried in &mut tried {
                *tried = (*tried).min(open.len());
            }
        }
        if marker.opens && marker.left > 0 {
            open.push(marker);
        }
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
        let next = self.ranges.partition_point(|range| range.end <= at);
        self.ranges.get(next).is_some_and(|range| range.start <= at)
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

/// The marks that open or close a code block, and the text after them.
fn fence(text: &str) -> Option<(&str, &str)> {
    ['`', '~'].into_iter().find_map(|mark| {
        let rest = text.trim_start_matches(mark);
        let marks = text.len() - rest.len();
        (marks >= 3).then(|| text.split_at(marks))
    })
}

/// Code in a sentence is literal speech. `removed` gets the places of its marks.
fn code_span(rest: &[(usize, char)], speech: &mut Speech, removed: &mut Vec<usize>) -> usize {
    let ticks = rest.iter().take_while(|(_, c)| *c == '`').count();
    let mut at = ticks;
    while at < rest.len() {
        let run = rest[at..].iter().take_while(|(_, c)| *c == '`').count();
        if run == ticks {
            let start = speech.text.len();
            speech.text.extend(&rest[..at + ticks]);
            removed.extend((start..start + ticks).chain(start + at..start + at + ticks));
            return at + ticks;
        }
        at += run.max(1);
    }
    speech.text.extend(&rest[..ticks]);
    ticks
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
        let mut before = text[start..marks]
            .iter()
            .filter(|(_, c)| !c.is_whitespace());
        let number_first = before.all(|(_, c)| c.is_ascii_digit());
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

/// Whether a full stop belongs to the word before it. Only the writer's own
/// script is split with this, so the list is short. `words` is more careful.
fn is_abbreviation(word: &str, next: char) -> bool {
    const TITLES: [&str; 20] = [
        "mr", "mrs", "ms", "dr", "prof", "st", "vs", "etc", "jr", "sr", "gen", "gov", "sen", "rep",
        "lt", "sgt", "capt", "fig", "approx", "inc",
    ];
    let lower = word.to_lowercase();
    let initial = word.chars().count() == 1 && word != "I" && word.chars().all(char::is_uppercase);
    // "Ph.D" and "p.m", and not "example.com".
    let letter = |part: &str| part.chars().count() == 1 && part.chars().all(char::is_alphabetic);
    lower.split('.').any(|part| TITLES.contains(&part))
        || initial
        || (word.contains('.') && word.split('.').any(letter))
        || (lower == "no" && next.is_ascii_digit())
}
