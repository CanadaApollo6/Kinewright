//! Reading numbers, in digits and in words. The rules are English.
//!
//! A number phrase is every number, number word and sign that stand together
//! up to an ordinary word or the end of a sentence. A phrase has a value only
//! when all of it fits this grammar. Anything else is unclear, and a take that
//! touches an unclear phrase, or cuts any phrase, is never a clean one.
//!
//! A cut can also leave out words that change an amount without being part of
//! its phrase. An amount is a number, fraction, scale, unit or measure, and "a"
//! counts as one. So a take is not clean either when the nearest words on both
//! sides of one of its edges, past hesitations and linking words such as "and",
//! "of" and "to", belong to amounts: "half | a second", "a dollar | and 50
//! cents". The same holds when the words left out change what follows them, as
//! in "over | 50", "two of | the players", "half | the crowd" and "a loaf | and
//! a half". `edges` has this rule. Otherwise a take that starts and ends with
//! ordinary words is not affected by the numbers beside it.
//!
//! ```text
//! phrase   = item { ( "," | "and" | ", and" ) item }
//! item     = [ about | "number" | "#" | sign ] core [ unit ]
//! core     = cardinal [ "plus" ] | ordinal | figure | year | part | mixed
//!          | cardinal ( ordinal | part | "dozen" )      5 first downs, two thirds
//!          | ordinal ( part | scale | cardinal ... )  third quarter, first two
//!          | decimal cardinal                         a 4.5 forty
//!          | small digits "-"                         two 50-yard kicks
//!          | [ "a" ] ( few | couple | several ) [ "of" ] ( scale+ | "dozen" )
//!          | "a dozen" | "half a" ( scale | "dozen" ) | loose [ "of" loose ]
//! cardinal = [ currency ] digits [ scale ]            1,012  $1.5 million
//!          | 11..99 "hundred" [ 1..99 ]                twenty-five hundred
//!          | words below 1000 with falling scales     one hundred and four
//!          | words "point" digit words                four point five
//! ordinal  = 21st | first | twenty-first
//! figure   = 24-17 | 9/11 | 6:30 | [ currency ] 4K | MP3
//! year     = ( nineteen | twenty ) 10..99             twenty twenty-four
//! part     = [ "a" ] ( half | quarter | third ... )
//! mixed    = cardinal "and" ( part | 1/2 ) [ scale ]  two and a half million
//! loose    = hundreds | dozens | tens | nineties | hundredth
//! ```
//!
//! "And" inside a spoken cardinal comes only before its last part below 100,
//! and no scale follows that part: "one hundred and two thousand" may be two
//! numbers. For the same reason two items in a list are refused when the
//! second could continue the first, as in "one thousand, five" and "2, and 1/2".

use std::ops::Range;

use super::words::{Lexeme, Piece, Stop, Token};

/// What a token can be in a number phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Class {
    /// Not part of any number.
    Word,
    Filler,
    And,
    A,
    Of,
    Point,
    Oh,
    /// "About" and its synonyms, and "number" in "number one".
    About,
    Sign,
    /// A currency sign without an amount of its own, as in "$10K".
    Currency,
    Unit,
    Quantity,
    /// "Hundred" or "million" without a number of its own.
    Scale,
    Dozen,
    /// "Half", "quarters" or "thirds".
    Part,
    Loose,
    Cardinal(Cardinal),
    Ordinal(u64),
    /// Another written form, with its own letter case: 5M is not 5m.
    Figure(String),
    /// A symbol or a written form outside the grammar.
    Unread,
}

impl Class {
    pub(super) const fn is_number(&self) -> bool {
        matches!(
            self,
            Self::Cardinal(_) | Self::Ordinal(_) | Self::Figure(_) | Self::Unread
        )
    }

    /// A fraction such as "half", or the end of "one third".
    const fn is_part(&self) -> bool {
        matches!(self, Self::Part | Self::Ordinal(3..))
    }
}

/// How a cardinal is written, and what could continue it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Cardinal {
    /// Digits only, without a scale word.
    written: bool,
    decimal: bool,
    /// "And" stands inside.
    and: bool,
    edges: Edges,
}

