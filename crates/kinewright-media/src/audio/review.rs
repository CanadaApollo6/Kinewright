use std::ops::Range;

use kinewright_core::{
    AssetId, COMPOSITE_DEPTH_MAX, ClipId, Document, MediaError, ReviewMedia, TimeCode, Timeline,
    TrackId, TrackKind,
};

use super::{audio_segment_samples, mixer_segments};
use crate::{clock::frame_to_samples, timeline::SoundSource};

pub const REVIEW_AUDIO_RATE: u32 = crate::export::AUDIO_RATE;
const MAX_LEAF_INTERVALS: usize = 256;

/// One routed source interval before clip gain, fades, or mix processing.
/// Both half-open clocks count 48 kHz sample frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewAudioSpan {
    pub asset: AssetId,
    /// The leaf track containing the media clip.
    pub track: TrackId,
    /// Outermost wrapper through the leaf media clip, inclusive.
    pub clip_path: Vec<ClipId>,
    /// Absolute positions on the document's project clock.
    pub project_samples: Range<u64>,
    /// Positions on the asset's source clock.
    pub source_samples: Range<u64>,
}

/// Map the review range to the source intervals routed into its audio mix.
/// Repeated composite instances retain distinct clip paths and project positions.
///
/// # Errors
/// Returns an error for ranges rejected by [`ReviewMedia::validate_range`],
/// invalid audio routing, excessive composite depth, or more than 256 intervals.
pub fn review_audio_spans(
    document: &Document,
    range: Range<TimeCode>,
) -> Result<Vec<ReviewAudioSpan>, MediaError> {
    ReviewMedia::validate_range(document, &range)?;
    let samples = frame_to_samples(range.start, REVIEW_AUDIO_RATE, document.fps)
        ..document.timeline().audio_end(range.end, REVIEW_AUDIO_RATE);
    let mut spans = Vec::new();
    collect_spans(
        document.timeline(),
        None,
        samples.clone(),
        samples.start,
        &mut Vec::new(),
        &mut spans,
        MAX_LEAF_INTERVALS,
    )?;
    Ok(spans)
}

/// Every source interval heard through a composite shot over the whole
/// timeline. Clips played directly on the timeline are left out, but count
/// towards `limit`.
///
/// # Errors
/// Returns an error for invalid audio routing, excessive composite depth, or
/// more than `limit` intervals.
pub fn review_shot_audio_spans(
    document: &Document,
    limit: usize,
) -> Result<Vec<ReviewAudioSpan>, MediaError> {
    let mut spans = Vec::new();
    let shows_shot = (document.tracks.iter())
        .flat_map(|track| &track.clips)
        .any(|clip| clip.content.composite().is_some());
    if shows_shot {
        let end = document
            .timeline()
            .audio_end(document.duration, REVIEW_AUDIO_RATE);
        collect_spans(
            document.timeline(),
            None,
            0..end,
            0,
            &mut Vec::new(),
            &mut spans,
            limit,
        )?;
        spans.retain(|span| span.clip_path.len() > 1);
    }
    Ok(spans)
}

