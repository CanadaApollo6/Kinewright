//! Whether an amount may run on past an edge of a take. The rule is stated at
//! the top of `numbers`.

use super::{
    numbers::Class,
    words::{Stop, Token},
};

/// Words that link two amounts, besides the small words of the grammar. All but
/// "the" also change an amount right after them, as in "over 50".
const LINKS: [&str; 21] = [
    "the", "or", "to", "in", "by", "out", "every", "per", "times", "than", "past", "over", "under",
    "through", "least", "most", "up", "below", "above", "as", "but",
];

/// Units without a plural ending, and words that multiply.
const MEASURES: [&str; 54] = [
    "percent",
    "dollar",
    "euro",
    "pound",
    "cent",
    "buck",
    "degree",
    "second",
    "minute",
    "hour",
    "day",
    "week",
    "month",
    "year",
    "decade",
    "century",
    "inch",
    "inche",
    "foot",
    "feet",
    "yard",
    "mile",
    "meter",
    "metre",
    "millimeter",
    "millimetre",
    "centimeter",
    "centimetre",
    "kilometer",
    "kilometre",
    "ounce",
    "gram",
    "kilogram",
    "kilo",
    "ton",
    "teaspoon",
    "tablespoon",
    "cup",
    "pint",
    "quart",
    "gallon",
    "liter",
    "litre",
    "ft",
    "lb",
    "oz",
    "km",
    "kg",
    "hr",
    "min",
    "frame",
    "twice",
    "double",
    "triple",
];

/// The places before each token, and the end, where a take that starts or ends
/// there may hold only part of an amount.
#[derive(Debug)]
pub(super) struct OpenEdges {
    pub(super) starts: Vec<bool>,
    pub(super) ends: Vec<bool>,
}

/// Whether the linking words change an amount right after them.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Relation {
    /// "And", "a" and "the" do not.
    #[default]
    None,
    Other,
    Of,
}

/// What stands on one side of a place, up to the end of the sentence.
#[derive(Clone, Copy, Default)]
struct Side {
    /// The first word that links nothing.
    word: Option<usize>,
    /// Which links stand before it.
    and: bool,
    /// "And", "but" or a comma stands between.
    parted: bool,
    article: bool,
    relation: Relation,
}

impl Side {
    /// The same side from one token further away.
    fn past(self, tokens: &[Token], at: usize, link: bool) -> Self {
        let Token {
            class, key, stop, ..
        } = &tokens[at];
        let parted = *stop > Stop::Space;
        if !link {
            return Self {
                word: Some(at),
                parted,
                ..Self::default()
            };
        }
        let relation = match class {
            Class::Of => Relation::Of,
            Class::About => Relation::Other,
            Class::Word if key != "the" => Relation::Other,
            _ => Relation::None,
        };
        Self {
            word: self.word,
            and: self.and || *class == Class::And,
            parted: self.parted || parted || *class == Class::And || key == "but",
            article: self.article || *class == Class::A || key == "per",
            relation: self.relation.max(relation),
        }
    }

    fn is_amount(&self, tokens: &[Token]) -> bool {
        self.article || self.word.is_some_and(|at| is_amount(tokens, at))
    }
}

impl OpenEdges {
    pub(super) fn new(tokens: &[Token]) -> Self {
        let small = |token: &Token| {
            use Class::{A, About, And, Filler, Of, Oh, Point};
            matches!(token.class, Filler | And | A | Of | Point | Oh | About)
        };
        let link = |token: &Token| small(token) || LINKS.contains(&token.key.as_str());
        let mut starts = vec![false; tokens.len() + 1];
        let mut ends = starts.clone();
        // From the end, what follows each place. A line that starts with "the"
        // or "in" starts with an ordinary word, so its start passes fewer links.
        let mut after = vec![(Side::default(), Side::default()); tokens.len() + 1];
        for (at, token) in tokens.iter().enumerate().rev() {
            let (start, end) = if token.stop == Stop::Sentence {
                <(Side, Side)>::default()
            } else {
                after[at + 1]
            };
            after[at] = (
                start.past(tokens, at, small(token)),
                end.past(tokens, at, link(token)),
            );
        }
        let mut before = Side::default();
        for (at, token) in tokens.iter().enumerate() {
            before = if token.stop == Stop::Sentence {
                Side::default()
            } else {
                before.past(tokens, at, link(token))
            };
            let (start, end) = &after[at + 1];
            // "Nine | out of ten" runs straight on, so "out" is still a link.
            let straight = before.word.is_some()
                && !before.parted
                && tokens.get(at + 1).is_some_and(|next| next.key != "the");
            let start = if straight { end } else { start };
            starts[at + 1] =
                runs_across(tokens, &before, start) || changes(tokens, at + 1, &before, start);
            let more = end.word.is_some_and(|at| {
                !end.and && matches!(tokens[at].key.as_str(), "more" | "less" | "fewer")
            });
            ends[at + 1] = runs_across(tokens, &before, end) || (more && before.is_amount(tokens));
        }
        Self { starts, ends }
    }
}

/// Both sides belong to an amount, or "and a half" follows anything.
fn runs_across(tokens: &[Token], before: &Side, after: &Side) -> bool {
    let half = after.word.is_some_and(|at| {
        tokens[at].class == Class::Part && tokens.get(at + 1).is_none_or(|t| t.class != Class::Of)
    });
    (before.is_amount(tokens) && after.is_amount(tokens))
        || (half
            && before.word.is_some()
            && (before.and || after.and)
            && (before.article || after.article))
}

/// What stands before a take changes the amount it starts with, as in "over
/// 50", or makes it a share, as in "two of the players" and "half the crowd".
/// "Thousands of people" is no share: those people are all there are.
fn changes(tokens: &[Token], start: usize, before: &Side, after: &Side) -> bool {
    let amount = after.word.is_some_and(|at| is_amount(tokens, at));
    let the = tokens.get(start).is_some_and(|token| token.key == "the");
    let share = before.word.is_some_and(|at| {
        let class = &tokens[at].class;
        let counts = class.is_number() || *class == Class::Part || the;
        let of = before.relation == Relation::Of && !before.and && counts && is_amount(tokens, at);
        let last = &tokens[start - 1];
        let of_all = match last.key.as_str() {
            "half" | "twice" | "double" | "triple" => !is_named(tokens, start - 1),
            "times" => is_amount(tokens, at),
            _ => false,
        };
        of || (the && of_all && last.stop == Stop::Space)
    });
    (amount && before.relation > Relation::None) || share
}

fn is_amount(tokens: &[Token], at: usize) -> bool {
    match &tokens[at].class {
        Class::Word | Class::Unit => is_measure(&tokens[at].key) && !is_named(tokens, at),
        _ => true,
    }
}

/// "That day" and "the second half" name something and count nothing.
fn is_named(tokens: &[Token], at: usize) -> bool {
    at.checked_sub(1).is_some_and(|before| {
        matches!(tokens[before].class, Class::Ordinal(_))
            || matches!(
                tokens[before].key.as_str(),
                "the" | "this" | "that" | "last" | "next" | "every" | "each" | "all"
            )
    })
}

fn is_measure(word: &str) -> bool {
    let one = word.strip_suffix('s').unwrap_or(word);
    MEASURES.contains(&one)
}