/// Whether two neighbouring numbers could be one longer number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edges {
    /// The first group, such as 200 in "two hundred thousand", and its scale.
    group: u64,
    scale: u32,
    /// A number below this could follow as the rest of this one.
    room: u64,
    /// The scale word it ends on.
    end: u32,
}

impl Default for Edges {
    fn default() -> Self {
        Self {
            group: u64::MAX,
            scale: 0,
            room: 1,
            end: 0,
        }
    }
}

impl Edges {
    const fn continues(self, before: Self) -> bool {
        self.group < before.room && (before.end == 0 || self.scale < before.end)
    }
}

/// The class of one plain word.
pub(super) fn classify(word: &str) -> Class {
    match word {
        "um" | "uh" => Class::Filler,
        "and" => Class::And,
        "a" | "an" => Class::A,
        "of" => Class::Of,
        "point" => Class::Point,
        "oh" | "o" => Class::Oh,
        "about" | "around" | "roughly" | "approximately" | "nearly" | "almost" | "number" => {
            Class::About
        }
        "minus" | "negative" | "plus" => Class::Sign,
        "percent" | "dollar" | "dollars" | "euro" | "euros" | "pound" | "pounds" => Class::Unit,
        "few" | "couple" | "several" => Class::Quantity,
        "dozen" => Class::Dozen,
        "half" | "halves" | "quarter" | "quarters" => Class::Part,
        "tens" | "dozens" => Class::Loose,
        _ if zeros(word).is_some() => Class::Scale,
        _ => match word.strip_suffix('s') {
            Some(one) if one != "second" && order_word(one).is_some() => Class::Part,
            _ if is_loose(word) => Class::Loose,
            _ => Class::Word,
        },
    }
}

/// "Hundreds", "hundredth", "hundredths" and "nineties".
fn is_loose(word: &str) -> bool {
    let one = word.strip_suffix('s').unwrap_or(word);
    let one = one.strip_suffix("th").unwrap_or(one);
    let decade = word.strip_suffix("ies").map(|stem| format!("{stem}y"));
    zeros(one).is_some() || decade.is_some_and(|word| tens(&word).is_some())
}

fn below_twenty(word: &str) -> Option<u64> {
    Some(match word {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    })
}

