//! Invented recording sessions. The generator says one sentence after another
//! and keeps which sentence every word belongs to, so it knows whether a take
//! leaves out part of one. It never asks the search about that.

use std::{collections::BTreeSet, sync::LazyLock};

use super::{
    numbers::{self, Random},
    random::spell,
    *,
};

/// Common words. The generator adds invented ones and numbers.
const COMMON: &str = "the a an of and or but to in on at by for from with without not no never \
    none all every each some any most many much more less few half twice double third quarter \
    dozen couple pair part rest over under up down out off about around nearly almost only just \
    even still also than then so if when while because though until after before since again \
    except besides plus minus times per he she it we they you who which that this these those \
    is was were be been has had have do did does can could will would should may might must \
    says said think thought know knew want wanted need needed left won lost ran ate took gave \
    came went made got saw heard told asked crowd player players friend friends people price \
    coffee cup cups lap loaf apple apples hour hours minute minutes second seconds year years \
    degree degrees dollar dollars cent cents percent mile miles foot feet inch inches game games \
    team early late longer below above high low big small first last next other same new old \
    hardly barely maybe perhaps nobody nothing nowhere neither nor unless instead sat sun sec";
const NUMBERS: [&str; 16] = [
    "5", "50", "1,012", "$5", "$1.5", "18%", "1/2", "24-17", "6:30", "4K", "21st", "-3", "2024",
    "#1", "4.5", "90s",
];
const SOFT: [&str; 8] = ["", "", "", ",", ";", ":", " \u{2014}", "-"];
/// Short forms whose full stop does not end the sentence before a capital.
const SHORT: [&str; 14] = [
    "Dr.", "Mt.", "J.", "p.m.", "U.S.", "Prof.", "Adm.", "Sgt.", "Ph.D.", "Sec.", "Lt.", "St.",
    "Gov't.", "Sun.",
];
const JOINED: [&str; 8] = [
    "",
    "",
    "",
    "Ex-",
    "Non-",
    "Half\u{2014}",
    "Pre\u{2013}",
    "Prof./",
];
const TRAILS: [&str; 6] = ["...", "\u{2026}", " . . .", "..", "?..", ". ."];
const CLOSED: [(&str, &str); 7] = [
    ("\"", "\""),
    ("'", "'"),
    ("\u{201c}", "\u{201d}"),
    ("\u{2018}", "\u{2019}"),
    ("(", ")"),
    ("[", "]"),
    ("\u{ab}", "\u{bb}"),
];

fn word(random: &mut Random, common: &[&str]) -> String {
    match random.below(8) {
        0..=3 => random.pick(common).to_owned(),
        4 => random.pick(&NUMBERS).to_owned(),
        5 => {
            let value = u64::try_from(random.below(130)).unwrap();
            spell(value, false).split(' ').next().unwrap().to_owned()
        }
        _ => (0..2 + random.below(3))
            .flat_map(|_| [random.pick(b"bdfgklmnprstvz"), random.pick(b"aeiou")])
            .map(char::from)
            .collect(),
    }
}

fn phrase(random: &mut Random, common: &[&str], length: usize) -> Vec<String> {
    (0..length).map(|_| word(random, common)).collect()
}

fn capital(text: &str) -> String {
    let at = text.find(char::is_alphanumeric).unwrap_or(0);
    let mut rest = text[at..].chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    text[..at].chars().chain(first).chain(rest).collect()
}

fn is_filler(text: &str) -> bool {
    let bare = text.trim_matches(|c: char| !c.is_alphanumeric());
    matches!(bare.to_lowercase().as_str(), "um" | "uh")
}

/// How the recognizer writes. The first two are ordinary recordings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    /// Every sentence has its mark and capital, and nothing odd stands inside.
    Written,
    /// Small letters without any marks.
    Bare,
    /// Marks, quotations, brackets and short forms anywhere.
    Odd,
    OddTitles,
    OddCapitals,
}

const STYLES: [Style; 6] = [
    Style::Written,
    Style::Bare,
    Style::Odd,
    Style::Odd,
    Style::OddTitles,
    Style::OddCapitals,
];

