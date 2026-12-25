//! Lines cut out of longer sentences. A cut can leave out the word that
//! changes an amount: "half" before "a second", or "and 50 cents" after
//! "a dollar". Such a take is never a clean one. A line of ordinary words is,
//! whatever numbers its neighbours hold.

use super::{numbers::Random, *};

/// How many clean takes `line` has in `sentence`.
fn clean(line: &str, sentence: &str) -> usize {
    let script = plain(line);
    assert_eq!(script.lines.len(), 1, "{line}");
    let transcripts = [transcript(1, sentence)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    certain(&search.lines()[0]).len()
}

/// Every line must be in its sentence, and never as a clean take.
fn assert_uncertain(pairs: &[(&str, &str)]) {
    let wrong: Vec<_> = pairs
        .iter()
        .filter(|(line, sentence)| clean(line, sentence) > 0)
        .collect();
    assert!(wrong.is_empty(), "offered as takes: {wrong:#?}");
    for (line, sentence) in pairs {
        let script = plain(line);
        let transcripts = [transcript(1, sentence)];
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        assert!(!search.lines()[0].takes.is_empty(), "{line} / {sentence}");
    }
}

#[test]
fn a_share_of_an_amount_is_not_the_amount() {
    assert_uncertain(&[
        (
            "$1 million is enough.",
            "A quarter of a million dollars is enough.",
        ),
        ("A dozen eggs are left.", "Half of a dozen eggs are left."),
        (
            "A dozen eggs are left.",
            "Half of um a dozen eggs are left.",
        ),
        (
            "$1 million is enough.",
            "Most of a million dollars is enough.",
        ),
        ("50 cents is enough.", "Half of the 50 cents is enough."),
        ("The 50 cents is enough.", "Half of the 50 cents is enough."),
        ("An apple is enough.", "Half of an apple is enough."),
        ("Ten people agree.", "Nine out of ten people agree."),
        ("Ten people agree.", "One in every ten people agree."),
        ("In every ten people.", "One in every ten people."),
        ("Out of the 50 cents.", "Half out of the 50 cents."),
        (
            "It takes a quarter.",
            "It takes a quarter of a million dollars.",
        ),
    ]);
}

#[test]
fn half_a_second_is_not_a_second() {
    assert_uncertain(&[
        ("A second later.", "Half a second later."),
        ("A second later.", "Half um a second later."),
        ("Second later.", "Half a second later."),
        ("A dollar more.", "Half a dollar more."),
        ("A percent higher.", "Half a percent higher."),
        ("A mile away.", "Half a mile away."),
        ("A mile away.", "About a mile away."),
        ("An hour later.", "Half an hour later."),
        ("An apple is enough.", "Half an apple is enough."),
        ("Seconds later.", "Twenty seconds later."),
        ("50 cents is enough.", "Twice 50 cents is enough."),
        ("We waited half.", "We waited half a second."),
        ("It costs two dollars.", "It costs two dollars a head."),
        ("It costs 50.", "It costs 50 cents."),
    ]);
}

#[test]
fn part_of_a_sum_is_not_the_sum() {
    assert_uncertain(&[
        ("50 cents.", "It cost a dollar and 50 cents."),
        ("50 cents.", "It cost a dollar 50 cents."),
        ("50 cents.", "It cost a dollar, and um 50 cents."),
        ("And 50 cents.", "It cost a dollar and 50 cents."),
        ("It cost a dollar.", "It cost a dollar and 50 cents."),
        ("It cost a dollar.", "It cost a dollar and about 50 cents."),
        ("30 minutes.", "It took two hours and 30 minutes."),
        ("30 minutes.", "It took an hour 30 minutes."),
        ("It took two hours.", "It took two hours and 30 minutes."),
        ("It took an hour.", "It took an hour and a half."),
        ("We ran a mile.", "We ran a mile and a quarter."),
        ("We won by a point.", "We won by a point and a half."),
        ("We ate two apples.", "We ate two apples and a half."),
        ("A half is enough.", "A loaf and a half is enough."),
        ("A dime is enough.", "A dollar and a dime is enough."),
        ("5 inches tall.", "She is 3 feet 5 inches tall."),
    ]);
}

#[test]
fn a_bound_before_a_number_is_part_of_it() {
    assert_uncertain(&[
        ("50 people came.", "More than 50 people came."),
        ("50 people came.", "At least 50 people came."),
        ("50 people came.", "Over 50 people came."),
        ("50 people came.", "Up to 50 people came."),
        ("50 people came.", "20 to 50 people came."),
        ("50 people came.", "20 or 50 people came."),
        ("50 people came.", "All but 50 people came."),
        ("50 people came.", "As many as 50 people came."),
        ("We saw 20.", "We saw 20 to 50 people."),
        ("It costs a dollar.", "It costs a dollar more."),
        ("It costs a dollar.", "It costs a dollar or less."),
    ]);
}

#[test]
fn the_players_left_is_not_two_of_the_players_left() {
    assert_uncertain(&[
        ("The players left.", "Two of the players left."),
        ("My friends called.", "One of my friends called."),
        ("The crowd left.", "Half of the crowd left."),
        ("The crowd left.", "Half the crowd left."),
        ("People agree.", "Ten percent of people agree."),
        ("The price is too much.", "Twice the price is too much."),
        (
            "The price is too much.",
            "Five times the price is too much.",
        ),
        ("The players left.", "A couple of the players left."),
        ("The coffee is gone.", "Two cups of the coffee is gone."),
    ]);
}

#[test]
fn a_comma_before_a_written_fraction_starts_a_new_item() {
    for (written, heard) in [
        ("Add 2 and 1/2 cups.", "Add 2, and 1/2 cups."),
        ("Add two and 1/2 cups.", "Add two, and 1/2 cups."),
        ("Add 2 and 1/2 cups.", "Add 2, 1/2 cups."),
        ("Add 2 and a half cups.", "Add 2, and a half cups."),
    ] {
        assert!(!matches(written, heard), "{written:?} and {heard:?}");
        assert!(!matches(heard, written), "{heard:?} and {written:?}");
    }
    assert!(matches("Add 2 and 1/2 cups.", "Add two and 1/2 cups."));
}

#[test]
fn hundreds_above_nine_stand_alone() {
    assert!(matches("Rows 2,500.", "Rows twenty-five hundred."));
    for (written, heard) in [
        ("Rows 1,002,500.", "Rows one million twenty-five hundred."),
        ("Rows 2,500,000.", "Rows twenty-five hundred thousand."),
    ] {
        assert!(!matches(written, heard), "{written:?} and {heard:?}");
        assert!(!matches(heard, heard), "{heard:?}");
    }
}

/// Lines that begin and end with ordinary words, and the longer sentence, with
/// numbers in it, that each was cut from.
const ORDINARY: [(&str, &str); 40] = [
    (
        "The crowd went wild.",
        "We won ten and the crowd went wild.",
    ),
    (
        "And the crowd went wild.",
        "We won ten and the crowd went wild.",
    ),
    ("The crowd went wild.", "In 2019 the crowd went wild."),
    ("The crowd went wild.", "At the half the crowd went wild."),
    (
        "The crowd went wild.",
        "In the fourth quarter the crowd went wild.",
    ),
    (
        "The crowd went wild.",
        "It took two hours and the crowd went wild.",
    ),
    (
        "The crowd went wild.",
        "It cost a dollar and the crowd went wild.",
    ),
    (
        "The crowd went wild.",
        "The crowd went wild and ten players cried.",
    ),
    ("The crowd went wild.", "The crowd went wild 5 times."),
    ("More people came.", "We won ten and more people came."),
    (
        "The crowd went wild.",
        "At times the crowd went wild and 5 people left.",
    ),
    ("Nobody minded.", "He threw 3 picks but nobody minded."),
    (
        "Nobody minded.",
        "Nobody minded, and 20 minutes later we left.",
    ),
    ("The team flew home.", "After 17 games the team flew home."),
    ("The team flew home.", "The team flew home with 2 trophies."),
    ("We lost our coach.", "We won three and we lost our coach."),
    (
        "We lost our coach.",
        "We lost our coach and half a million dollars.",
    ),
    ("In 2019 we lost.", "We won ten and in 2019 we lost."),
    ("In 2019 we lost.", "We won ten, in 2019 we lost."),
    ("In 2019 we lost.", "We won ten but in 2019 we lost."),
    (
        "The first two drives stalled.",
        "We won 24-17 but the first two drives stalled.",
    ),
    (
        "The first two drives stalled.",
        "We won ten and the first two drives stalled.",
    ),
    (
        "He ran two yards back.",
        "He caught 5 and he ran two yards back.",
    ),
    ("My friends called.", "At 6:30 my friends called."),
    (
        "My friends called.",
        "My friends called and 5 of them came.",
    ),
    (
        "It rained that day.",
        "It rained that day and 5 people came.",
    ),
    (
        "It rained all year.",
        "It rained all year and 5 farms closed.",
    ),
    ("He turned around.", "He turned around and two men waved."),
    ("The game is over.", "The game is over and 50 people left."),
    (
        "That is my number.",
        "That is my number and 5 others are his.",
    ),
    (
        "The lights came on.",
        "Then 60 seconds went by and the lights came on.",
    ),
    (
        "This is why it works.",
        "I tried 12 of them and this is why it works.",
    ),
    (
        "You should not skip it.",
        "It is a two-minute read and you should not skip it.",
    ),
    ("Players were ready.", "By nine players were ready."),
    (
        "Thank you for watching.",
        "That was number one, thank you for watching.",
    ),
    (
        "Buy a good microphone.",
        "Number one, buy a good microphone.",
    ),
    ("Then we stopped.", "We drove 300 miles, then we stopped."),
    ("People watched.", "Thousands of people watched."),
    ("Coffee is ready.", "A cup of coffee is ready."),
    ("She smiled at us.", "She smiled at us for a second."),
];

#[test]
fn an_ordinary_line_beside_a_number_stays_clean() {
    let unclear: Vec<_> = ORDINARY
        .iter()
        .filter(|(line, sentence)| clean(line, sentence) != 1)
        .collect();
    println!(
        "{} of {} are clean",
        ORDINARY.len() - unclear.len(),
        ORDINARY.len()
    );
    assert!(unclear.is_empty(), "{unclear:#?}");
}

/// What a take does with one amount of the sentence it is cut from.
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// The values of the amounts it holds, each one whole.
    Whole(Vec<String>),
    /// It holds a part of one: the value of that part, when it has one.
    Part(Option<String>),
}