fn tens(word: &str) -> Option<u64> {
    Some(match word {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

/// The number of zeros a scale word adds.
fn zeros(word: &str) -> Option<u32> {
    match word {
        "hundred" => Some(2),
        "thousand" => Some(3),
        "million" => Some(6),
        "billion" => Some(9),
        "trillion" => Some(12),
        _ => None,
    }
}

fn order_word(word: &str) -> Option<u64> {
    Some(match word {
        "first" => 1,
        "second" => 2,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        "thirteenth" => 13,
        "fourteenth" => 14,
        "fifteenth" => 15,
        "sixteenth" => 16,
        "seventeenth" => 17,
        "eighteenth" => 18,
        "nineteenth" => 19,
        "twentieth" => 20,
        "thirtieth" => 30,
        "fortieth" => 40,
        "fiftieth" => 50,
        "sixtieth" => 60,
        "seventieth" => 70,
        "eightieth" => 80,
        "ninetieth" => 90,
        _ => return None,
    })
}

/// "Third" and "twenty-third". "Twenty third" may be 20 third downs, and
/// "twenty-second" may be a length of time, so both stay apart.
pub(super) fn spoken_ordinal(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize)> {
    if let Some(order) = order_word(lexemes[at].word()) {
        return Some((order, at + 1));
    }
    let tens = tens(lexemes[at].word())?;
    if lexemes[at].stop != Stop::Hyphen || lexemes[at + 1].word() == "second" {
        return None;
    }
    let unit = order_word(lexemes[at + 1].word()).filter(|unit| *unit < 10)?;
    Some((tens + unit, at + 2))
}

/// The unit right after an amount that ends before `at`.
pub(super) fn unit(lexemes: &[Lexeme], at: usize) -> Option<(&'static str, usize)> {
    let unit = match lexemes.get(at)?.word() {
        "percent" => "percent",
        "per" if lexemes[at].stop == Stop::Space && lexemes[at + 1].word() == "cent" => {
            return Some(("percent", at + 2));
        }
        "dollar" | "dollars" => "dollar",
        "euro" | "euros" => "euro",
        "pound" | "pounds" => "pound",
        _ => return None,
    };
    Some((unit, at + 1))
}

/// The cardinal that starts here, as a token key.
pub(super) fn cardinal(lexemes: &[Lexeme], at: usize) -> Option<(String, Cardinal, usize)> {
    let (sign, start) = match lexemes[at].piece {
        Piece::Currency(unit) if lexemes[at].stop == Stop::Joined => (Some(unit), at + 1),
        _ => (None, at),
    };
    let (value, mut card, next) = match &lexemes.get(start)?.piece {
        Piece::Digits(digits) => written(lexemes, digits, start),
        _ if sign.is_some() => return None,
        _ => spoken(lexemes, start)?,
    };
    let after = unit(lexemes, next).filter(|_| lexemes[next - 1].stop <= Stop::Space);
    let (unit, next) = match (sign, after) {
        (Some(sign), Some((unit, after))) if unit == sign => (Some(sign), after),
        (None, Some((unit, after))) => (Some(unit), after),
        (sign, _) => (sign, next),
    };
    let Some(unit) = unit else {
        return Some((value, card, next));
    };
    card.edges.room = 1;
    Some((format!("{value} {unit}"), card, next))
}

/// Digits, with one scale word as in "1.5 million".
fn written(lexemes: &[Lexeme], digits: &str, at: usize) -> (String, Cardinal, usize) {
    let whole = digits.split('.').next().unwrap_or_default();
    let group = whole.parse().unwrap_or(u64::MAX);
    let decimal = digits.contains('.');
    let zero = digits.trim_matches(['0', '.']).is_empty();
    if let Some(zeros) = scale_after(lexemes, at)
        && !zero
        && !splits(lexemes, at, at + 2)
    {
        return scaled(digits, group, zeros, at + 2);
    }
    let card = Cardinal {
        written: true,
        decimal,
        edges: Edges {
            group,
            ..Edges::default()
        },
        ..Cardinal::default()
    };
    (digits.to_owned(), card, at + 1)
}

/// The zeros of a scale word above "hundred" right after `at`.
fn scale_after(lexemes: &[Lexeme], at: usize) -> Option<u32> {
    let next = lexemes.get(at + 1).filter(|_| linked(lexemes, at))?;
    zeros(next.word()).filter(|zeros| *zeros > 2)
}

fn scaled(value: &str, group: u64, zeros: u32, next: usize) -> (String, Cardinal, usize) {
    let value = shift(value, zeros);
    let edges = Edges {
        group,
        scale: zeros,
        room: room(&value),
        end: zeros,
    };
    let card = Cardinal {
        edges,
        ..Cardinal::default()
    };
    (value, card, next)
}

/// "1.5" with six zeros is "1500000".
fn shift(value: &str, zeros: u32) -> String {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let places = zeros as usize;
    let fraction = format!("{fraction:0<places$}");
    let (moved, rest) = fraction.split_at(places);
    let whole = format!("{whole}{moved}");
    let kept = whole.trim_start_matches('0');
    let whole = if kept.is_empty() { "0" } else { kept };
    if rest.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{rest}")
    }
}

/// What may still follow a spoken number: 100 after "two hundred", 10 after
/// "twenty", and nothing after "ten" or "twelve".
fn room(value: &str) -> u64 {
    if value.len() < 2 || value.contains('.') || value.ends_with("10") {
        return 1;
    }
    let zeros = value.len() - value.trim_end_matches('0').len();
    10_u64.saturating_pow(u32::try_from(zeros).unwrap_or(u32::MAX))
}

const fn linked_by(stop: Stop) -> bool {
    matches!(stop, Stop::Space | Stop::Hyphen)
}

fn linked(lexemes: &[Lexeme], at: usize) -> bool {
    at + 1 < lexemes.len() && linked_by(lexemes[at].stop)
}

fn spaced(lexemes: &[Lexeme], at: usize) -> bool {
    at + 1 < lexemes.len() && lexemes[at].stop == Stop::Space
}

/// "Two hundred-yard games" may be two games of 100 yards.
fn splits(lexemes: &[Lexeme], start: usize, end: usize) -> bool {
    let last = end - 1;
    let one = start + 1 == last && matches!(lexemes[start].word(), "a" | "an");
    lexemes[last].stop == Stop::Hyphen
        && !one
        && lexemes[start..last]
            .iter()
            .any(|lexeme| lexeme.stop == Stop::Space)
}

fn spoken(lexemes: &[Lexeme], at: usize) -> Option<(String, Cardinal, usize)> {
    longest(lexemes, at)
        .filter(|(.., next)| !splits(lexemes, at, *next))
        .or_else(|| {
            let word = lexemes[at].word();
            let value = below_twenty(word).or_else(|| tens(word))?;
            let edges = Edges {
                group: value,
                room: room(&value.to_string()),
                ..Edges::default()
            };
            let card = Cardinal {
                edges,
                ..Cardinal::default()
            };
            Some((value.to_string(), card, at + 1))
        })
}

/// Groups with falling scales, or one group with "point" and digit words.
fn longest(lexemes: &[Lexeme], at: usize) -> Option<(String, Cardinal, usize)> {
    let (first, mut and, mut next) = group(lexemes, at)?;
    let lead = if matches!(lexemes[at].word(), "a" | "an") {
        u64::MAX
    } else {
        first
    };
    // "Twenty-five hundred" stands alone: no scale before or after it.
    let Some(scale) = scale_after(lexemes, next - 1).filter(|_| (1..1_000).contains(&first)) else {
        let (value, after) = spoken_fraction(lexemes, &first.to_string(), next);
        if after > next
            && !and
            && let Some(zeros) = scale_after(lexemes, after - 1)
        {
            return Some(scaled(&value, lead, zeros, after + 1));
        }
        let edges = Edges {
            group: lead,
            room: room(&value),
            ..Edges::default()
        };
        let card = Cardinal {
            decimal: after > next,
            and,
            edges,
            ..Cardinal::default()
        };
        return Some((value, card, after));
    };
    let mut total = first.checked_mul(10_u64.pow(scale))?;
    let mut end = scale;
    next += 1;
    while end > 0 && spaced(lexemes, next - 1) {
        let joined = lexemes[next].word() == "and" && spaced(lexemes, next);
        let start = next + usize::from(joined);
        if matches!(lexemes[start].word(), "a" | "an") {
            break;
        }
        let Some((value, inner, after)) = group(lexemes, start) else {
            break;
        };
        let zeros = scale_after(lexemes, after - 1).unwrap_or(0);
        let part = value * 10_u64.pow(zeros);
        if value >= 1_000 || part == 0 || part >= 10_u64.pow(end) || (joined && part >= 100) {
            break;
        }
        let Some(sum) = total.checked_add(part) else {
            break;
        };
        total = sum;
        and |= joined || inner;
        end = zeros;
        next = after + usize::from(zeros > 0);
    }
    let value = total.to_string();
    let edges = Edges {
        group: lead,
        scale,
        room: room(&value),
        end,
    };
    let card = Cardinal {
        and,
        edges,
        ..Cardinal::default()
    };
    Some((value, card, next))
}

/// A number below one hundred, or that many hundreds and the rest. The second
/// value says that "and" stands inside.
fn group(lexemes: &[Lexeme], at: usize) -> Option<(u64, bool, usize)> {
    let scale = |next: usize| {
        linked(lexemes, next - 1)
            .then(|| zeros(lexemes[next].word()))
            .flatten()
    };
    let (value, next) = match lexemes[at].word() {
        "a" | "an" if scale(at + 1).is_some() => (1, at + 1),
        _ => below_hundred(lexemes, at)?,
    };
    if value == 0 || scale(next) != Some(2) {
        return Some((value, false, next));
    }
    let (value, next) = (value * 100, next + 1);
    if !spaced(lexemes, next - 1) {
        return Some((value, false, next));
    }
    let and = lexemes[next].word() == "and" && spaced(lexemes, next);
    let rest = below_hundred(lexemes, next + usize::from(and)).filter(|(rest, after)| {
        let follows = scale(*after);
        *rest > 0 && follows != Some(2) && !(and && follows.is_some())
    });
    Some(rest.map_or((value, false, next), |(rest, after)| {
        (value + rest, and, after)
    }))
}

fn below_hundred(lexemes: &[Lexeme], at: usize) -> Option<(u64, usize)> {
    let word = lexemes[at].word();
    if let Some(value) = below_twenty(word) {
        return Some((value, at + 1));
    }
    let value = tens(word)?;
    let unit = linked(lexemes, at)
        .then(|| below_twenty(lexemes[at + 1].word()))
        .flatten()
        .filter(|unit| (1..10).contains(unit));
    Some(unit.map_or((value, at + 1), |unit| (value + unit, at + 2)))
}

/// "Point five" after a whole number.
fn spoken_fraction(lexemes: &[Lexeme], whole: &str, at: usize) -> (String, usize) {
    let mut value = format!("{whole}.");
    let mut next = at + 1;
    if spaced(lexemes, at - 1) && lexemes[at].word() == "point" {
        while spaced(lexemes, next - 1) {
            let digit = match lexemes[next].word() {
                "oh" => Some(0),
                word => below_twenty(word).filter(|digit| *digit < 10),
            };
            let Some(digit) = digit else { break };
            value.push_str(&digit.to_string());
            next += 1;
        }
    }
    if next == at + 1 {
        (whole.to_owned(), at)
    } else {
        (value, next)
    }
}

/// Everything that stands together as one number, and what it says.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Phrase {
    pub(super) tokens: Range<usize>,
    /// `None` when the phrase does not fit the grammar.
    pub(super) value: Option<String>,
}

pub(super) fn phrases(tokens: &[Token]) -> Vec<Phrase> {
    let counts = counts(tokens);
    let mut found = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let mut end = at;
        while end < tokens.len()
            && counts[end]
            && (end == at || tokens[end - 1].stop != Stop::Sentence)
        {
            end += 1;
        }
        let loose =
            |token: &&Token| matches!(token.class, Class::And | Class::Unit | Class::Filler);
        let start = at + tokens[at..end].iter().take_while(loose).count();
        let fillers = tokens[start..end].iter().rev();
        let fillers = fillers.take_while(|token| token.is_filler()).count();
        // A symbol beside a hesitation is still beside the number.
        let odd = tokens[at..end].iter().any(|token| token.odd);
        let words = &tokens[start..end - fillers];
        let alone = words.len() == 1 && !words[0].class.is_number() && !odd;
        if !alone && words.iter().any(|token| is_core(&token.class)) {
            found.push(Phrase {
                tokens: start..start + words.len(),
                value: (!odd && fits(words)).then(|| value(words)),
            });
        }
        at = end.max(at + 1);
    }
    found
}