/// One recognized word and the sentence it belongs to.
#[derive(Clone, Debug)]
struct Heard {
    text: String,
    sentence: usize,
}

/// A script line said here, and what is known about the sentence.
#[derive(Clone, Debug)]
struct Said {
    line: usize,
    words: Range<usize>,
    /// Nothing about this sentence is in doubt, so the take must be clean.
    plain: bool,
}

struct Speech<'a> {
    random: &'a mut Random,
    common: &'a [&'a str],
    lines: &'a [Vec<String>],
    style: Style,
    words: Vec<Heard>,
    said: Vec<Said>,
    sentence: usize,
    /// The next word starts a sentence or stands where a capital can.
    raise: bool,
}

impl Speech<'_> {
    fn odd(&self) -> bool {
        !matches!(self.style, Style::Written | Style::Bare)
    }

    fn push(&mut self, text: &str) {
        let text = match self.style {
            Style::Bare => text.to_lowercase(),
            Style::OddCapitals => text.to_uppercase(),
            Style::OddTitles => capital(text),
            _ if self.raise => capital(text),
            _ => text.to_owned(),
        };
        self.raise = false;
        self.words.push(Heard {
            text,
            sentence: self.sentence,
        });
    }

    /// Now and then up to three hesitations between two phrases.
    fn hesitate(&mut self) {
        if self.random.one_in(5) {
            for _ in 0..=self.random.below(3) {
                let filler = self.random.pick(&["um", "uh"]);
                self.push(filler);
            }
        }
    }

    fn say(&mut self, words: &[String]) {
        self.hesitate();
        for word in words {
            self.push(word);
        }
    }

    fn line(&mut self, line: usize) {
        self.hesitate();
        let start = self.words.len();
        for word in &self.lines[line] {
            self.push(word);
        }
        self.said.push(Said {
            line,
            words: start..self.words.len(),
            plain: false,
        });
    }

    /// A mark after the last word. One with a space is a word of its own, as in
    /// ". . .", or joins the last word.
    fn mark(&mut self, mark: &str) {
        if self.style == Style::Bare || mark.is_empty() {
            return;
        }
        let mut parts = mark.split(' ');
        let last = &mut self.words.last_mut().unwrap().text;
        last.push_str(parts.next().unwrap());
        for part in parts {
            self.words.push(Heard {
                text: part.to_owned(),
                sentence: self.sentence,
            });
        }
    }

    fn soften(&mut self) {
        let soft = self.random.pick(&SOFT);
        self.mark(soft);
    }

    /// The end of a sentence.
    fn end(&mut self) {
        let mark = self.random.pick(&[".", ".", ".", ".", "!", "?"]);
        self.mark(mark);
        self.raise = true;
    }

    /// Words that belong to a line: any, or part of that line or of a line
    /// beside it. It is never a whole line, nor the rest of an earlier part.
    fn attached(&mut self, line: usize, before: bool) -> Vec<String> {
        let near = if self.random.one_in(2) {
            line
        } else if before {
            line.saturating_sub(1)
        } else {
            (line + 1).min(self.lines.len() - 1)
        };
        let near = &self.lines[near];
        let half = (near.len() - 1) / 2;
        let mut words = if half == 0 || self.random.one_in(2) {
            let length = 1 + self.random.below(5);
            phrase(self.random, self.common, length)
        } else {
            let length = 1 + self.random.below(half);
            if before == self.random.one_in(4) {
                near[..length].to_vec()
            } else {
                near[near.len() - length..].to_vec()
            }
        };
        if self.lines.contains(&words) {
            words.push("besides".to_owned());
        }
        words
    }

    /// Script lines one after another, as many sentences as lines.
    fn run(&mut self, first: usize, last: usize) {
        let from = self.said.len();
        let start = self.words.len();
        for line in first..=last {
            self.line(line);
            if line < last {
                if self.style == Style::Written || self.random.one_in(2) {
                    self.end();
                } else {
                    self.soften();
                }
                self.sentence += 1;
            }
        }
        self.end();
        // A run without marks is plain only when it is the whole recording,
        // which `record` decides.
        let plain = self.style == Style::Written
            && (self.words[start..].iter()).all(|word| is_ordinary(&word.text));
        for said in &mut self.said[from..] {
            said.plain = plain;
        }
    }

    /// The same lines, and words of the first or last sentence outside them.
    fn cut_run(&mut self, first: usize, last: usize) {
        let sides = self.random.below(3);
        if sides != 1 {
            let words = self.attached(first, true);
            self.say(&words);
            self.join();
        }
        for line in first..=last {
            self.line(line);
            if line < last {
                self.soften();
            }
        }
        if sides != 0 {
            self.join();
            let words = self.attached(last, false);
            self.say(&words);
        }
        self.end();
    }

    /// What stands between two parts of one sentence.
    fn join(&mut self) {
        if !self.odd() {
            return self.soften();
        }
        match self.random.below(4) {
            0 => {
                let mark = self.random.pick(&TRAILS);
                self.mark(mark);
                self.raise = self.random.one_in(2);
            }
            1 => {
                let (joined, short) = (self.random.pick(&JOINED), self.random.pick(&SHORT));
                self.push(&format!("{joined}{short}"));
                self.raise = true;
            }
            2 => {
                // A mark that does not end the sentence, and one that shows it.
                let mark = self.random.pick(&["!", "?", "."]);
                let soft = self
                    .random
                    .pick(&[",", ";", ":", " \u{2014}", " -", "\u{2014}"]);
                self.mark(&format!("{mark}{soft}"));
                self.raise = self.random.one_in(2);
            }
            _ => self.soften(),
        }
    }

    /// A quotation or bracket with its own mark, inside a longer sentence. The
    /// line stands in it or beside it.
    fn quoted(&mut self, line: usize) {
        let (open, close) = self.random.pick(&CLOSED);
        let aside = self.random.one_in(2);
        if aside || self.random.one_in(2) {
            let words = self.attached(line, true);
            self.say(&words);
            let soft = self.random.pick(&["", "", ","]);
            self.mark(soft);
        }
        let start = self.words.len();
        if aside && self.random.one_in(2) {
            let words = phrase(self.random, self.common, 3);
            self.say(&words);
        } else {
            self.line(line);
        }
        if self.style != Style::Bare {
            let first = &mut self.words[start].text;
            *first = format!("{open}{first}");
        }
        let mark = self.random.pick(&["!", "?", ".", "?!"]);
        let soft = self.random.pick(&["", "", ",", ";", " \u{2014}"]);
        self.mark(&format!("{mark}{close}{soft}"));
        self.raise = self.random.one_in(2);
        if aside {
            self.line(line);
        } else {
            let words = self.attached(line, false);
            self.say(&words);
        }
        self.end();
    }
}