impl Held {
    fn and(self, next: Self) -> Self {
        match (self, next) {
            (Self::Whole(mut values), Self::Whole(more)) => {
                values.extend(more);
                Self::Whole(values)
            }
            _ => Self::Part(None),
        }
    }
}

/// One word of a sentence. `amount` names the amount and the half of it that
/// the word says. "Of", "and" and the apple in "half an apple" say nothing.
#[derive(Clone, Debug)]
struct Word {
    text: String,
    amount: Option<(usize, usize)>,
}

/// An amount of one or two halves, as in "half" and "a second".
#[derive(Clone, Debug)]
struct Amount {
    value: String,
    halves: Vec<&'static str>,
}

#[derive(Default, Debug)]
struct Sentence {
    words: Vec<Word>,
    amounts: Vec<Amount>,
    /// The words of the clauses without a number.
    clauses: Vec<Range<usize>>,
}

/// A value and its words. A word after `~` says nothing about the amount.
type Spoken = (&'static str, &'static str);

const SHARES: [Spoken; 12] = [
    ("1/2", "half"),
    ("1/2", "a half"),
    ("1/4", "a quarter"),
    ("2/3", "two thirds"),
    ("2", "two"),
    ("2", "2"),
    ("9", "nine"),
    ("10", "ten"),
    ("20%", "20%"),
    ("20%", "twenty percent"),
    ("100", "a hundred"),
    ("12", "a dozen"),
];
const FIRSTS: [Spoken; 9] = [
    ("1 dollar", "a dollar"),
    ("5 dollar", "five dollars"),
    ("5 dollar", "$5"),
    ("1 hour", "an hour"),
    ("1 hour", "one hour"),
    ("2 hour", "two hours"),
    ("3 foot", "3 feet"),
    ("1 second", "a second"),
    ("2 cup", "two cups"),
];
const SECONDS: [Spoken; 17] = [
    ("1000000 dollar", "a million dollars"),
    ("1000000 dollar", "$1 million"),
    ("1000000", "a million"),
    ("12", "a dozen"),
    ("1/2", "a half"),
    ("1/2", "1/2"),
    ("1/4", "a quarter"),
    ("3", "three"),
    ("1 second", "a second"),
    ("1 dollar", "a dollar"),
    ("1 percent", "a percent"),
    ("1 hour", "an hour"),
    ("1 cup", "a cup"),
    ("50 cent", "50 cents"),
    ("30 minute", "30 minutes"),
    ("5 inch", "five inches"),
    ("1 apple", "an ~apple"),
];
const LINKS: [&str; 16] = [
    "", "", "of", "of", "of the", "um", "of um", "and", "and", "and um", ",", ", and", "or", "to",
    "out of", "in every",
];
const CLAUSES: [&str; 7] = [
    "the crowd went wild",
    "nobody minded",
    "in the end we lost",
    "my friends called",
    "the band played on",
    "this is why it works",
    "he turned around",
];
const JOINS: [&str; 4] = ["and", ", and", "but", ","];
const BEFORE: [&str; 5] = ["it took", "we saw", "they say", "so", ""];
const AFTER: [&str; 6] = ["later", "is enough", "are left", "more", "went by", ""];