const fn is_core(class: &Class) -> bool {
    class.is_number()
        || matches!(
            class,
            Class::Scale | Class::Dozen | Class::Part | Class::Loose
        )
}

/// Whether each token counts as part of a number. Small words such as "and"
/// and "a" do so only before one.
fn counts(tokens: &[Token]) -> Vec<bool> {
    let mut counts = vec![false; tokens.len()];
    // The next token of this sentence that counts, past any hesitation.
    let mut next: Option<&Class> = None;
    for at in (0..tokens.len()).rev() {
        if tokens[at].stop == Stop::Sentence {
            next = None;
        }
        let class = &tokens[at].class;
        let many = matches!(next, Some(Class::Scale | Class::Dozen | Class::Loose));
        counts[at] = match class {
            Class::Word => false,
            Class::And => next.is_some(),
            // "He turned around and two men waved" is not about two.
            Class::Point | Class::About => {
                tokens[at].stop <= Stop::Space && next.is_some_and(|next| *next != Class::And)
            }
            Class::Oh => next.is_some_and(Class::is_number),
            Class::A => {
                matches!(next, Some(Class::Scale | Class::Dozen | Class::Quantity))
                    || next.is_some_and(Class::is_part)
            }
            Class::Quantity => many || matches!(next, Some(Class::Of)),
            Class::Of => {
                let before = tokens[..at].iter().rfind(|token| !token.is_filler());
                many && before.is_some_and(|t| matches!(t.class, Class::Quantity | Class::Loose))
            }
            _ => true,
        };
        if *class != Class::Filler {
            next = counts[at].then_some(class);
        }
    }
    counts
}