/// A word after which a full stop, and before which a capital, leaves no doubt.
fn is_ordinary(text: &str) -> bool {
    let text = text.trim_end_matches(['.', '!', '?']);
    text.len() > 1
        && !is_numeric(text)
        && !matches!(text.to_lowercase().as_str(), "sec" | "sat" | "sun")
}

/// Every word that a number below 130 is written with.
static SPELLED: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let all = (0..130).map(|n| spell(n, false));
    all.flat_map(|text| {
        text.split([' ', '-'])
            .map(str::to_owned)
            .collect::<Vec<_>>()
    })
    .collect()
});

/// Words that can be part of a number phrase, or of one written word with the
/// word beside them. A take that ends inside a number has an uncertain number.
fn is_numeric(word: &str) -> bool {
    const SMALL: [&str; 26] = [
        "a", "an", "and", "of", "about", "around", "nearly", "almost", "minus", "plus", "per",
        "cent", "percent", "dollar", "dollars", "half", "third", "quarter", "dozen", "couple",
        "few", "first", "second", "point", "not", "no",
    ];
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    word.contains(char::is_numeric)
        || SMALL.contains(&word.as_str())
        || SPELLED.iter().any(|part| word.starts_with(part))
}

fn script(random: &mut Random, common: &[&str]) -> Vec<Vec<String>> {
    let mut lines: Vec<Vec<String>> = Vec::new();
    for _ in 0..3 + random.below(3) {
        let length = 1 + random.below(7);
        let line = match lines.last() {
            Some(last) if random.one_in(6) => last.clone(),
            _ => phrase(random, common, length),
        };
        lines.push(line);
    }
    lines
}

