mod cuts;
mod doubtful;
mod labelled;
mod numbers;
mod random;
mod reading;
mod sentences;
mod sessions;

use std::ops::Range;

use super::*;
use crate::{AssetId, Rational};

/// Build a transcript from text. Each word lasts eight frames and two frames
/// separate words. `<60>` adds a pause of 60 frames.
pub(super) fn transcript(asset: u64, text: &str) -> AssetTranscript {
    let mut at = 10;
    let mut words = Vec::new();
    for item in text.split_whitespace() {
        let pause = item.strip_prefix('<').and_then(|p| p.strip_suffix('>'));
        if let Some(pause) = pause.and_then(|pause| pause.parse::<i64>().ok()) {
            at += pause;
            continue;
        }
        words.push(TranscriptWord {
            text: item.to_owned(),
            source_start: TimeCode(at),
            source_end: TimeCode(at + 8),
            speaker: None,
        });
        at += 10;
    }
    AssetTranscript {
        asset: AssetId(asset),
        content_sha256: format!("synthetic-{asset}"),
        source_fps: Rational::new(30, 1).unwrap(),
        words,
    }
}

pub(super) fn recordings(transcripts: &[AssetTranscript]) -> Vec<Recording<'_>> {
    transcripts
        .iter()
        .map(|transcript| Recording {
            transcript,
            duration: TimeCode(
                transcript
                    .words
                    .last()
                    .map_or(100, |word| word.source_end.0 + 30),
            ),
        })
        .collect()
}

/// `(recording, words)` for each take whose number is certain. It may be cut
/// from a longer sentence.
pub(super) fn certain(line: &LineTakes) -> Vec<(usize, Range<usize>)> {
    line.takes
        .iter()
        .filter(|take| !take.uncertain_number)
        .map(|take| (take.recording, take.words.clone()))
        .collect()
}

pub(super) fn plain(text: &str) -> Script {
    parse_script(text, ScriptFormat::PlainText, &[]).unwrap()
}

/// Whether the whole of `heard` is a clean take of the one-line script `written`.
pub(super) fn matches(written: &str, heard: &str) -> bool {
    let script = plain(written);
    assert_eq!(script.lines.len(), 1, "{written}");
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let whole = 0..heard.split_whitespace().count();
    let mut takes = search.lines()[0].takes.iter();
    takes.any(|take| take.words == whole && take.is_clean())
}