/// The keys, with the commas that part a list.
fn value(tokens: &[Token]) -> String {
    let mut text = String::new();
    for (at, token) in tokens.iter().enumerate() {
        if at > 0 {
            let comma = tokens[at - 1].stop == Stop::Comma && token.class != Class::And;
            text.push_str(if comma { ", " } else { " " });
        }
        text.push_str(match &token.class {
            Class::Figure(written) => written,
            _ => &token.key,
        });
    }
    text
}

/// One item of a phrase.
#[derive(Clone, Copy, Default)]
struct Item {
    /// It ends on a cardinal, so "and a half" would belong to it.
    cardinal: bool,
    fraction: bool,
    edges: Edges,
}

fn fits(tokens: &[Token]) -> bool {
    if tokens.iter().any(Token::is_filler) {
        return false;
    }
    let mut before: Option<(Item, bool)> = None;
    let mut at = 0;
    loop {
        let Some((item, next)) = item(tokens, at) else {
            return false;
        };
        if before.is_some_and(|(before, and)| {
            (and && before.cardinal && item.fraction) || item.edges.continues(before.edges)
        }) {
            return false;
        }
        if next == tokens.len() {
            return true;
        }
        let and = tokens[next].class == Class::And;
        let parted = if and {
            tokens[next - 1].stop <= Stop::Comma && tokens[next].stop <= Stop::Space
        } else {
            tokens[next - 1].stop == Stop::Comma
        };
        if !parted {
            return false;
        }
        before = Some((item, and));
        at = next + usize::from(and);
    }
}