fn record(
    random: &mut Random,
    common: &[&str],
    lines: &[Vec<String>],
) -> (Style, Vec<Heard>, Vec<Said>) {
    let style = random.pick(&STYLES);
    let units = 1 + random.below(3);
    let mut speech = Speech {
        random,
        common,
        lines,
        style,
        words: Vec::new(),
        said: Vec::new(),
        sentence: 0,
        raise: true,
    };
    let mut runs = 0;
    for _ in 0..units {
        let first = speech.random.below(lines.len());
        let last = first + speech.random.below(lines.len() - first);
        match speech.random.below(6) {
            0 => {
                let length = 1 + speech.random.below(6);
                let words = phrase(speech.random, common, length);
                speech.say(&words);
                speech.end();
            }
            1 | 2 => {
                speech.run(first, last);
                runs += 1;
            }
            3 if speech.odd() => speech.quoted(first),
            _ => speech.cut_run(first, last),
        }
        speech.sentence += 1;
    }
    let (words, mut said) = (speech.words, speech.said);
    // The search must see a run that is the whole recording, marks or not.
    if style == Style::Bare && units == 1 && runs == 1 {
        let long = said.len() == 1 || said.iter().all(|said| said.words.len() >= 3);
        let plain = long && words.iter().all(|word| is_ordinary(&word.text));
        for said in &mut said {
            said.plain = plain;
        }
    }
    (style, words, said)
}

/// Whether some sentence is only partly inside these words. Hesitations and
/// marks on their own are no part of it.
fn leaves_out(heard: &[Heard], take: &Range<usize>) -> bool {
    let touched = heard[take.start].sentence..=heard[take.end - 1].sentence;
    heard.iter().enumerate().any(|(at, word)| {
        touched.contains(&word.sentence)
            && !take.contains(&at)
            && !is_filler(&word.text)
            && word.text.contains(char::is_alphanumeric)
    })
}

#[derive(Debug, Default)]
struct Counts {
    recordings: usize,
    takes: usize,
    clean: usize,
    /// Takes called clean that leave out part of a sentence.
    wrong: Vec<String>,
    /// Takes that are surely whole and not clean, or missing.
    missed: Vec<String>,
    /// Lines that a part of the script answers in another way.
    differ: Vec<String>,
    /// Whole takes with certain numbers, and how many of them are not clean, in
    /// ordinary recordings: with marks, without them, and without them when the
    /// speaker reads some lines once and says nothing else.
    whole: [(usize, usize); 3],
}