impl Sentence {
    /// Add words. A comma belongs to the word before it.
    fn say(&mut self, text: &str, amount: Option<(usize, usize)>) {
        for word in text.split(' ').filter(|word| !word.is_empty()) {
            if word == "," {
                if let Some(last) = self.words.last_mut() {
                    last.text.push(',');
                }
                continue;
            }
            self.words.push(Word {
                text: word.trim_start_matches('~').to_owned(),
                amount: amount.filter(|_| !word.starts_with('~')),
            });
        }
    }

    fn clause(&mut self, random: &mut Random) {
        let start = self.words.len();
        self.say(random.pick(&CLAUSES), None);
        self.clauses.push(start..self.words.len());
    }

    fn amount(&mut self, random: &mut Random) {
        let number = self.amounts.len();
        let counted = random.one_in(2);
        let first = if counted {
            random.pick(&SHARES)
        } else {
            random.pick(&FIRSTS)
        };
        if random.one_in(4) {
            let only = if random.one_in(2) {
                first
            } else {
                random.pick(&SECONDS[..16])
            };
            self.say(only.1, Some((number, 0)));
            self.amounts.push(Amount {
                value: only.0.to_owned(),
                halves: vec![only.0],
            });
            return;
        }
        let mut link = random.pick(&LINKS);
        let mut second = random.pick(&SECONDS);
        // "Ten and an apple" are two things, and "of the a second" is no English.
        if link.contains("and") || link.contains(',') || !counted {
            second = random.pick(&SECONDS[..16]);
        }
        if link == "of the" && second.1.starts_with('a') {
            link = "of";
        }
        self.say(first.1, Some((number, 0)));
        self.say(link, None);
        self.say(second.1, Some((number, 1)));
        // Hesitations never count. A comma parts two plain numbers, as in "2,
        // and 1/2", and says nothing in "a dollar, and 50 cents".
        let plain = counted && second.0.bytes().all(|b| b.is_ascii_digit() || b == b'/');
        let mixed = second.0.contains('/') && !first.0.contains('/');
        let comma = link.contains(',') && plain && (link == "," || mixed);
        let said = link.replace("um", "").replace(',', "");
        let mark = if comma { "," } else { "" };
        self.amounts.push(Amount {
            value: format!("{}{mark} {} {}", first.0, said.trim(), second.0),
            halves: vec![first.0, second.0],
        });
    }