/// The class at `at`, when nothing parts it from the token before.
fn near(tokens: &[Token], at: usize) -> Option<&Class> {
    (tokens.get(at - 1)?.stop <= Stop::Space).then_some(&tokens.get(at)?.class)
}

fn item(tokens: &[Token], at: usize) -> Option<(Item, usize)> {
    let parted = tokens.get(at)?.stop != Stop::Hyphen;
    let start = match (&tokens[at].class, near(tokens, at + 1)) {
        (Class::Sign, Some(Class::Cardinal(_))) | (Class::About, Some(_)) if parted => at + 1,
        (Class::Currency, Some(Class::Figure(_))) if tokens[at].stop == Stop::Joined => at + 1,
        _ => at,
    };
    let (item, next) = core(tokens, start)?;
    let unit = matches!(near(tokens, next), Some(Class::Unit));
    Some((item, next + usize::from(unit)))
}

fn core(tokens: &[Token], at: usize) -> Option<(Item, usize)> {
    use Class::{A, Dozen, Figure, Loose, Of, Ordinal, Part, Quantity, Scale};
    let after = |steps: usize| near(tokens, at + steps);
    let fraction = Item {
        fraction: true,
        ..Item::default()
    };
    // A count that names no exact number. Nothing may follow it in a list.
    let vague = Item {
        cardinal: true,
        edges: Edges {
            room: u64::MAX,
            ..Edges::default()
        },
        ..Item::default()
    };
    Some(match (&tokens.get(at)?.class, after(1)) {
        (Class::Cardinal(card), _) => counted(tokens, at, *card),
        (Ordinal(order), next) => {
            let edges = Edges {
                group: *order,
                ..Edges::default()
            };
            let item = Item {
                edges,
                ..Item::default()
            };
            match next {
                Some(Part) => (item, at + 2),
                Some(Scale | Dozen) => (vague, at + 2),
                Some(Class::Cardinal(card)) if tokens[at].stop == Stop::Space => {
                    let (rest, next) = counted(tokens, at + 1, *card);
                    let edges = Edges {
                        group: *order,
                        ..rest.edges
                    };
                    (Item { edges, ..rest }, next)
                }
                _ => (item, at + 1),
            }
        }
        // "Half a million". The million was read as a cardinal.
        (Part, Some(Class::Cardinal(card))) if card.edges.group == u64::MAX => (vague, at + 2),
        (Part, Some(A)) if after(2) == Some(&Dozen) => (vague, at + 3),
        (Part, _) => (fraction, at + 1),
        (A, Some(next)) if next.is_part() => (fraction, at + 2),
        (A, Some(Dozen)) => (vague, at + 2),
        (A, Some(Quantity)) => return core(tokens, at + 1),
        (Quantity, next) => {
            let from = at + 1 + usize::from(next == Some(&Of));
            let scales = (from..tokens.len())
                .take_while(|&at| near(tokens, at) == Some(&Scale))
                .count();
            let dozen = usize::from(near(tokens, from) == Some(&Dozen));
            if scales + dozen == 0 {
                return None;
            }
            (vague, from + scales + dozen)
        }
        (Loose, Some(Of)) if after(2) == Some(&Loose) => (Item::default(), at + 3),
        (Figure(written), _) if written.contains('/') => (fraction, at + 1),
        (Loose | Figure(_), _) => (Item::default(), at + 1),
        _ => return None,
    })
}

