//! Turning written and recognized words into tokens that can be compared.
//!
//! Case, typographic apostrophes and punctuation do not matter. Numbers,
//! units, signs and negations always do. The text between two tokens is kept
//! until it is classified, so a symbol that is not understood is never lost.

use std::ops::Range;

use super::numbers::{self, Class};
use unicode_general_category::{GeneralCategory, get_general_category};

/// One comparable token and the words it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Token {
    pub(super) key: String,
    pub(super) class: Class,
    /// Indices of the words this token was read from.
    pub(super) words: Range<usize>,
    /// The token begins at the start of its first word.
    pub(super) starts_word: bool,
    /// The token finishes at the end of its last word.
    pub(super) ends_word: bool,
    pub(super) stop: Stop,
    /// A symbol that is not understood stands right before or after, or a mark
    /// for feet, inches or minutes right after.
    pub(super) odd: bool,
}

/// What stands between a token and the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stop {
    /// Nothing, or the end of the text.
    Joined,
    /// One hyphen between two written parts of a word.
    Hyphen,
    Space,
    Comma,
    /// Anything else, such as a colon, bracket, quotation mark or long dash.
    Break,
    /// A mark that can end a sentence and may do something else here. Numbers on
    /// both sides are still two numbers.
    MaybeSentence,
    /// A sentence surely ends here.
    Sentence,
}

impl Token {
    /// A hesitation sound that a take may add between two script words.
    pub(super) fn is_filler(&self) -> bool {
        matches!(self.key.as_str(), "um" | "uh") && self.starts_word && self.ends_word
    }

    pub(super) fn is_negation(&self) -> bool {
        is_negation(&self.key)
    }

    pub(super) const fn is_number(&self) -> bool {
        self.class.is_number()
    }
}

fn is_negation(key: &str) -> bool {
    matches!(
        key,
        "not"
            | "no"
            | "never"
            | "none"
            | "nor"
            | "neither"
            | "nobody"
            | "nothing"
            | "nowhere"
            | "without"
            | "aint"
    )
}

/// The single word these neighbouring words spell when written together, as in
/// "touch down" and "touchdown". Joins that could change the meaning, such as
/// "not able" and "notable" or "in complete" and "incomplete", are refused. So
/// is half of a contraction: "I'm Erica" does not contain "America".
pub(super) fn joined(pieces: &[Token]) -> Option<String> {
    let (last, before) = pieces.split_last()?;
    if !pieces[0].starts_word
        || !last.ends_word
        || before
            .iter()
            .any(|piece| piece.odd || piece.stop > Stop::Space)
        || pieces.iter().any(|piece| {
            piece.is_number()
                || piece.is_filler()
                || piece.is_negation()
                || matches!(piece.key.as_str(), "less" | "more" | "than")
                || !piece.key.chars().all(is_word_character)
        })
    {
        return None;
    }
    let mut key: String = before.iter().map(|piece| piece.key.as_str()).collect();
    key.push_str(&last.key);
    let prefix = matches!(pieces[0].key.as_str(), "a" | "an" | "in");
    (!is_negation(&key) && (!prefix || key == "into")).then_some(key)
}

/// Read words in order. Each item is one written or recognized word.
pub(super) fn tokens<'a>(words: impl Iterator<Item = &'a str>) -> Vec<Token> {
    let mut reader = Reader::default();
    for (index, word) in words.enumerate() {
        if index > 0 {
            reader.text.push(' ');
        }
        reader.lex(word, index);
    }
    reader.finish()
}

/// All words with single spaces, and the pieces found in them. What no piece
/// covers is the text between two of them.
#[derive(Default)]
struct Reader {
    text: Vec<char>,
    lexemes: Vec<Lexeme>,
}

