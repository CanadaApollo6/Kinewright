//! Time and memory of `script_takes` on synthetic speech.
//!
//! `cargo run --release -p kinewright-core --example script_takes_bench`
//!
//! The first case is a 1,000-line script against two hours of speech: out of
//! order, with false starts, repeats and lines that were never spoken. The
//! generator counts the full takes it speaks, and the run stops if the search
//! reports another number. In the second case every spoken word is the
//! same and each line fails on its last word, so the search must stop at its limit.
//! In the third case one long line of "um" gives every start many readings.

use std::time::Instant;

use kinewright_core::{
    AssetId, AssetTranscript, Rational, TimeCode, TranscriptWord,
    script_takes::{
        NEAR_MISS_BUDGET, Recording, Script, ScriptFormat, SearchLimits, TakeSearch, parse_script,
    },
};

const LINES: usize = 1_000;
/// Two hours at 150 words a minute.
const SPOKEN_WORDS: usize = 18_000;
const RUNS: usize = 7;

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }

    /// Mostly common words, as in real speech.
    fn word(&mut self) -> String {
        let range = [20, 200, 2_000][self.below(3)];
        let mut value = self.below(range);
        let mut word = String::new();
        for _ in 0..3 {
            word.push(char::from(b"bdfgklmnprstvz"[value % 14]));
            word.push(char::from(b"aeiou"[value / 14 % 5]));
            value /= 7;
        }
        word
    }
}

fn transcript(asset: u64, words: Vec<String>) -> AssetTranscript {
    let words = (0..)
        .zip(words)
        .map(|(at, text)| TranscriptWord {
            text,
            source_start: TimeCode(at * 12),
            source_end: TimeCode(at * 12 + 9),
            speaker: None,
        })
        .collect();
    AssetTranscript {
        asset: AssetId(asset),
        content_sha256: String::new(),
        source_fps: Rational::new(30, 1).unwrap(),
        words,
    }
}

fn recordings(transcripts: &[AssetTranscript]) -> Vec<Recording<'_>> {
    let recording = |transcript| Recording {
        transcript,
        duration: TimeCode(i64::MAX),
    };
    transcripts.iter().map(recording).collect()
}

/// The script, one long recording and how many full takes it holds.
fn talk() -> (String, Vec<AssetTranscript>, usize) {
    let mut random = Random(0x5eed);
    let lines: Vec<Vec<String>> = (0..LINES)
        .map(|_| (0..8 + random.below(9)).map(|_| random.word()).collect())
        .collect();
    let text = lines.iter().map(|line| line.join(" ") + ".\n").collect();
    // The last twentieth of the script is never spoken.
    let spoken_lines = LINES - LINES / 20;
    let (mut heard, mut takes, mut next) = (Vec::new(), 0, 0);
    while heard.len() < SPOKEN_WORDS {
        // Each line once, in a mixed order, and after that random repeats.
        let index = if next < spoken_lines {
            next * 7 % spoken_lines
        } else {
            random.below(spoken_lines)
        };
        next += 1;
        let line = &lines[index];
        if random.below(4) == 0 {
            heard.extend_from_slice(&line[..line.len() / 2]);
        }
        heard.extend_from_slice(line);
        takes += 1;
    }
    (text, vec![transcript(1, heard)], takes)
}

fn peak_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn milliseconds(mut run: impl FnMut()) -> String {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    format!(
        "median {:.1} ms, range {:.1} to {:.1} ms, {RUNS} runs",
        times[RUNS / 2],
        times[0],
        times[RUNS - 1]
    )
}

fn search<'a>(script: &'a Script, transcripts: &'a [AssetTranscript]) -> TakeSearch<'a> {
    TakeSearch::new(script, recordings(transcripts), SearchLimits::default()).unwrap()
}

fn main() {
    let (text, transcripts, expected) = talk();
    let words: usize = transcripts.iter().map(|t| t.words.len()).sum();
    let before = peak_kib();
    let read = || parse_script(&text, ScriptFormat::PlainText, &[]).unwrap();
    println!("read script: {}", milliseconds(|| drop(read())));
    let script = read();
    println!(
        "search: {}",
        milliseconds(|| drop(search(&script, &transcripts)))
    );
    let found = search(&script, &transcripts);
    let takes: usize = found.lines().iter().map(|line| line.takes.len()).sum();
    assert_eq!(takes, expected, "every spoken take and nothing else");
    assert!(found.lines().iter().all(|line| line.complete));
    let missing: Vec<_> = (0..LINES)
        .filter(|&l| found.lines()[l].takes.is_empty())
        .collect();
    println!(
        "{} lines, {words} words, {takes} takes, {} lines without a take, {} comparisons",
        script.lines.len(),
        missing.len(),
        found.comparisons()
    );
    println!(
        "explain a page of 16 missing lines: {}",
        milliseconds(|| {
            let mut budget = NEAR_MISS_BUDGET;
            for &line in &missing[..16] {
                assert!(found.near_misses(line, &mut budget).is_some());
            }
        })
    );
    println!(
        "peak memory: {} KiB before, {} KiB after",
        before,
        peak_kib()
    );

    let same = "la ".repeat(40);
    let script = format!("{same}zu\n").repeat(LINES);
    let script = parse_script(&script, ScriptFormat::PlainText, &[]).unwrap();
    let transcripts = [transcript(1, vec!["la".to_owned(); SPOKEN_WORDS])];
    println!(
        "worst case until the limit: {}",
        milliseconds(|| drop(search(&script, &transcripts)))
    );
    let found = search(&script, &transcripts);
    let complete = found.lines().iter().filter(|line| line.complete).count();
    println!(
        "{complete} of {LINES} lines finished, {} comparisons, peak {} KiB",
        found.comparisons(),
        peak_kib()
    );
    assert!(complete < LINES);

    let words = vec!["um".to_owned(); 10_000];
    let script = parse_script(&words.join(" "), ScriptFormat::PlainText, &[]).unwrap();
    let transcripts = [transcript(1, words)];
    println!(
        "a line of 10,000 hesitations until the limit: {}",
        milliseconds(|| drop(search(&script, &transcripts)))
    );
}