/// A cardinal and what may stand right after it.
fn counted(tokens: &[Token], at: usize, card: Cardinal) -> (Item, usize) {
    let after = |steps: usize| near(tokens, at + steps);
    let item = Item {
        cardinal: true,
        fraction: false,
        edges: card.edges,
    };
    // A number that nothing can continue, so the next word stands apart.
    let whole = card.edges.room == 1 && !card.and;
    let closed = Edges {
        room: 1,
        ..card.edges
    };
    match after(1) {
        Some(next @ (Class::Part | Class::Ordinal(_))) if whole => (
            Item {
                cardinal: false,
                fraction: next.is_part(),
                edges: closed,
            },
            at + 2,
        ),
        Some(Class::Dozen) if whole => {
            let edges = Edges {
                room: u64::MAX,
                ..closed
            };
            (Item { edges, ..item }, at + 2)
        }
        Some(Class::Cardinal(other)) if tokens[at].stop == Stop::Space => {
            let decade = matches!(tokens[at + 1].key.parse::<u64>(), Ok(10..=99));
            let year = matches!(tokens[at].key.as_str(), "19" | "20")
                && decade
                && !card.written
                && !other.written;
            let decimal = card.written && card.decimal && !other.decimal;
            let small =
                !card.written && whole && other.written && tokens[at + 1].stop == Stop::Hyphen;
            if !(year || decimal || small) {
                return (item, at + 1);
            }
            let edges = Edges {
                group: card.edges.group,
                ..other.edges
            };
            (Item { edges, ..item }, at + 2)
        }
        Some(Class::Sign) if tokens[at + 1].key == "plus" => (
            Item {
                edges: closed,
                ..item
            },
            at + 2,
        ),
        Some(Class::And) => {
            let part = match (after(2), after(3)) {
                (Some(Class::A), Some(next)) if next.is_part() => 4,
                (Some(Class::Cardinal(one)), Some(next))
                    if next.is_part() && one.edges.room == 1 && !one.and =>
                {
                    4
                }
                (Some(Class::Figure(written)), _) if written.contains('/') => 3,
                _ => return (item, at + 1),
            };
            let scale = after(part) == Some(&Class::Scale);
            let room = if scale { u64::MAX } else { 1 };
            let edges = Edges { room, ..card.edges };
            (Item { edges, ..item }, at + part + usize::from(scale))
        }
        _ => (item, at + 1),
    }
}