#[derive(Debug)]
pub(super) struct Lexeme {
    pub(super) piece: Piece,
    /// The characters it covers.
    span: Range<usize>,
    word: usize,
    first: bool,
    last: bool,
    pub(super) stop: Stop,
    odd: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Piece {
    Word(String),
    /// A plain decimal number without separators.
    Digits(String),
    /// The digits of "21st".
    Ordinal(u64),
    /// Another written figure that the number grammar knows.
    Figure(String),
    /// A symbol or a written figure that it does not know.
    Unread(String),
    /// A currency sign, named by the spoken unit.
    Currency(&'static str),
}

impl Lexeme {
    pub(super) fn word(&self) -> &str {
        match &self.piece {
            Piece::Word(word) => word,
            _ => "",
        }
    }
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric()
        || matches!(
            get_general_category(character),
            GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark
        )
}

const fn is_apostrophe(character: char) -> bool {
    matches!(character, '\'' | '\u{2019}' | '\u{2018}' | '\u{2bc}' | '`')
}

fn is_quote(character: char) -> bool {
    character == '"'
        || is_apostrophe(character)
        || matches!(
            get_general_category(character),
            GeneralCategory::InitialPunctuation | GeneralCategory::FinalPunctuation
        )
}

const fn is_dash(character: char) -> bool {
    matches!(
        character,
        '-' | '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | MINUS | '\u{fe63}' | '\u{ff0d}'
    )
}

const MINUS: char = '\u{2212}';

/// Whether an amount such as "5", ".5" or "$5" starts here.
fn starts_amount(characters: &[char], at: usize) -> bool {
    let point = at.checked_sub(1).map(|before| characters[before]) != Some('.')
        && characters.get(at) == Some(&'.')
        && characters.get(at + 1).is_some_and(char::is_ascii_digit);
    point
        || characters
            .get(at)
            .is_some_and(|&c| c.is_numeric() || is_currency(c))
}

fn is_currency(character: char) -> bool {
    get_general_category(character) == GeneralCategory::CurrencySymbol
}

fn currency(character: char) -> Option<Piece> {
    is_currency(character).then(|| match character {
        '$' => Piece::Currency("dollar"),
        '\u{20ac}' => Piece::Currency("euro"),
        '\u{a3}' => Piece::Currency("pound"),
        '\u{a5}' => Piece::Currency("yen"),
        _ => Piece::Unread(character.to_string()),
    })
}

impl Reader {
    fn lex(&mut self, word: &str, index: usize) {
        let base = self.text.len();
        self.text.extend(word.chars());
        let characters = &self.text[base..];
        let first = self.lexemes.len();
        let mut at = 0;
        while let Some(&character) = characters.get(at) {
            let after_word = at > 0 && is_word_character(characters[at - 1]);
            let amount_next = starts_amount(characters, at + 1);
            let point = character == '.' && !after_word && starts_amount(characters, at);
            let start = at;
            let mut pieces = Vec::new();
            at += 1;
            if character.is_ascii_digit() || point {
                at = figure_end(characters, start);
                pieces.push(figure(&characters[start..at]));
            } else if is_word_character(character) {
                at = lex_word(characters, start, &mut pieces);
            } else if character == MINUS || (is_dash(character) && !after_word && amount_next) {
                pieces.push(Piece::Word("minus".to_owned()));
            } else {
                pieces.extend(symbol(characters, start, after_word));
            }
            for (part, piece) in pieces.into_iter().enumerate() {
                self.lexemes.push(Lexeme {
                    piece,
                    // The rest of a contraction follows its first word directly.
                    span: base + if part == 0 { start } else { at }..base + at,
                    word: index,
                    first: false,
                    last: false,
                    stop: Stop::Joined,
                    odd: false,
                });
            }
        }
        if let [only] = &mut self.lexemes[first..] {
            (only.first, only.last) = (true, true);
        } else if let [start, .., end] = &mut self.lexemes[first..] {
            (start.first, end.last) = (true, true);
        }
    }

    fn finish(mut self) -> Vec<Token> {
        let (text, count) = (&self.text, self.lexemes.len());
        let start = self.lexemes.first().map_or(0, |first| first.span.start);
        let mut odd = between(text, 0, start).1;
        for at in 0..count {
            let end = self
                .lexemes
                .get(at + 1)
                .map_or(text.len(), |l| l.span.start);
            let (stop, odd_after) = between(text, self.lexemes[at].span.end, end);
            let last = at + 1 == count && stop <= Stop::Space;
            let lexeme = &mut self.lexemes[at];
            lexeme.stop = if last { Stop::Joined } else { stop };
            // 5' and 5" are lengths. After a word they only end a quotation.
            let mark = self.text.get(lexeme.span.end);
            lexeme.odd = odd || odd_after || mark.is_some_and(|&c| is_quote(c));
            odd = odd_after;
        }
        let mut tokens: Vec<Token> = Vec::with_capacity(count);
        // The text between each token and the next one.
        let mut gaps = Vec::with_capacity(count);
        let mut at = 0;
        while at < count {
            let (key, class, next) = read_token(&self.lexemes, at);
            let (first, last) = (&self.lexemes[at], &self.lexemes[next - 1]);
            tokens.push(Token {
                key,
                class,
                words: first.word..last.word + 1,
                starts_word: first.first,
                ends_word: last.last,
                stop: last.stop,
                odd: first.odd || last.odd,
            });
            let end = self.lexemes.get(next).map_or(text.len(), |l| l.span.start);
            gaps.push(last.span.end..end);
            at = next;
        }
        let mut opens = true;
        for (at, gap) in gaps.into_iter().enumerate() {
            let number = |at: Option<usize>| {
                at.and_then(|at| tokens.get(at))
                    .is_some_and(Token::is_number)
            };
            let near_number = number(at.checked_sub(1)) || number(Some(at + 1));
            let ends = ends_sentence(text, gap, opens, near_number);
            opens = ends || (opens && tokens[at].is_filler());
            if ends {
                tokens[at].stop = Stop::Sentence;
            }
        }
        tokens
    }
}

/// Whether a sentence surely ends in the text at `gap`. Only one shape does: a
/// word, one full stop or some "!" and "?", white space, at most one opening
/// quotation mark or bracket, and a number or a word without a small letter
/// first. The full stop must not be one that belongs to its word.
fn ends_sentence(text: &[char], gap: Range<usize>, opens: bool, near_number: bool) -> bool {
    let (before, next) = (&text[..gap.start], &text[gap.end..]);
    let gap = &text[gap];
    let marks = (gap.iter().take_while(|c| matches!(c, '.' | '!' | '?'))).count();
    let (marks, rest) = gap.split_at(marks);
    let spaces = rest.iter().take_while(|c| c.is_whitespace()).count();
    let opened = match &rest[spaces..] {
        [] => true,
        [mark] => {
            matches!(mark, '"' | '\'')
                || matches!(
                    get_general_category(*mark),
                    GeneralCategory::InitialPunctuation | GeneralCategory::OpenPunctuation
                )
        }
        _ => false,
    };
    let word = |c: &char| is_word_character(*c) && !c.is_lowercase();
    if spaces == 0 || !opened || !(next.first().is_some_and(word) || starts_amount(next, 0)) {
        return false;
    }
    match marks {
        [] => false,
        ['.'] => !stop_may_belong(before, next, opens, near_number),
        marks => !marks.contains(&'.'),
    }
}

/// Whether the full stop between `before` and `next` may belong to the last
/// word: a number that opens the sentence, as in a list, or that may go on, a
/// single letter, or an abbreviation. In "Ex-Dr" the last word is "Dr".
fn stop_may_belong(before: &[char], next: &[char], opens: bool, near_number: bool) -> bool {
    let part = |c: &char| is_word_character(*c) || *c == '.';
    let from = before.iter().rposition(|c| !part(c)).map_or(0, |at| at + 1);
    let (outside, word) = before.split_at(from);
    let digits = |word: &[char]| word.iter().all(char::is_ascii_digit);
    match (outside, word) {
        // A symbol, which is only sure right after a word, as in "18%".
        ([.., last, _], []) => return !is_word_character(*last),
        (_, []) => return true,
        // "Isn't" and "it's", and not "gov't".
        ([.., last, mark], ['s' | 'S']) if is_apostrophe(*mark) && is_word_character(*last) => {
            return false;
        }
        ([.., 'n' | 'N', mark], ['t' | 'T']) if is_apostrophe(*mark) => return false,
        _ if digits(word) => return opens || next[0].is_numeric(),
        _ => {}
    }
    // "SEC" where other words have small letters.
    let acronym =
        word.len() > 1 && !word.iter().any(|c| c.is_lowercase()) && has_small_letters(next);
    let capital = word[0].is_uppercase() && !acronym;
    word.split(|c| *c == '.').any(|part| {
        matches!(part, [letter] if letter.is_alphabetic())
            || is_abbreviation(part, capital, acronym, near_number)
    })
}

/// Whether a sentence is written with small letters. The first letter that can
/// show it decides: "I loved it" is, and "I LOVED IT" and "REED left" are not.
fn has_small_letters(sentence: &[char]) -> bool {
    let mut last = ' ';
    for &letter in sentence {
        if matches!(letter, '.' | '!' | '?') {
            return false;
        }
        if letter.is_lowercase() || (letter.is_uppercase() && last.is_alphabetic()) {
            return letter.is_lowercase();
        }
        last = letter;
    }
    false
}

/// Common short forms, and every other one without a vowel. "TV" is none, so the
/// list also has titles such as "dr", for a text with "DR. Reed".
fn is_abbreviation(word: &[char], capital: bool, acronym: bool, near_number: bool) -> bool {
    const ALWAYS: [&str; 80] = [
        "mr", "mrs", "ms", "messrs", "mme", "mlle", "dr", "prof", "st", "ste", "mt", "vs", "etc",
        "jr", "sr", "esq", "gen", "gov", "pres", "sen", "rep", "atty", "amb", "supt", "insp",
        "det", "adm", "brig", "col", "maj", "lt", "sgt", "cpl", "pvt", "capt", "cmdr", "rev",
        "hon", "fig", "approx", "inc", "corp", "co", "ltd", "bros", "assn", "assoc", "ave", "blvd",
        "rd", "hwy", "pkwy", "rte", "dept", "univ", "al", "jan", "feb", "mar", "apr", "jun", "jul",
        "aug", "sep", "sept", "oct", "nov", "dec", "mon", "tue", "tues", "thu", "thur", "thurs",
        "fri", "apt", "ext", "intl", "natl", "calif",
    ];
    // These may be words, so they count only with a capital or beside a number.
    const MEASURES: [&str; 20] = [
        "min", "sec", "hr", "hrs", "lb", "lbs", "oz", "sq", "yd", "yds", "ft", "est", "nos", "vol",
        "ch", "pg", "pp", "art", "ver", "ca",
    ];
    const DAYS: [&str; 3] = ["wed", "sat", "sun"];
    let word: String = word.iter().flat_map(|c| c.to_lowercase()).collect();
    // "5oz" and "21st".
    let unit = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let near_number = near_number || unit.len() < word.len();
    let letters = word.len() > 1 && word.bytes().all(|byte| byte.is_ascii_alphabetic());
    ALWAYS.contains(&word.as_str())
        || (letters && !acronym && !word.contains(['a', 'e', 'i', 'o', 'u', 'y']))
        || ((near_number || capital) && MEASURES.contains(&unit))
        || (capital && DAYS.contains(&unit))
        || (near_number && unit == "no")
}

/// Classify the text between two pieces, and say whether any of it could
/// change a number. Only the punctuation listed here could not.
fn between(text: &[char], from: usize, to: usize) -> (Stop, bool) {
    let gap = &text[from..to];
    let inside = from > 0 && to < text.len();
    match gap {
        [] => return (Stop::Joined, false),
        [' '] => return (Stop::Space, false),
        ['-' | '\u{2010}' | '\u{2011}'] if inside => return (Stop::Hyphen, false),
        _ => {}
    }
    let ends = |c: &char| matches!(c, '.' | '!' | '?' | '\u{2026}');
    let parts = |c: &char| ends(c) || matches!(c, ',' | ':' | ';');
    let known = |c: &char| {
        parts(c)
            || matches!(c, ' ' | '\u{2014}' | '\u{2015}')
            || is_quote(*c)
            || matches!(
                get_general_category(*c),
                GeneralCategory::OpenPunctuation | GeneralCategory::ClosePunctuation
            )
    };
    let stop = if gap.iter().any(ends) {
        Stop::MaybeSentence
    } else if gap.iter().all(|c| *c == ' ') {
        Stop::Space
    } else if gap.iter().all(|c| matches!(c, ' ' | ',')) {
        Stop::Comma
    } else {
        Stop::Break
    };
    // In "a,5" or "a.5" the mark may belong to the 5.
    let dots = gap.contains(&'\u{2026}') || gap.windows(2).any(|pair| pair == ['.', '.']);
    let mut touching = gap.rsplit(|c| *c == ' ').next().unwrap_or_default().iter();
    let touches = to < text.len() && !dots && touching.any(parts);
    (stop, touches || !gap.iter().all(known))
}

/// Symbols with a name, or that carry meaning. Any other one stays in the text
/// between two pieces.
fn symbol(characters: &[char], at: usize, after_word: bool) -> Option<Piece> {
    let (character, next) = (characters[at], characters.get(at + 1).copied());
    // "C#", and not "five#".
    let letter = characters[..at].last().is_some_and(|c| c.is_alphabetic())
        && !(at > 1 && is_word_character(characters[at - 2]));
    let name = match character {
        '&' => "and",
        '%' => "percent",
        '+' => "plus",
        '@' if next.is_some_and(char::is_alphabetic) => "at",
        '=' => return Some(Piece::Unread("equals".to_owned())),
        '@' => return Some(Piece::Unread("at".to_owned())),
        '\u{b0}' => "degrees",
        '#' if letter => "sharp",
        '#' if next.is_some_and(|c| c.is_ascii_digit()) => "number",
        '.' if after_word && next.is_some_and(char::is_lowercase) => "dot",
        '~' | '|' => return None,
        // Per mille and the one-character degree units.
        '\u{2030}' | '\u{2103}' | '\u{2109}' => return Some(Piece::Unread(character.to_string())),
        _ if get_general_category(character) == GeneralCategory::MathSymbol => {
            return Some(Piece::Unread(character.to_string()));
        }
        _ => return currency(character),
    };
    Some(Piece::Word(name.to_owned()))
}

/// The end of a run that starts with a digit, such as "1,200", "18th" or "10-7".
fn figure_end(characters: &[char], start: usize) -> usize {
    let mut at = start;
    while let Some(&character) = characters.get(at) {
        let dash = is_dash(character) && character != MINUS;
        let joins = (matches!(character, '.' | ',' | ':' | '/') || dash)
            && characters.get(at + 1).is_some_and(char::is_ascii_digit);
        if !is_word_character(character) && !joins {
            break;
        }
        at += 1;
    }
    at
}

/// The written forms that the grammar in `numbers` knows.
fn figure(characters: &[char]) -> Piece {
    let text: String = characters
        .iter()
        .map(|&c| if is_dash(c) { '-' } else { c })
        .collect();
    if let Some(value) = plain_decimal(&text) {
        return Piece::Digits(value);
    }
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let known = if let Some((left, right)) = text.split_once('-') {
        plain_decimal(left).is_some() && plain_decimal(right).is_some()
    } else if let Some((left, right)) = text.split_once('/') {
        digits(left) && digits(right)
    } else if let Some((left, right)) = text.split_once(':') {
        digits(left) && left.len() <= 2 && digits(right) && right.len() <= 2
    } else {
        let split = text.find(char::is_alphabetic).unwrap_or(text.len());
        let (amount, suffix) = text.split_at(split);
        let value = plain_decimal(amount);
        if matches!(suffix, "st" | "nd" | "rd" | "th") {
            let order = value.and_then(|value| value.parse().ok());
            return order
                .filter(|order| suffix == order_suffix(*order))
                .map_or_else(|| Piece::Unread(text.to_lowercase()), Piece::Ordinal);
        }
        value.is_some() && suffix.chars().all(char::is_alphabetic)
    };
    if known {
        Piece::Figure(text)
    } else {
        Piece::Unread(text.to_lowercase())
    }
}

const fn order_suffix(value: u64) -> &'static str {
    match (value % 100, value % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    }
}

/// "1,200.50" as "1200.50". Trailing zeros stay: version 2.0 is not version 2.
fn plain_decimal(text: &str) -> Option<String> {
    let (whole, fraction) = text
        .split_once('.')
        .map_or((text, None), |(whole, fraction)| (whole, Some(fraction)));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if fraction.is_some_and(|fraction| fraction.is_empty() || !digits(fraction)) {
        return None;
    }
    let mut groups = whole.split(',');
    let head = groups.next()?;
    let mut value = if head.is_empty() { "0" } else { head }.to_owned();
    if !digits(&value) || (whole.contains(',') && !(1..=3).contains(&head.len())) {
        return None;
    }
    for group in groups {
        if group.len() != 3 || !digits(group) {
            return None;
        }
        value.push_str(group);
    }
    if let Some(fraction) = fraction {
        value.push('.');
        value.push_str(fraction);
    }
    Some(value)
}

fn lex_word(characters: &[char], start: usize, out: &mut Vec<Piece>) -> usize {
    let mut at = start;
    let mut text = String::new();
    while let Some(&character) = characters.get(at) {
        let next_is_word = characters
            .get(at + 1)
            .is_some_and(|&next| is_word_character(next));
        if is_word_character(character) {
            text.extend(character.to_lowercase());
        } else if is_apostrophe(character) && next_is_word {
            text.push('\'');
        } else if !(character == '.' && next_is_word && is_initial(characters, start, at)) {
            break;
        }
        at += 1;
    }
    if !text.contains(char::is_numeric) {
        expand(&text, out);
    } else if text
        .chars()
        .all(|c| c.is_alphabetic() || c.is_ascii_digit())
    {
        out.push(Piece::Figure(text));
    } else {
        out.push(Piece::Unread(text));
    }
    at
}

/// A dot inside initials such as "U.S." or "p.m."
fn is_initial(characters: &[char], start: usize, dot: usize) -> bool {
    let alone = |at: usize| {
        characters[at].is_alphabetic()
            && (at == start || characters[at - 1] == '.')
            && characters
                .get(at + 1)
                .is_none_or(|&next| !is_word_character(next))
    };
    alone(dot - 1) && alone(dot + 1)
}

/// Spell out contractions that have one reading. "It's" and "I'd" have two, so
/// they only match themselves.
fn expand(text: &str, out: &mut Vec<Piece>) {
    const ENDINGS: [(&str, &str); 4] = [
        ("n't", "not"),
        ("'re", "are"),
        ("'ve", "have"),
        ("'ll", "will"),
    ];
    let mut tail = Vec::new();
    let mut stem = text;
    while let Some((rest, word)) = ENDINGS
        .iter()
        .find_map(|(ending, word)| Some((stem.strip_suffix(ending)?, *word)))
        .filter(|(rest, _)| !rest.is_empty() && *rest != "ai")
    {
        tail.push(word);
        stem = rest;
    }
    let negated = tail.last() == Some(&"not");
    let (stem, extra) = match stem {
        "ca" if negated => ("can", None),
        "wo" if negated => ("will", None),
        "sha" if negated => ("shall", None),
        "cannot" => ("can", Some("not")),
        "let's" => ("let", Some("us")),
        "i'm" => ("i", Some("am")),
        "okay" => ("ok", None),
        "versus" => ("vs", None),
        other => (other, None),
    };
    let keep = stem.ends_with("'d");
    let stem = stem
        .chars()
        .filter(|&character| keep || character != '\'')
        .collect();
    out.push(Piece::Word(stem));
    for word in extra.into_iter().chain(tail.into_iter().rev()) {
        out.push(Piece::Word(word.to_owned()));
    }
}

fn read_token(lexemes: &[Lexeme], at: usize) -> (String, Class, usize) {
    if let Some((order, next)) = numbers::spoken_ordinal(lexemes, at) {
        return (format!("{order}th"), Class::Ordinal(order), next);
    }
    if let Some((key, cardinal, next)) = numbers::cardinal(lexemes, at) {
        return (key, Class::Cardinal(cardinal), next);
    }
    if let Some(("percent", next)) = numbers::unit(lexemes, at) {
        return ("percent".to_owned(), Class::Unit, next);
    }
    let (key, class) = match &lexemes[at].piece {
        Piece::Word(word) if word == "negative" && before_amount(lexemes, at) => {
            ("minus".to_owned(), Class::Sign)
        }
        Piece::Word(word) => (word.clone(), numbers::classify(word)),
        Piece::Ordinal(order) => (format!("{order}th"), Class::Ordinal(*order)),
        Piece::Figure(text) => (text.to_lowercase(), Class::Figure(text.clone())),
        Piece::Digits(text) | Piece::Unread(text) => (text.clone(), Class::Unread),
        Piece::Currency(unit) => ((*unit).to_owned(), Class::Currency),
    };
    (key, class, at + 1)
}

fn before_amount(lexemes: &[Lexeme], at: usize) -> bool {
    lexemes[at].stop == Stop::Space && numbers::cardinal(lexemes, at + 1).is_some()
}