fn collect_spans(
    timeline: Timeline<'_>,
    shot: Option<TrackKind>,
    input: Range<u64>,
    project_start: u64,
    clip_path: &mut Vec<ClipId>,
    spans: &mut Vec<ReviewAudioSpan>,
    limit: usize,
) -> Result<(), MediaError> {
    let decode_from = input.start;
    let decode_until = input.end;
    for segment in mixer_segments(timeline, shot, input, REVIEW_AUDIO_RATE)? {
        // Both clocks of a span run at one rate, which a retimed clip has not.
        if !segment.clip.plays_in_real_time()
            || !timeline.audio_mix.audible(segment.track.id)
            || shot.is_some_and(|kind| segment.track.kind != kind)
        {
            continue;
        }
        let samples = audio_segment_samples(&segment, timeline.fps, decode_from, REVIEW_AUDIO_RATE);
        let length = samples
            .project_end
            .min(decode_until)
            .saturating_sub(samples.project_start)
            .min(samples.source_end.saturating_sub(samples.source_start));
        if length == 0 {
            continue;
        }
        let start = project_start + (samples.project_start - decode_from);
        let source = samples.source_start..samples.source_start + length;
        clip_path.push(segment.clip.id);
        match segment.source {
            SoundSource::Media(asset) => {
                if spans.len() == limit {
                    return Err(MediaError::Backend(format!(
                        "review audio exceeds {limit} leaf intervals"
                    )));
                }
                spans.push(ReviewAudioSpan {
                    asset,
                    track: segment.track.id,
                    clip_path: clip_path.clone(),
                    project_samples: start..start + length,
                    source_samples: source,
                });
            }
            SoundSource::Shot(composite) => {
                if clip_path.len() > COMPOSITE_DEPTH_MAX {
                    return Err(MediaError::Backend(format!(
                        "composite shot {composite} is nested more than {COMPOSITE_DEPTH_MAX} deep"
                    )));
                }
                let nested = timeline
                    .project
                    .composite_timeline(composite)
                    .ok_or_else(|| {
                        MediaError::Backend(format!("composite shot {composite} disappeared"))
                    })?;
                collect_spans(
                    nested,
                    Some(segment.track.kind),
                    source,
                    start,
                    clip_path,
                    spans,
                    limit,
                )?;
            }
        }
        clip_path.pop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mo2_fixtures::{clip, effect};
    use kinewright_core::{
        AudioBus, AudioBusId, AutomationCurve, BlendMode, Clip, ClipContent, CompositeId,
        CompositeShot, Keyframe, KeyframeInterpolation, MediaAsset, MediaKind, Rational, Track,
        TrackMix,
    };

    fn frames(start: i64, end: i64) -> Range<TimeCode> {
        TimeCode(start)..TimeCode(end)
    }

    fn media(id: u64, source: Range<i64>, at: i64) -> Clip {
        Clip {
            asset: AssetId(1),
            source_range: frames(source.start, source.end),
            timeline_start: TimeCode(at),
            ..clip(id, ClipContent::Media, BlendMode::Normal, vec![])
        }
    }

    fn track(id: u64, kind: TrackKind, clips: Vec<Clip>) -> Track {
        Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips,
        }
    }

    fn document(tracks: Vec<Track>, duration: i64) -> Document {
        let fps = Rational::new(30, 1).unwrap();
        Document {
            tracks,
            duration: TimeCode(duration),
            fps,
            resolution: (64, 64),
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "unused-review-source.wav".into(),
                name: "Review source".into(),
                duration: TimeCode(300),
                fps,
                kind: MediaKind::AudioVideo,
                resolution: Some((64, 64)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            ..Document::default()
        }
    }

    fn wrap(document: &mut Document, id: u64, source: Range<i64>, at: i64) {
        document.composites.push(CompositeShot {
            id: CompositeId(id),
            name: format!("Shot {id}"),
            template_fields: kinewright_core::TemplateFields::All,
            tracks: std::mem::take(&mut document.tracks),
            markers: Vec::new(),
            audio_mix: std::mem::take(&mut document.audio_mix),
            fps: document.fps,
            resolution: document.resolution,
            duration: document.duration,
        });
        document.duration = TimeCode(at + source.end - source.start);
        document.tracks = vec![track(
            100 + id,
            TrackKind::Audio,
            vec![Clip {
                content: ClipContent::Composite(CompositeId(id)),
                ..media(100 + id, source, at)
            }],
        )];
    }

    fn span(path: &[u64], project: Range<u64>, source: Range<u64>) -> ReviewAudioSpan {
        ReviewAudioSpan {
            asset: AssetId(1),
            track: TrackId(3),
            clip_path: path.iter().copied().map(ClipId).collect(),
            project_samples: project,
            source_samples: source,
        }
    }

    #[test]
    fn nested_trims_keep_repeated_instances_distinct() {
        let mut doc = document(
            vec![track(3, TrackKind::Audio, vec![media(20, 7..67, 3)])],
            63,
        );
        wrap(&mut doc, 1, 6..46, 2);
        wrap(&mut doc, 2, 4..34, 10);
        let mut repeated = doc.tracks[0].clips[0].clone();
        repeated.id = ClipId(103);
        repeated.timeline_start = TimeCode(50);
        doc.tracks[0].clips.push(repeated);
        doc.duration = TimeCode(80);
        doc.validate().unwrap();

        assert_eq!(
            review_audio_spans(&doc, frames(12, 64)).unwrap(),
            vec![
                span(&[102, 101, 20], 19_200..64_000, 22_400..67_200),
                span(&[103, 101, 20], 80_000..102_400, 19_200..41_600),
            ]
        );
        assert_eq!(
            review_shot_audio_spans(&doc, 2).unwrap(),
            vec![
                span(&[102, 101, 20], 16_000..64_000, 19_200..67_200),
                span(&[103, 101, 20], 80_000..128_000, 19_200..67_200),
            ]
        );
        assert!(review_shot_audio_spans(&doc, 1).is_err());
    }

    #[test]
    fn shot_routing_excludes_sidechain_keys_and_applies_mute_solo_at_each_level() {
        let mut doc = document(
            vec![
                track(1, TrackKind::Video, vec![media(10, 0..30, 0)]),
                track(2, TrackKind::Audio, vec![media(20, 0..30, 0)]),
                track(3, TrackKind::Audio, vec![media(30, 0..30, 0)]),
            ],
            30,
        );
        doc.audio_mix.buses.push(AudioBus {
            id: AudioBusId(1),
            name: "Ducking".into(),
            tracks: vec![TrackId(2)],
            gain_tenth_db: -60,
            gain_curve: None,
            effects: vec![effect(1, "audio_ducking", &[])],
            ducking_sidechain_tracks: vec![TrackId(1)],
        });
        wrap(&mut doc, 1, 0..30, 0);
        let mut picture = doc.tracks[0].clips[0].clone();
        picture.id = ClipId(102);
        doc.tracks.push(track(102, TrackKind::Video, vec![picture]));
        doc.audio_mix.tracks.push(TrackMix {
            mute: true,
            ..TrackMix::neutral(TrackId(102))
        });
        let identities = |doc: &Document| {
            review_audio_spans(doc, frames(0, 30))
                .unwrap()
                .into_iter()
                .map(|span| (span.track, span.clip_path))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            identities(&doc),
            vec![
                (TrackId(2), vec![ClipId(101), ClipId(20)]),
                (TrackId(3), vec![ClipId(101), ClipId(30)]),
            ]
        );
        doc.composites[0].audio_mix.tracks.push(TrackMix {
            solo: true,
            ..TrackMix::neutral(TrackId(2))
        });
        assert_eq!(
            identities(&doc),
            vec![(TrackId(2), vec![ClipId(101), ClipId(20)])]
        );
        doc.composites[0].audio_mix.tracks[0].mute = true;
        assert!(identities(&doc).is_empty());

        doc.composites[0].audio_mix.tracks.clear();
        doc.audio_mix.tracks[0].mute = false;
        doc.audio_mix.tracks[0].solo = true;
        assert_eq!(
            identities(&doc),
            vec![(TrackId(1), vec![ClipId(102), ClipId(10)])]
        );
        doc.audio_mix.tracks[0].mute = true;
        assert!(identities(&doc).is_empty());
    }

    fn enabled(keys: &[(i64, i64)]) -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: keys
                .iter()
                .map(|&(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn enable_runs_intersect_through_wrappers_and_silent_clips_are_ignored() {
        let mut leaf = media(20, 11..31, 0);
        leaf.enabled_curve = Some(Box::new(enabled(&[(0, 1), (10, 0), (14, 1)])));
        let mut doc = document(vec![track(3, TrackKind::Audio, vec![leaf])], 20);
        wrap(&mut doc, 1, 0..20, 0);
        doc.tracks[0].clips[0].enabled_curve =
            Some(Box::new(enabled(&[(0, 1), (5, 0), (8, 1), (18, 0)])));
        for (id, silent) in [
            (
                2,
                Clip {
                    enabled: false,
                    ..media(2, 0..20, 0)
                },
            ),
            (
                3,
                Clip {
                    speed_percent: 200,
                    ..media(3, 0..20, 0)
                },
            ),
            (
                4,
                Clip {
                    picture_only: true,
                    ..media(4, 0..20, 0)
                },
            ),
            (
                5,
                clip(5, ClipContent::Adjustment, BlendMode::Normal, vec![]),
            ),
        ] {
            doc.tracks.push(track(id, TrackKind::Video, vec![silent]));
        }
        assert_eq!(
            review_audio_spans(&doc, frames(0, 20)).unwrap(),
            vec![
                span(&[101, 20], 0..8_000, 17_600..25_600),
                span(&[101, 20], 12_800..16_000, 30_400..33_600),
                span(&[101, 20], 22_400..28_800, 40_000..46_400),
            ]
        );
        doc.tracks[0].clips[0].speed_percent = 200;
        assert!(review_audio_spans(&doc, frames(0, 20)).unwrap().is_empty());
    }

    #[test]
    fn seeking_across_video_cuts_keeps_the_recording_clock_and_its_actual_end() {
        let clips = vec![
            media(20, 5..11, 3),
            media(21, 11..18, 8),
            media(22, 18..26, 13),
        ];
        let mut doc = document(vec![track(3, TrackKind::Video, clips)], 20);
        doc.fps = Rational::new(24, 1).unwrap();
        doc.validate().unwrap();

        let prefix = crate::timeline_audio_segments(&doc, frames(3, 8)).unwrap();
        assert_eq!(prefix[0].exact_samples.map(|s| s.source_end), Some(18_000));
        assert_eq!(
            review_audio_spans(&doc, frames(10, 20)).unwrap(),
            vec![
                span(&[21], 20_000..26_000, 22_000..28_000),
                span(&[22], 26_000..39_600, 28_000..41_600),
            ]
        );

        doc.tracks[0].clips[2].enabled_curve = Some(Box::new(enabled(&[(0, 1), (2, 0), (4, 1)])));
        doc.validate().unwrap();
        assert_eq!(
            review_audio_spans(&doc, frames(15, 20)).unwrap(),
            vec![span(&[22], 34_000..40_000, 35_200..41_200)]
        );
    }

    #[test]
    fn mixed_rate_seek_preserves_the_full_enabled_run_clock() {
        let mut leaf = media(20, 12..62, 0);
        leaf.enabled_curve = Some(Box::new(enabled(&[(0, 0), (23, 1)])));
        let mut doc = document(vec![track(3, TrackKind::Audio, vec![leaf])], 48);
        doc.fps = Rational::new(24, 1).unwrap();
        doc.media_pool[0].fps = Rational::new(25, 1).unwrap();
        doc.validate().unwrap();
        assert_eq!(
            review_audio_spans(&doc, frames(24, 26)).unwrap(),
            vec![span(&[20], 48_000..52_000, 69_200..73_200)]
        );

        for at in [23, 24] {
            let mut split = doc.clone();
            kinewright_core::Operation::SplitClip {
                clip: ClipId(20),
                at: TimeCode(at),
            }
            .apply(&mut split)
            .unwrap();
            split.validate().unwrap();
            assert_eq!(
                review_audio_spans(&split, frames(24, 26)).unwrap(),
                vec![span(&[21], 48_000..52_000, 69_200..73_200)]
            );
        }

        doc.tracks[0].clips[0].source_range.end = TimeCode(37);
        doc.tracks[0].clips.push(media(21, 37..62, 24));

        doc.tracks[0].clips[0].enabled_curve = Some(Box::new(enabled(&[(0, 0)])));
        doc.validate().unwrap();
        let (_, run) = crate::timeline_audio_segments_with_origins(&doc, frames(25, 26))
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(run.unwrap().origin, None);
        assert_eq!(
            review_audio_spans(&doc, frames(24, 26)).unwrap(),
            vec![span(&[21], 48_000..52_000, 71_040..75_040)]
        );
    }

    #[test]
    fn nested_mixed_rates_keep_offsets_between_source_frame_boundaries() {
        let mut doc = document(
            vec![track(3, TrackKind::Audio, vec![media(20, 1..20, 0)])],
            8,
        );
        doc.media_pool[0].fps = Rational::new(60, 1).unwrap();
        doc.fps = Rational::new(25, 1).unwrap();
        wrap(&mut doc, 1, 1..10, 0);
        doc.fps = Rational::new(30, 1).unwrap();
        doc.duration = TimeCode(11);
        wrap(&mut doc, 2, 1..10, 1);
        doc.fps = Rational::new(24, 1).unwrap();
        doc.duration = TimeCode(8);
        doc.validate().unwrap();
        assert_eq!(
            review_audio_spans(&doc, frames(2, 5)).unwrap(),
            vec![span(&[102, 101, 20], 4_000..10_000, 6_320..12_320)]
        );
    }

    #[test]
    fn fractional_project_frame_boundaries_keep_the_absolute_sample_clock() {
        let mut doc = document(
            vec![track(3, TrackKind::Audio, vec![media(20, 1..5, 1)])],
            6,
        );
        doc.fps = Rational::new(30_000, 1_001).unwrap();
        doc.media_pool[0].fps = Rational::new(25, 1).unwrap();
        doc.validate().unwrap();
        assert_eq!(
            review_audio_spans(&doc, frames(2, 4)).unwrap(),
            vec![span(&[20], 3_203..6_406, 3_522..6_725)]
        );
    }

    #[test]
    fn padding_after_source_end_does_not_become_a_source_span() {
        let mut doc = document(
            vec![track(3, TrackKind::Audio, vec![media(20, 0..1, 0)])],
            1,
        );
        doc.media_pool[0].fps = Rational::new(60, 1).unwrap();
        doc.validate().unwrap();
        wrap(&mut doc, 1, 0..1, 0);
        assert_eq!(
            review_audio_spans(&doc, frames(0, 1)).unwrap(),
            vec![span(&[101, 20], 0..800, 0..800)]
        );
    }

    #[test]
    fn interval_limit_errors_instead_of_returning_a_partial_result() {
        let tracks = (1..=256)
            .map(|id| track(id, TrackKind::Audio, vec![media(id, 0..1, 0)]))
            .collect();
        let mut doc = document(tracks, 1);
        assert_eq!(review_audio_spans(&doc, frames(0, 1)).unwrap().len(), 256);
        doc.tracks
            .push(track(257, TrackKind::Audio, vec![media(257, 0..1, 0)]));
        assert!(matches!(
            review_audio_spans(&doc, frames(0, 1)),
            Err(MediaError::Backend(_))
        ));
    }

    #[test]
    fn review_accepts_eight_nested_shots_and_rejects_a_ninth() {
        let mut doc = document(
            vec![track(3, TrackKind::Audio, vec![media(20, 0..300, 0)])],
            300,
        );
        for id in 1..=8 {
            wrap(&mut doc, id, 0..300, 0);
        }
        assert_eq!(
            review_audio_spans(&doc, frames(0, 30)).unwrap()[0]
                .clip_path
                .len(),
            9
        );
        wrap(&mut doc, 9, 0..300, 0);
        assert!(matches!(
            review_audio_spans(&doc, frames(0, 30)),
            Err(MediaError::Backend(_))
        ));
    }
}
