use kinewright_core::{Analysis, AssetTranscript, Document, Rational, TimeCode, TranscriptStatus};
use kinewright_media::{
    REVIEW_AUDIO_RATE, ReviewAudioSpan, frame_to_samples, frames_covering_samples,
    review_audio_spans,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, ops::Range};

const WORD_LIMIT: usize = 64;

pub(super) struct ReviewSound {
    pub inputs: Vec<Value>,
    pub cached_words: Value,
}

#[derive(Default)]
struct Words {
    entries: BTreeMap<(u64, usize, usize), Value>,
    truncated: bool,
}

impl Words {
    fn add(
        &mut self,
        input: usize,
        span: &ReviewAudioSpan,
        transcript: &AssetTranscript,
        fps: Rational,
        source: bool,
    ) {
        let at = |frame| frame_to_samples(frame, REVIEW_AUDIO_RATE, transcript.source_fps);
        for (index, word) in transcript.words.iter().enumerate() {
            let start = at(word.source_start);
            if start >= span.source_samples.end {
                break;
            }
            let end = at(word.source_end);
            let selected = start.max(span.source_samples.start)..end.min(span.source_samples.end);
            if selected.is_empty() {
                continue;
            }
            let project =
                |sample| span.project_samples.start + (sample - span.source_samples.start);
            let samples = project(selected.start)..project(selected.end);
            let key = (samples.start, input, index);
            if self.entries.len() == WORD_LIMIT {
                self.truncated = true;
                if self
                    .entries
                    .last_key_value()
                    .is_some_and(|(last, _)| key >= *last)
                {
                    break;
                }
                self.entries.pop_last();
            }
            let frames = frames_covering_samples(&samples, REVIEW_AUDIO_RATE, fps);
            self.entries.insert(
                key,
                json!({
                    "text": word.text.chars().take(128).collect::<String>(),
                    "asset_id": span.asset,
                    "clip_id": span.clip_path.last().filter(|_| !source),
                    "clip_path": (!source).then_some(&span.clip_path),
                    "input": input,
                    "start": frames.start,
                    "end": frames.end,
                    "project_samples": samples,
                    "source_samples": selected,
                    "source_word_frames": word.source_start..word.source_end,
                    "partial": selected != (start..end),
                }),
            );
        }
    }
}

pub(super) fn review_sound(
    analysis: &dyn Analysis,
    document: &Document,
    range: Range<TimeCode>,
    source: bool,
) -> Result<ReviewSound, String> {
    let spans = review_audio_spans(document, range).map_err(|e| e.to_string())?;
    let mut inputs = Vec::with_capacity(spans.len());
    let mut words = Words::default();
    let mut statuses = BTreeMap::new();
    for span in spans {
        let asset = document
            .asset(span.asset)
            .ok_or("review audio asset disappeared")?;
        let status = statuses
            .entry(span.asset)
            .or_insert_with(|| analysis.transcript_status(asset));
        let transcript = match status {
            TranscriptStatus::Ready(data)
                if data.source_fps == asset.fps
                    && asset
                        .source_fingerprint
                        .content_sha256
                        .as_ref()
                        .is_none_or(|hash| *hash == data.content_sha256) =>
            {
                words.add(inputs.len(), &span, data, document.fps, source);
                "ready"
            }
            TranscriptStatus::NoSpeech => "no_speech",
            TranscriptStatus::NotRequested => "not_requested",
            status if status.is_running() => "pending",
            _ => "unavailable",
        };
        let frames =
            frames_covering_samples(&span.project_samples, REVIEW_AUDIO_RATE, document.fps);
        inputs.push(json!({
            "asset_id": span.asset,
            "source_fps": asset.fps,
            "track_id": (!source).then_some(span.track),
            "clip_path": (!source).then_some(span.clip_path),
            "start": frames.start,
            "end": frames.end,
            "source_samples": span.source_samples,
            "project_samples": span.project_samples,
            "transcript": transcript,
        }));
    }
    Ok(ReviewSound {
        inputs,
        cached_words: json!({
            "scope": if source {"asset"} else {"routed_audio"},
            "truncated": words.truncated,
            "words": words.entries.into_values().collect::<Vec<_>>(),
        }),
    })
}
