use std::collections::BTreeSet;

use kinewright_core::{
    CaptionCue, CaptionPlanError, CaptionPreset, Document, IncidentSubject, LabelIncident,
    Operation, TranscriptStatus, caption_title_operations as core_caption_title_operations,
};

use crate::app::KinewrightApp;

impl KinewrightApp {
    pub(crate) fn timeline_caption_cues(&self) -> Result<Vec<CaptionCue>, String> {
        self.timeline_transcript_projection().0.cues.clone()
    }

    pub(crate) fn add_captions(&mut self) {
        let (projection, _) = self.timeline_transcript_projection();
        let cues = match &projection.cues {
            Ok(cues) => cues,
            Err(error) => {
                // Appendix B row 32: the cue scan reads the whole timeline.
                self.note_label(
                    LabelIncident::Captions,
                    IncidentSubject::Project,
                    error.clone(),
                );
                return;
            }
        };
        match caption_title_operations(self.focused().view(), cues) {
            Ok(operations) => self.send_operations(operations),
            // Appendix B row 33: `caption_plan_rejected`, or
            // `operation_internal` for the two id-exhaustion variants, both
            // through `CaptionPlanError::incident_code()` (`IN1b` §3.10
            // rule 39). The code is resolved at run time and its evidence
            // follows it.
            Err(error) => {
                let revision = self.focused().revision;
                self.note_observation(
                    error.incident_observation(IncidentSubject::Project, revision),
                );
            }
        }
    }
}

pub(crate) fn caption_readiness(
    doc: &Document,
    statuses: &[TranscriptStatus],
) -> Result<(), String> {
    let timeline_assets = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| {
            (clip.content.is_media() || clip.sample_audio().is_some())
                && clip.plays_in_real_time()
                && !clip.picture_only
        })
        .map(|clip| clip.asset)
        .collect::<BTreeSet<_>>();
    if timeline_assets.is_empty() {
        return Err("Add media to the timeline before creating captions".to_owned());
    }

    for asset_id in timeline_assets {
        let Some((asset, status)) = doc
            .media_pool
            .iter()
            .zip(statuses)
            .find(|(asset, _)| asset.id == asset_id)
        else {
            continue;
        };
        match status {
            TranscriptStatus::Ready(_) | TranscriptStatus::NoSpeech => {}
            TranscriptStatus::Failed(error) => {
                return Err(format!("Transcript failed for {}: {error}", asset.name));
            }
            TranscriptStatus::AwaitingModel { .. } => {
                return Err(format!(
                    "Download the speech model to transcribe {}",
                    asset.name
                ));
            }
            _ => return Err(format!("Transcript is not ready for {}", asset.name)),
        }
    }
    Ok(())
}

/// The app's caption plan, keeping core's typed refusal.
///
/// `IN1b` §3.10 rule 38: the wrapper used to return `Result<_, String>` and
/// throw the [`CaptionPlanError`] away, which is why the `Captions` label had
/// no code of its own. It is the only one of the crate's seven
/// `Result<_, String>` helpers whose inner error is already a core enum.
pub(crate) fn caption_title_operations(
    document: &Document,
    cues: &[CaptionCue],
) -> Result<Vec<Operation>, CaptionPlanError> {
    core_caption_title_operations(document, cues, CaptionPreset::Clean)
}

#[cfg(test)]
mod tests {
    use kinewright_core::{
        AssetId, ClipId, Command, Event, Rational, TimeCode, TimelineTranscriptWord, TitlePosition,
        Track, TrackId, TrackKind, apply_batch, caption_cues, srt, vtt,
    };
    use kinewright_project::operation_actor::Core;

    use super::*;
    use crate::transcript_edit::dedup_linked_timeline_words;

    fn cue(start: i64, end: i64, text: &str) -> CaptionCue {
        CaptionCue {
            start: TimeCode(start),
            end: TimeCode(end),
            text: text.to_owned(),
        }
    }

    fn word(text: &str, start: i64, end: i64) -> TimelineTranscriptWord {
        TimelineTranscriptWord {
            text: text.to_owned(),
            speaker: None,
            asset: AssetId(1),
            track: TrackId(1),
            clip: ClipId(1),
            source_start: TimeCode(start),
            source_end: TimeCode(end),
            project_start: TimeCode(start),
            project_end: TimeCode(end),
        }
    }

    fn fixture() -> Document {
        Document {
            tracks: vec![
                Track {
                    id: TrackId(3),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
                Track {
                    id: TrackId(9),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: false,
                    clips: Vec::new(),
                },
            ],
            fps: Rational::new(30, 1).unwrap(),
            color_context: kinewright_core::ColorContext::default(),
            ..Document::default()
        }
    }

    #[test]
    fn burn_in_batch_adds_one_top_track_and_undo_restores_the_snapshot() {
        let original = fixture();
        let cues = [cue(0, 15, "First cue"), cue(15, 30, "Second cue")];
        let operations = caption_title_operations(&original, &cues).unwrap();
        assert_eq!(operations.len(), 3);
        assert_eq!(
            operations.first(),
            Some(&Operation::AddTrack {
                track: Track {
                    id: TrackId(10),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                }
            })
        );

        let mut applied = original.clone();
        apply_batch(&mut applied, &operations).unwrap();
        let caption_track = applied.tracks.last().unwrap();
        assert_eq!(caption_track.id, TrackId(10));
        assert_eq!(caption_track.kind, TrackKind::Video);
        assert!(caption_track.sync_lock);
        assert_eq!(caption_track.clips.len(), cues.len());
        for (clip, expected) in caption_track.clips.iter().zip(cues.iter()) {
            let title = clip.content.title().unwrap();
            assert_eq!(clip.timeline_start, expected.start);
            assert_eq!(clip.source_range, TimeCode::ZERO..TimeCode(15));
            assert_eq!(title.text.as_ref(), expected.text);
            assert_eq!(title.font_size_token, 0);
            assert_eq!(title.color_token, 0);
            assert_eq!(title.position, TitlePosition::LowerThird);
            assert!(title.background_scrim);
            assert_eq!(title.fade_in_frames, TimeCode::ZERO);
            assert_eq!(title.fade_out_frames, TimeCode::ZERO);
        }

        let core = Core::for_test(original.clone()).unwrap();
        assert!(matches!(
            core.request(Command::DoBatch(operations)).unwrap(),
            Event::DocumentChanged { .. }
        ));
        let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
            panic!("undo must return the restored document");
        };
        assert_eq!(*doc, original);
    }

    #[test]
    fn sidecar_smoke_uses_the_shared_deduped_cue_builder() {
        let fps = Rational::new(30, 1).unwrap();
        let video_word = word("Hello.", 0, 15);
        let mut linked_audio_word = video_word.clone();
        linked_audio_word.track = TrackId(2);
        linked_audio_word.clip = ClipId(2);
        let words = dedup_linked_timeline_words(vec![video_word, linked_audio_word]);
        let cues = caption_cues(&words, fps);

        assert_eq!(cues, vec![cue(0, 30, "Hello.")]);
        assert_eq!(
            srt(&cues, fps),
            "1\n00:00:00,000 --> 00:00:01,000\nHello.\n"
        );
        assert_eq!(
            vtt(&cues, fps),
            "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHello.\n"
        );
    }
}