    fn new(random: &mut Random) -> Self {
        let mut sentence = Self::default();
        if random.one_in(2) {
            sentence.clause(random);
            sentence.say(random.pick(&JOINS), None);
        }
        // "The crowd went wild and a half" would be one and a half of them.
        let open = usize::from(!sentence.words.is_empty());
        sentence.say(random.pick(&BEFORE[..BEFORE.len() - open]), None);
        sentence.amount(random);
        sentence.say(random.pick(&AFTER), None);
        if random.one_in(2) {
            sentence.say(random.pick(&JOINS), None);
            if random.one_in(3) {
                sentence.say(random.pick(&["we need", "it was", "he had"]), None);
                sentence.amount(random);
            } else {
                sentence.clause(random);
            }
        }
        sentence
    }

    fn text(&self, words: Range<usize>) -> String {
        let words: Vec<_> = self.words[words].iter().map(|w| w.text.as_str()).collect();
        words.join(" ")
    }

    /// What these words hold, from what the generator put there.
    fn held(&self, words: &Range<usize>) -> Held {
        let mut whole = Vec::new();
        let mut part = None;
        for (number, amount) in self.amounts.iter().enumerate() {
            // For each half, how many of its words are inside and in all.
            let counts: Vec<(usize, usize)> = (0..amount.halves.len())
                .map(|half| {
                    let says = |at: &usize| self.words[*at].amount == Some((number, half));
                    (
                        words.clone().filter(says).count(),
                        (0..self.words.len()).filter(says).count(),
                    )
                })
                .collect();
            if counts.iter().all(|(inside, _)| *inside == 0) {
                continue;
            }
            if counts.iter().all(|(inside, all)| inside == all) {
                whole.push(amount.value.clone());
                continue;
            }
            let clear = counts.iter().all(|(n, all)| *n == 0 || n == all);
            let half = counts.iter().position(|(inside, _)| *inside > 0);
            part = Some(
                half.filter(|_| clear)
                    .map(|half| amount.halves[half].to_owned()),
            );
        }
        match part {
            Some(value) => Held::Part(value.filter(|_| whole.is_empty())),
            None => Held::Whole(whole),
        }
    }
}

