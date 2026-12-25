//! Turning written and recognized words into tokens that can be compared.
//!
//! Case, typographic apostrophes and punctuation do not matter. Numbers,
//! units, signs and negations always do. The number rules are English and
//! deliberately small: a phrase they cannot read one way stays separate
//! numbers instead of becoming a guess.

use std::ops::Range;

use unicode_general_category::{GeneralCategory, get_general_category};

/// One comparable token and the words it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Token {
    pub(super) key: String,
    pub(super) kind: Kind,
    /// Indices of the words this token was read from.
    pub(super) words: Range<usize>,
    /// The token begins at the start of its first word.
    pub(super) starts_word: bool,
    /// The token finishes at the end of its last word.
    pub(super) ends_word: bool,
    pub(super) stop: Stop,
    pub(super) open: Open,
}

/// Sides on which this token is inside a phrase that may be one longer number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Open {
    pub(super) before: bool,
    pub(super) after: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Word,
    /// A plain amount, such as "18", "eighteen percent" or "$5".
    Amount,
    /// Any other token with digits or an order in it, such as "21st" or "1:20".
    Figure,
}

/// The strongest punctuation after a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stop {
    None,
    Comma,
    /// Any other punctuation, such as a colon, bracket, quotation mark or long dash.
    Break,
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
        !matches!(self.kind, Kind::Word)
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
        || before.iter().any(|piece| piece.stop != Stop::None)
        || pieces.iter().any(|piece| {
            piece.kind != Kind::Word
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
    let mut lexemes = Vec::new();
    for (index, word) in words.enumerate() {
        lex(word, index, &mut lexemes);
    }
    let mut tokens = read_numbers(&lexemes);
    mark_open_numbers(&mut tokens);
    tokens
}

#[derive(Debug)]
struct Lexeme {
    piece: Piece,
    word: usize,
    first: bool,
    last: bool,
    stop: Stop,
}

#[derive(Debug, PartialEq, Eq)]
enum Piece {
    Word(String),
    /// A plain decimal number without separators.
    Digits(String),
    /// Any other written figure, compared exactly.
    Figure(String),
    /// A currency sign, named by the spoken unit.
    Currency(&'static str),
}

impl Lexeme {
    fn word(&self) -> &str {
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

const fn currency(character: char) -> Option<&'static str> {
    match character {
        '$' => Some("dollar"),
        '\u{20ac}' => Some("euro"),
        '\u{a3}' => Some("pound"),
        _ => None,
    }
}

fn lex(word: &str, index: usize, out: &mut Vec<Lexeme>) {
    let characters: Vec<char> = word.chars().collect();
    let first = out.len();
    let operator = characters.len() == 1 && ends_in_number(out);
    let mut at = 0;
    while let Some(&character) = characters.get(at) {
        let next = characters.get(at + 1).copied();
        let after_word = at > 0 && is_word_character(characters[at - 1]);
        let mut push = |piece| {
            out.push(Lexeme {
                piece,
                word: index,
                first: false,
                last: false,
                stop: Stop::None,
            });
        };
        let amount_next = starts_amount(&characters, at + 1);
        let after_digit = at > 0 && characters[at - 1].is_numeric();
        let point = character == '.' && !after_word && starts_amount(&characters, at);
        if character.is_ascii_digit() || point {
            at = lex_figure(&characters, at, &mut push);
            continue;
        }
        if is_word_character(character) {
            at = lex_word(&characters, at, &mut push);
            continue;
        }
        if let Some(unit) = currency(character) {
            push(Piece::Currency(unit));
        } else if character == MINUS || (is_dash(character) && !after_word && amount_next) {
            push(Piece::Word("minus".to_owned()));
        } else if is_dash(character) && after_digit && amount_next {
            push(Piece::Word("-".to_owned()));
        } else if matches!(character, '*' | '^') && (operator || (after_digit && amount_next)) {
            // "2*3" is not the two numbers side by side.
            push(Piece::Word(character.to_string()));
        } else if let Some(name) = symbol_name(character, next, after_word) {
            push(Piece::Word(name));
        } else if character == '.' && after_word && next.is_some_and(char::is_lowercase) {
            push(Piece::Word("dot".to_owned()));
        } else if let Some(last) = out.last_mut() {
            // One hyphen on a word joins it. A lone or double one separates.
            let hyphen = (after_word || next.is_some_and(is_word_character))
                && !next.is_some_and(is_dash)
                && !(at > 0 && is_dash(characters[at - 1]));
            last.stop = last.stop.max(stop(character, hyphen));
        }
        at += 1;
    }
    if out.len() > first {
        out[first].first = true;
        let last = out.len() - 1;
        out[last].last = true;
    }
}

/// A number that ends the words read so far.
fn ends_in_number(lexemes: &[Lexeme]) -> bool {
    lexemes.last().is_some_and(|last| {
        last.stop == Stop::None
            && (scale_word(last.word()).is_some() || amount(lexemes, lexemes.len() - 1).is_some())
    })
}

fn stop(character: char, hyphen: bool) -> Stop {
    match character {
        '.' | '!' | '?' | '\u{2026}' => Stop::Sentence,
        ',' => Stop::Comma,
        '-' | '\u{2010}' | '\u{2011}' if hyphen => Stop::None,
        '|' => Stop::Break,
        _ if character == '*' || is_apostrophe(character) => Stop::None,
        // "One thousand\u{2013}five" is a range, not 1005.
        _ if is_punctuation(character) => Stop::Break,
        _ => Stop::None,
    }
}

/// Punctuation that can part two words. A low line joins them.
fn is_punctuation(character: char) -> bool {
    matches!(
        get_general_category(character),
        GeneralCategory::DashPunctuation
            | GeneralCategory::OpenPunctuation
            | GeneralCategory::ClosePunctuation
            | GeneralCategory::InitialPunctuation
            | GeneralCategory::FinalPunctuation
            | GeneralCategory::OtherPunctuation
    )
}

/// Symbols that carry meaning are never dropped as punctuation.
fn symbol_name(character: char, next: Option<char>, after_word: bool) -> Option<String> {
    Some(
        match character {
            '&' => "and",
            '%' => "percent",
            '+' => "plus",
            '=' => "equals",
            '@' => "at",
            '\u{b0}' => "degrees",
            '#' if after_word => "sharp",
            '#' if next.is_some_and(|c| c.is_ascii_digit()) => "number",
            '~' | '|' => return None,
            // Per mille and the one-character degree units.
            '\u{2030}' | '\u{2103}' | '\u{2109}' => return Some(character.to_string()),
            _ if is_currency(character)
                || get_general_category(character) == GeneralCategory::MathSymbol =>
            {
                return Some(character.to_string());
            }
            _ => return None,
        }
        .to_owned(),
    )
}

/// Read a run that starts with a digit, such as "1,200", "18th" or "10-7".
fn lex_figure(characters: &[char], start: usize, push: &mut impl FnMut(Piece)) -> usize {
    let mut at = start;
    while let Some(&character) = characters.get(at) {
        let joins = (matches!(character, '.' | ',' | ':' | '/') || is_dash(character))
            && characters.get(at + 1).is_some_and(char::is_ascii_digit);
        if !is_word_character(character) && !joins {
            break;
        }
        at += 1;
    }
    let text: String = characters[start..at]
        .iter()
        .map(|&c| if is_dash(c) { '-' } else { c })
        .flat_map(char::to_lowercase)
        .collect();
    push(plain_decimal(&text).map_or_else(
        || {
            let order = ["st", "nd", "rd", "th"]
                .iter()
                .find_map(|suffix| text.strip_suffix(suffix))
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()));
            Piece::Figure(order.map_or_else(|| text.clone(), order_key))
        },
        Piece::Digits,
    ));
    at
}

fn order_key(value: impl std::fmt::Display) -> String {
    format!("{value}th")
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

fn lex_word(characters: &[char], start: usize, push: &mut impl FnMut(Piece)) -> usize {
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
    if text.contains(|character: char| character.is_ascii_digit()) {
        push(Piece::Figure(text));
    } else {
        expand(&text, push);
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
fn expand(text: &str, push: &mut impl FnMut(Piece)) {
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
    push(Piece::Word(stem));
    for word in extra.into_iter().chain(tail.into_iter().rev()) {
        push(Piece::Word(word.to_owned()));
    }
}

fn read_numbers(lexemes: &[Lexeme]) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(lexemes.len());
    let mut at = 0;
    while at < lexemes.len() {
        let (key, kind, next) = read_token(lexemes, at);
        let (first, last) = (&lexemes[at], &lexemes[next - 1]);
        tokens.push(Token {
            key,
            kind,
            words: first.word..last.word + 1,
            starts_word: first.first,
            ends_word: last.last,
            stop: last.stop,
            open: Open::default(),
        });
        at = next;
    }
    tokens
}

fn read_token(lexemes: &[Lexeme], at: usize) -> (String, Kind, usize) {
    // The sign in "5$ 6 times" belongs to the 5.
    let used = at > 0
        && lexemes[at - 1].word == lexemes[at].word
        && matches!(lexemes[at - 1].piece, Piece::Digits(_));
    let sign = match lexemes[at].piece {
        Piece::Currency(unit) if joins(lexemes, at) && !used => Some(unit),
        _ => None,
    };
    let start = at + usize::from(sign.is_some());
    if let Some((order, next)) = spoken_order(lexemes, at) {
        return (order_key(order), Kind::Figure, next);
    }
    if let Some((value, next)) = amount(lexemes, start) {
        let (unit, next) = match (sign, spoken_unit(lexemes, next)) {
            (Some(sign), Some((unit, after))) if unit == sign => (Some(sign), after),
            (None, Some((unit, after))) => (Some(unit), after),
            (sign, _) => (sign, next),
        };
        let key = unit.map_or_else(|| value.clone(), |unit| format!("{value} {unit}"));
        return (key, Kind::Amount, next);
    }
    match &lexemes[at].piece {
        Piece::Word(word) if word == "negative" && at + 1 < lexemes.len() => {
            let signed = joins(lexemes, at)
                && (amount(lexemes, at + 1).is_some()
                    || matches!(lexemes[at + 1].piece, Piece::Currency(_)));
            let key = if signed { "minus" } else { word };
            (key.to_owned(), Kind::Word, at + 1)
        }
        Piece::Word(word) => (word.clone(), Kind::Word, at + 1),
        Piece::Digits(text) | Piece::Figure(text) => (text.clone(), Kind::Figure, at + 1),
        Piece::Currency(unit) => ((*unit).to_owned(), Kind::Word, at + 1),
    }
}

/// Whether nothing separates this lexeme from the next one.
fn joins(lexemes: &[Lexeme], at: usize) -> bool {
    at + 1 < lexemes.len() && lexemes[at].stop == Stop::None
}

/// The unit spoken right after an amount that ends before `at`.
fn spoken_unit(lexemes: &[Lexeme], at: usize) -> Option<(&'static str, usize)> {
    if !joins(lexemes, at - 1) {
        return None;
    }
    let unit = match lexemes[at].word() {
        "percent" => "percent",
        "per" if joins(lexemes, at) && lexemes[at + 1].word() == "cent" => {
            return Some(("percent", at + 2));
        }
        "dollar" | "dollars" => "dollar",
        "euro" | "euros" => "euro",
        "pound" | "pounds" => "pound",
        _ => return None,
    };
    Some((unit, at + 1))
}

fn below_twenty(word: &str) -> Option<u64> {
    const WORDS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    WORDS
        .iter()
        .position(|candidate| *candidate == word)
        .map(|value| value as u64)
}

fn tens(word: &str) -> Option<u64> {
    const WORDS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    WORDS
        .iter()
        .position(|candidate| *candidate == word)
        .map(|value| (value as u64 + 2) * 10)
}

/// The number of zeros a scale word adds.
fn scale(word: &str) -> Option<u32> {
    Some(match word {
        "thousand" => 3,
        "million" => 6,
        "billion" => 9,
        "trillion" => 12,
        _ => return None,
    })
}

fn order_word(word: &str) -> Option<u64> {
    const WORDS: [&str; 20] = [
        "",
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
    ];
    if word.is_empty() {
        return None;
    }
    WORDS
        .iter()
        .position(|candidate| *candidate == word)
        .map(|value| value as u64)
        .or_else(|| tens(&format!("{}y", word.strip_suffix("ieth")?)))
}

/// "Third" and "twenty third". "Twenty second" can also be a length of time,
/// so it stays two tokens.
fn spoken_order(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize)> {
    if let Some(order) = order_word(lexemes[at].word()) {
        return Some((order, at + 1));
    }
    let tens = tens(lexemes[at].word())?;
    if !joins(lexemes, at) || lexemes[at + 1].word() == "second" {
        return None;
    }
    let unit = order_word(lexemes[at + 1].word()).filter(|unit| *unit < 10)?;
    Some((tens + unit, at + 2))
}

/// The longest amount that starts here and has one reading.
fn amount(lexemes: &[Lexeme], at: usize) -> Option<(String, usize)> {
    if let Piece::Digits(digits) = &lexemes[at].piece {
        let (value, next) = spoken_fraction(lexemes, digits, at + 1);
        return Some(written_scale(lexemes, value, next));
    }
    let (mut total, mut next, limit) = whole(lexemes, at)?;
    if limit.is_none() {
        let (value, after) = spoken_fraction(lexemes, &total.to_string(), next);
        if after > next {
            return Some(written_scale(lexemes, value, after));
        }
    }
    let mut limit = limit;
    while let Some(ceiling) = limit {
        let Some((more, after, smaller)) = next_group(lexemes, next, ceiling) else {
            break;
        };
        let Some(sum) = total.checked_add(more) else {
            break;
        };
        (total, next, limit) = (sum, after, smaller);
    }
    Some((total.to_string(), next))
}

/// One group and its scale word. The third value is the scale, below which
/// another group may follow.
fn whole(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize, Option<u64>)> {
    let (value, next) = group(lexemes, at)?;
    if joins(lexemes, next - 1)
        && let Some(zeros) = scale(lexemes[next].word())
    {
        let unit = 10_u64.pow(zeros);
        return Some((value.checked_mul(unit)?, next + 1, Some(unit)));
    }
    Some((value, next, None))
}

fn next_group(lexemes: &[Lexeme], at: usize, ceiling: u64) -> Option<(u64, usize, Option<u64>)> {
    if at >= lexemes.len() || lexemes[at - 1].stop > Stop::Comma {
        return None;
    }
    let and = lexemes[at].word() == "and" && joins(lexemes, at);
    let start = at + usize::from(and);
    // "A hundred" starts a number of its own here.
    if matches!(lexemes[start].word(), "a" | "an") {
        return None;
    }
    let (value, next, limit) = whole(lexemes, start)?;
    // "One thousand and two hundred" can be one number or two, and so can "one
    // thousand, five".
    let small = value < 100 && limit.is_none();
    let one_reading = small == and || (!and && lexemes[at - 1].stop == Stop::None);
    (value > 0 && value < ceiling && one_reading).then_some((value, next, limit))
}

/// A number below one hundred, or that many hundreds and the rest.
fn group(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize)> {
    let hundred_follows =
        |next: usize| joins(lexemes, next - 1) && lexemes[next].word() == "hundred";
    let (value, next) = match lexemes[at].word() {
        "a" | "an"
            if joins(lexemes, at)
                && (hundred_follows(at + 1) || scale(lexemes[at + 1].word()).is_some()) =>
        {
            (1, at + 1)
        }
        _ => below_hundred(lexemes, at)?,
    };
    if value == 0 || !hundred_follows(next) {
        return Some((value, next));
    }
    let (value, next) = (value * 100, next + 1);
    if !joins(lexemes, next - 1) {
        return Some((value, next));
    }
    let and = lexemes[next].word() == "and" && joins(lexemes, next);
    let rest = below_hundred(lexemes, next + usize::from(and))
        .filter(|(rest, after)| *rest > 0 && !hundred_follows(*after));
    Some(rest.map_or((value, next), |(rest, after)| (value + rest, after)))
}

fn below_hundred(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize)> {
    let word = lexemes[at].word();
    if let Some(value) = below_twenty(word) {
        return Some((value, at + 1));
    }
    let value = tens(word)?;
    let unit = joins(lexemes, at)
        .then(|| below_twenty(lexemes[at + 1].word()))
        .flatten()
        .filter(|unit| (1..10).contains(unit));
    Some(unit.map_or((value, at + 1), |unit| (value + unit, at + 2)))
}

/// "Point five" after a whole number.
fn spoken_fraction(lexemes: &[Lexeme], whole: &str, at: usize) -> (String, usize) {
    let unchanged = (whole.to_owned(), at);
    if whole.contains('.')
        || !joins(lexemes, at - 1)
        || lexemes[at].word() != "point"
        || !joins(lexemes, at)
    {
        return unchanged;
    }
    if let Piece::Digits(digits) = &lexemes[at + 1].piece
        && !digits.contains('.')
    {
        return (format!("{whole}.{digits}"), at + 2);
    }
    let mut value = format!("{whole}.");
    let mut next = at + 1;
    while next == at + 1 || joins(lexemes, next - 1) {
        let digit = match lexemes[next].word() {
            "oh" => Some(0),
            word => below_twenty(word).filter(|digit| *digit < 10),
        };
        let Some(digit) = digit else { break };
        value.push_str(&digit.to_string());
        next += 1;
    }
    if next == at + 1 {
        unchanged
    } else {
        (value, next)
    }
}

/// "1.5 million" and "5 hundred thousand".
fn written_scale(lexemes: &[Lexeme], value: String, at: usize) -> (String, usize) {
    let (mut value, mut next) = (value, at);
    let mut zeros = 0;
    if joins(lexemes, next - 1) && lexemes[next].word() == "hundred" {
        zeros += 2;
        next += 1;
    }
    if joins(lexemes, next - 1)
        && let Some(more) = scale(lexemes[next].word())
    {
        zeros += more;
        next += 1;
    }
    for _ in 0..zeros {
        match value.find('.') {
            None => value.push('0'),
            Some(point) => {
                let digit = value.remove(point + 1);
                value.insert(point, digit);
                if value.ends_with('.') {
                    value.pop();
                }
            }
        }
    }
    if zeros > 0 {
        let whole = value.find('.').unwrap_or(value.len());
        let leading = value[..whole]
            .bytes()
            .take_while(|byte| *byte == b'0')
            .count()
            .min(whole - 1);
        value.drain(..leading);
    }
    (value, next)
}

/// Mark every token inside a phrase that may be one longer number, such as
/// "one hundred and first" or "minus five". A line that starts or ends between
/// those tokens may have only part of the number.
fn mark_open_numbers(tokens: &mut [Token]) {
    for end in 1..tokens.len() {
        let Some(start) = number_link(tokens, end) else {
            continue;
        };
        if tokens[start..end]
            .iter()
            .any(|token| token.stop == Stop::Sentence)
        {
            continue;
        }
        for token in &mut tokens[start..end] {
            token.open.after = true;
        }
        for token in &mut tokens[start + 1..=end] {
            token.open.before = true;
        }
    }
}

/// The token before `end` that `end` may continue as one number.
fn number_link(tokens: &[Token], end: usize) -> Option<usize> {
    let key = |at: usize| tokens[at].key.as_str();
    let number = |at: usize| is_figure(key(at)) || scale_word(key(at)).is_some();
    let order = is_order(key(end));
    let part = is_part(key(end));
    let continues = order || part || number(end) || key(end) == "point";
    // Hesitations do not end a number.
    let previous = |at: usize| (0..at).rev().find(|&at| !tokens[at].is_filler());
    let near = previous(end).filter(|_| continues)?;
    if number(near) || (matches!(key(near), "minus" | "negative" | "point" | "-") && !part) {
        return Some(near);
    }
    let far = previous(near)?;
    match key(near) {
        "and" if part => number(far).then_some(far),
        "and" if hundreds(key(far)) => Some(far),
        "oh" if number(far) && number(end) => Some(far),
        "a" if (part || order) && key(far) == "and" => previous(far).filter(|&at| number(at)),
        _ => None,
    }
}

/// "5", "5 dollar", "1:20" or "\u{bd}", but not "5th".
fn is_figure(key: &str) -> bool {
    key.starts_with(char::is_numeric) && !is_order(key)
}

/// "5th", or "hundredth", which stays a word.
fn is_order(key: &str) -> bool {
    key.strip_suffix("th").is_some_and(|value| {
        scale_word(value).is_some()
            || (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// The second word of "two thirds" or "one half".
fn is_part(key: &str) -> bool {
    let one = key.strip_suffix('s').unwrap_or_default();
    matches!(key, "half" | "halves" | "quarter" | "quarters")
        || (one != "second" && (order_word(one).is_some() || is_order(one)))
}

fn scale_word(word: &str) -> Option<u32> {
    if word == "hundred" {
        Some(2)
    } else {
        scale(word)
    }
}

/// Whether "and five" could still belong to this number.
fn hundreds(key: &str) -> bool {
    scale_word(key).is_some()
        || (key.ends_with("00") && key.bytes().all(|byte| byte.is_ascii_digit()))
}