fn check(random: &mut Random, common: &[&str], counts: &mut Counts) {
    let lines = script(random, common);
    let (style, words, said) = record(random, common, &lines);
    let text: Vec<_> = lines.iter().map(|line| line.join(" ") + "!").collect();
    let read = plain(&text.join("\n"));
    assert_eq!(read.lines.len(), lines.len(), "{text:?}");
    // Long and short pauses anywhere. None of them may matter.
    let heard: Vec<_> = (words.iter())
        .flat_map(|word| [["", "", "<9>", "<900>"][random.below(4)], &word.text])
        .collect();
    let transcripts = [transcript(1, &heard.join(" "))];
    let search = |wanted, limits| {
        TakeSearch::of_lines(&read, wanted, recordings(&transcripts), limits).unwrap()
    };
    let all = search(0..lines.len(), SearchLimits::default());
    counts.recordings += 1;
    let texts: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    let show = |line: usize, words: &Range<usize>| {
        format!(
            "{style:?} {text:?} line {line} {words:?} in {:?}",
            texts.join(" ")
        )
    };
    for (line, found) in all.lines().iter().enumerate() {
        for take in &found.takes {
            counts.takes += 1;
            counts.clean += usize::from(take.is_clean());
            if take.is_clean() && leaves_out(&words, &take.words) {
                counts.wrong.push(show(line, &take.words));
            }
            let facts = all.facts(line, take);
            let left_out = [facts.left_out_before, facts.left_out_after];
            let named = left_out.each_ref().map(Option::is_some);
            assert_eq!(named, [take.cut_before, take.cut_after]);
        }
    }
    let spoken = words.iter().filter(|word| !is_filler(&word.text)).count();
    let only_lines = spoken == said.iter().map(|s| lines[s.line].len()).sum::<usize>()
        && said.windows(2).all(|pair| pair[0].line + 1 == pair[1].line);
    for Said {
        line,
        words: place,
        plain,
    } in &said
    {
        let mut takes = all.lines()[*line].takes.iter();
        let take = takes.find(|take| take.words == *place);
        let clean = take.is_some_and(Take::is_clean);
        // The words around it leave no doubt either. "-3" may be a dash and a 3.
        let next = texts.get(place.end).and_then(|text| text.chars().next());
        let last = place.start.checked_sub(1);
        let sure = last.is_none_or(|at| is_ordinary(texts[at]))
            && next.is_none_or(|c| c.is_alphanumeric() || c == '$');
        if *plain && sure && !clean {
            counts.missed.push(show(*line, place));
        }
        let certain = take.is_some_and(|take| !take.uncertain_number);
        if certain && !leaves_out(&words, place) {
            let kinds = [
                style == Style::Written,
                style == Style::Bare,
                style == Style::Bare && only_lines,
            ];
            for (count, _) in (counts.whole.iter_mut().zip(kinds)).filter(|(_, kind)| *kind) {
                count.0 += 1;
                count.1 += usize::from(!clean);
            }
        }
    }
    // Some of the lines, with and without a limit that is soon reached.
    let first = random.below(lines.len());
    let wanted = first..first + 1 + random.below(lines.len() - first);
    let comparisons = random.below(80) as u64;
    for comparisons in [SearchLimits::default().comparisons, comparisons] {
        let limits = SearchLimits {
            comparisons,
            ..SearchLimits::default()
        };
        let part = search(wanted.clone(), limits);
        for line in wanted.clone() {
            let part = &part.lines()[line];
            if part.complete && *part != all.lines()[line] {
                let what = show(line, &wanted);
                counts
                    .differ
                    .push(format!("{comparisons} comparisons: {what}"));
            }
        }
    }
}

/// `KINEWRIGHT_NUMBER_ROUNDS` and `KINEWRIGHT_NUMBER_SEED` apply here too.
#[test]
fn a_clean_take_never_leaves_out_part_of_its_sentence() {
    let common: Vec<_> = COMMON.split_whitespace().collect();
    let (rounds, mut random) = numbers::settings();
    let mut counts = Counts::default();
    for _ in 0..rounds * 1_000 {
        check(&mut random, &common, &mut counts);
    }
    let Counts {
        recordings,
        takes,
        clean,
        wrong,
        missed,
        differ,
        whole: [written, bare, read],
    } = &counts;
    println!(
        "{recordings} recordings, {takes} takes, {clean} clean, {} wrong; {} surely whole and \
         missed; {} other answers for part of the script; whole and not clean: {} of {} with \
         marks, {} of {} without, {} of {} when lines are only read",
        wrong.len(),
        missed.len(),
        differ.len(),
        written.1,
        written.0,
        bare.1,
        bare.0,
        read.1,
        read.0
    );
    for (what, found) in [("wrong", wrong), ("missed", missed), ("other", differ)] {
        for found in &found[..found.len().min(8)] {
            println!("{what}: {found}");
        }
    }
    assert!(wrong.is_empty() && missed.is_empty() && differ.is_empty());
    assert!(*clean > 0 && written.0 > 0 && bare.0 > 0);
}