#[derive(Debug, Default)]
struct Counts {
    pairs: usize,
    clean: usize,
    ordinary: usize,
    /// Ordinary lines whose take in their own sentence is not clean.
    lost: Vec<String>,
    wrong: Vec<String>,
}

/// Lines cut anywhere out of some sentences, each against every sentence.
fn crop(random: &mut Random, counts: &mut Counts) {
    const SENTENCES: usize = 60;
    let sentences: Vec<_> = (0..SENTENCES).map(|_| Sentence::new(random)).collect();
    // Every word of the recording, as a sentence and a place in it.
    let places: Vec<(usize, usize)> = (0..)
        .zip(&sentences)
        .flat_map(|(at, sentence)| (0..sentence.words.len()).map(move |word| (at, word)))
        .collect();
    let mut lines = Vec::new();
    for (at, sentence) in sentences.iter().enumerate() {
        let length = sentence.words.len();
        lines.extend(sentence.clauses.iter().map(|clause| (at, clause.clone())));
        lines.extend((0..8).map(|_| {
            let from = random.below(length);
            (at, from..from + 1 + random.below(length - from))
        }));
    }
    let written: Vec<_> = lines
        .iter()
        .map(|(at, words)| sentences[*at].text(words.clone()))
        .collect();
    let heard: Vec<_> = sentences
        .iter()
        .map(|sentence| sentence.text(0..sentence.words.len()))
        .collect();
    let script = plain(&written.join("\n"));
    assert_eq!(script.lines.len(), lines.len());
    let transcripts = [transcript(1, &(heard.join(". ") + "."))];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    for (((from, words), line), found) in lines.iter().zip(&written).zip(search.lines()) {
        assert!(found.complete);
        let said = match sentences[*from].held(words) {
            Held::Whole(values) => Some(values),
            Held::Part(value) => value.map(|value| vec![value]),
        };
        let takes = certain(found);
        for (_, take) in &takes {
            // A take may run on into the next sentence.
            let held = places[take.clone()]
                .chunk_by(|left, right| left.0 == right.0)
                .map(|run| sentences[run[0].0].held(&(run[0].1..run[0].1 + run.len())))
                .reduce(Held::and)
                .unwrap();
            let at = places[take.start].0;
            let right = match &held {
                Held::Part(_) => false,
                Held::Whole(values) => said.as_ref().is_none_or(|said| said == values),
            };
            if !right {
                counts
                    .wrong
                    .push(format!("{line:?} {said:?} in {:?} {held:?}", heard[at]));
            }
        }
        counts.clean += takes.len();
        if sentences[*from].clauses.contains(words) {
            counts.ordinary += 1;
            let own = |take: &Range<usize>| places[take.start] == (*from, words.start);
            if !takes.iter().any(|(_, take)| own(take)) {
                counts.lost.push(format!("{line:?} in {:?}", heard[*from]));
            }
        }
    }
    counts.pairs += lines.len() * SENTENCES;
}

/// The settings of `a_clean_take_never_changes_or_cuts_a_number` apply here.
#[test]
fn a_line_cut_from_a_sentence_never_changes_an_amount() {
    let (rounds, mut random) = numbers::settings();
    let mut counts = Counts::default();
    for _ in 0..rounds {
        crop(&mut random, &mut counts);
    }
    let Counts {
        pairs,
        clean,
        ordinary,
        lost,
        wrong,
    } = &counts;
    println!(
        "{pairs} pairs, {clean} clean takes, {} wrong, {} of {ordinary} ordinary lines clean",
        wrong.len(),
        ordinary - lost.len()
    );
    assert!(wrong.is_empty(), "{:#?}", &wrong[..wrong.len().min(100)]);
    assert!(lost.is_empty(), "{:#?}", &lost[..lost.len().min(100)]);
    assert!(*clean > 0);
}
