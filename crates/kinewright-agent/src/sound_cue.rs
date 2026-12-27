//! Placing an imported sound effect so its impact lands on a chosen frame.

use kinewright_core::{
    Analysis, AssetId, AudioEdit, Clip, Document, ExportCancellation, MediaAsset, MediaKind,
    Operation, Rational, TimeCode, Track, TrackId, TrackKind, frames_covering_samples,
    map_source_range_to_project,
};
use kinewright_media::{frame_to_samples, samples_to_frame};

/// The clock [`Cue::impact_sample`] and [`Plan::alignment_error_samples`] count in.
pub const SAMPLE_RATE: u32 = kinewright_core::AUDIO_EDIT_RATE;

pub const DEFAULT_GAIN_TENTH_DB: i32 = -140;

const LANE_NAME: &str = "SFX";

/// A whole imported sound file to place on the timeline.
#[derive(Debug, Clone, Copy)]
pub struct Cue {
    pub asset: AssetId,
    /// The timeline frame the impact should land on.
    pub target: TimeCode,
    /// Where the impact is in the file, in samples at 48 kHz. 0 is its start.
    pub impact_sample: u64,
    pub gain_tenth_db: i32,
    /// Fade-out length in timeline frames.
    pub fade_out_frames: TimeCode,
    /// A specific audio track. `None` finds or makes an SFX lane.
    pub track: Option<TrackId>,
}

/// A decoder measurement bound to the imported recording and selected stream.
#[derive(Debug)]
pub struct Recording {
    asset: MediaAsset,
    stream: u32,
    samples: u64,
}

impl Recording {
    /// Run on a worker with this project's media authority.
    ///
    /// # Errors
    /// Refuses missing source identity, non-audio assets and unsuccessful reads.
    pub fn measure(
        analysis: &dyn Analysis,
        asset: &MediaAsset,
        cancel: &ExportCancellation,
    ) -> Result<Self, String> {
        if asset.kind != MediaKind::Audio || !asset.source_fingerprint.is_verified() {
            return Err("Choose a verified audio-only file.".into());
        }
        let (stream, samples) = analysis
            .measure_recording(asset, cancel)
            .map_err(|e| e.to_string())?;
        if cancel.is_cancelled() {
            return Err("Sound measurement cancelled.".into());
        }
        Ok(Self {
            asset: asset.clone(),
            stream,
            samples,
        })
    }

    #[must_use]
    pub const fn stream(&self) -> u32 {
        self.stream
    }

    #[must_use]
    pub const fn samples(&self) -> u64 {
        self.samples
    }
}

/// One atomic edit that places a [`Cue`].
#[derive(Debug)]
pub struct Plan {
    pub operations: Vec<Operation>,
    /// The timeline frame the clip starts on.
    pub at: TimeCode,
    /// Exact timeline start at 48 kHz, when sample placement was requested.
    pub at_sample: Option<u64>,
    pub track: TrackId,
    pub creates_track: bool,
    /// Where the impact lands minus the start of the target frame, in samples
    /// at 48 kHz. Positive is late.
    pub alignment_error_samples: i64,
}

/// Plan `cue` on the timeline `document` is open at. Nothing is changed.
///
/// Clips start on whole frames, so this picks the start that puts the impact
/// closest to the target, and the later one when two are equally close.
///
/// # Errors
///
/// Returns why the sound cannot be placed: it is not an audio-only asset, it
/// would start before frame 0, its impact is not in the clip, or Core refuses
/// the track, gain or fade.
pub fn plan(document: &Document, cue: Cue) -> Result<Plan, String> {
    let asset = document
        .asset(cue.asset)
        .ok_or_else(|| format!("asset {} does not exist", cue.asset))?;
    if asset.kind != MediaKind::Audio {
        return Err(format!("asset {} is not an audio-only file", cue.asset));
    }
    let source = TimeCode::ZERO..asset.duration;
    let duration = map_source_range_to_project(source.clone(), asset.fps, document.fps)
        .map_err(|error| error.to_string())?;

    let impact = cue.impact_sample;
    if impact >= frame_to_samples(asset.duration, SAMPLE_RATE, asset.fps) {
        return Err(format!(
            "impact sample {} is past the end of asset {}",
            cue.impact_sample, cue.asset
        ));
    }
    let target = frame_to_samples(cue.target, SAMPLE_RATE, document.fps);
    if cue.target < TimeCode::ZERO || target == u64::MAX {
        return Err(format!("frame {} is outside the timeline", cue.target));
    }
    let half_frame = frame_to_samples(TimeCode(1), SAMPLE_RATE, document.fps) / 2;
    if impact.saturating_sub(target) > half_frame {
        return Err(format!(
            "the sound would have to start before frame 0 for its impact to land on frame {}",
            cue.target
        ));
    }
    let at = nearest_frame(target.saturating_sub(impact), document.fps);
    let end = at
        .checked_add(duration)
        .ok_or("the sound would run past the last timeline frame")?;
    let lands = frame_to_samples(at, SAMPLE_RATE, document.fps)
        .checked_add(impact)
        .ok_or("The hit would exceed the timeline clock.")?;
    // Rounding the clip to whole timeline frames can cut the end off the file.
    if lands >= frame_to_samples(end, SAMPLE_RATE, document.fps) {
        return Err(format!(
            "impact sample {} is past the end of the {duration}-frame clip",
            cue.impact_sample
        ));
    }

    let error =
        i64::try_from(i128::from(lands) - i128::from(target)).map_err(|error| error.to_string())?;
    finish(document, cue, at, error, Placement::Frames { end, source })
}

/// Place every decoded sample, aligning the impact with the target boundary.
///
/// # Errors
/// Refuses a stale measurement, a frame fade, or a placement outside the
/// recording, timeline or chosen track's free space.
pub fn plan_exact(
    document: &Document,
    cue: Cue,
    recording: &Recording,
    fade_out: u64,
) -> Result<Plan, String> {
    if document.asset(cue.asset) != Some(&recording.asset) {
        return Err("The recording has changed.".into());
    }
    if cue.impact_sample >= recording.samples {
        return Err("The impact is past the end of the recording.".into());
    }
    if cue.fade_out_frames != TimeCode::ZERO || fade_out > recording.samples {
        return Err("Choose a fade in samples within the recording.".into());
    }
    let target = frame_to_samples(cue.target, SAMPLE_RATE, document.fps);
    if cue.target < TimeCode::ZERO || i64::try_from(target).is_err() {
        return Err(format!("frame {} is outside the timeline", cue.target));
    }
    let start = target
        .checked_sub(cue.impact_sample)
        .ok_or("The sound would start before frame 0.")?;
    let end = start
        .checked_add(recording.samples)
        .filter(|&at| i64::try_from(at).is_ok())
        .ok_or("The sound would run past the timeline clock.")?;
    let at = frames_covering_samples(&(start..end), SAMPLE_RATE, document.fps).start;
    finish(
        document,
        cue,
        at,
        0,
        Placement::Samples {
            start,
            end,
            fade_out,
        },
    )
}

enum Placement {
    Frames {
        end: TimeCode,
        source: std::ops::Range<TimeCode>,
    },
    Samples {
        start: u64,
        end: u64,
        fade_out: u64,
    },
}

fn finish(
    document: &Document,
    cue: Cue,
    at: TimeCode,
    alignment_error_samples: i64,
    placement: Placement,
) -> Result<Plan, String> {
    let clip = document.next_clip_id().map_err(|error| error.to_string())?;
    let existing = cue.track.or_else(|| free_lane(document, at, &placement));
    let mut operations = Vec::new();
    let track = if let Some(track) = existing {
        track
    } else {
        let id = document
            .next_track_id()
            .map_err(|error| error.to_string())?;
        operations.push(Operation::AddTrack {
            track: Track {
                id,
                kind: TrackKind::Audio,
                name: Some(LANE_NAME.to_owned()),
                sync_lock: true,
                clips: Vec::new(),
            },
        });
        id
    };
    let (at_sample, fade) = match placement {
        Placement::Frames { source, .. } => {
            operations.push(Operation::AddClip {
                track,
                asset: cue.asset,
                at,
                source,
            });
            (None, 0)
        }
        Placement::Samples {
            start,
            end,
            fade_out,
        } => {
            operations.push(Operation::AddSampleAudio {
                track,
                asset: cue.asset,
                at: start,
                source: 0..end - start,
                decoded_frames: end - start,
            });
            (Some(start), fade_out)
        }
    };
    operations.push(Operation::SetClipAudio {
        clip,
        gain_tenth_db: cue.gain_tenth_db,
        fade_in_frames: TimeCode::ZERO,
        fade_out_frames: cue.fade_out_frames,
    });
    if fade > 0 {
        operations.push(Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::Shape {
                fade_in: 0,
                fade_out: fade,
                gain: Vec::new(),
            },
        });
    }

    if !document.track_audible(track) {
        return Err(
            "Choose an audible track or clear mute and solo before placing the sound.".into(),
        );
    }

    let mut candidate = document.clone();
    for operation in &operations {
        operation
            .apply_to_unpublished(&mut candidate)
            .map_err(|error| error.to_string())?;
    }
    Ok(Plan {
        operations,
        at,
        track,
        creates_track: existing.is_none(),
        alignment_error_samples,
        at_sample,
    })
}

fn nearest_frame(sample: u64, fps: Rational) -> TimeCode {
    let early = samples_to_frame(sample, SAMPLE_RATE, fps);
    let late = TimeCode(early.0.saturating_add(1));
    let error = |frame| frame_to_samples(frame, SAMPLE_RATE, fps).abs_diff(sample);
    if error(early) < error(late) {
        early
    } else {
        late
    }
}

fn free_lane(document: &Document, at: TimeCode, placement: &Placement) -> Option<TrackId> {
    let clear = |clip: &Clip| {
        let clip_end = || {
            document
                .clip_duration(clip)
                .ok()
                .and_then(|duration| clip.timeline_start.checked_add(duration))
        };
        match *placement {
            Placement::Frames { end, .. } => {
                clip.timeline_start >= end || clip_end().is_some_and(|last| last <= at)
            }
            Placement::Samples { start, end, .. } => {
                let sample = |frame| frame_to_samples(frame, SAMPLE_RATE, document.fps);
                if let Some(audio) = clip.sample_audio() {
                    audio
                        .project()
                        .is_ok_and(|span| span.start >= end || span.end <= start)
                } else {
                    sample(clip.timeline_start) >= end
                        || clip_end().is_some_and(|last| sample(last) <= start)
                }
            }
        }
    };
    document
        .tracks
        .iter()
        .find(|track| {
            track.kind == TrackKind::Audio
                && track
                    .name
                    .as_deref()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case(LANE_NAME))
                && document.track_audible(track.id)
                && track.clips.iter().all(clear)
        })
        .map(|track| track.id)
}

#[cfg(test)]
mod tests {
    use kinewright_core::{
        ClipId, ColorDescription, Command, CompositeId, CompositeShot, Event, MediaAsset,
        MediaSourceFingerprint, Query, QueryResult, apply_batch,
    };
    use kinewright_project::operation_actor::Core;

    use super::*;

    const TICK: AssetId = AssetId(9);

    fn rate(numerator: u32, denominator: u32) -> Rational {
        Rational::new(numerator, denominator).unwrap()
    }

    /// A project holding one audio file of `frames` at 30 fps, 1,600 samples each.
    fn project(fps: Rational, frames: i64) -> Document {
        Document {
            fps,
            media_pool: vec![MediaAsset {
                id: TICK,
                path: "tick.wav".into(),
                remote_locator: None,
                name: "tick.wav".to_owned(),
                duration: TimeCode(frames),
                fps: rate(30, 1),
                kind: MediaKind::Audio,
                resolution: None,
                source_fingerprint: MediaSourceFingerprint::unknown(),
                color_description: ColorDescription::unknown(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            ..Document::default()
        }
    }

    fn cue(target: i64, impact_sample: u64) -> Cue {
        Cue {
            asset: TICK,
            target: TimeCode(target),
            impact_sample,
            gain_tenth_db: -140,
            fade_out_frames: TimeCode(3),
            track: None,
        }
    }

    fn lane(id: u64, kind: TrackKind, name: &str) -> Operation {
        Operation::AddTrack {
            track: Track {
                id: TrackId(id),
                kind,
                name: Some(name.to_owned()),
                sync_lock: true,
                clips: Vec::new(),
            },
        }
    }

    fn tick_at(track: u64, at: i64) -> Operation {
        Operation::AddClip {
            track: TrackId(track),
            asset: TICK,
            at: TimeCode(at),
            source: TimeCode(0)..TimeCode(10),
        }
    }

    #[test]
    fn the_nearest_start_reports_how_late_or_early_the_impact_is() {
        for (fps, impact, at, error) in [
            (rate(30, 1), 0, 252, 0),
            (rate(30, 1), 3_200, 250, 0),
            (rate(30, 1), 2_304, 251, 704),
            (rate(30, 1), 2_500, 250, -700),
            (rate(30, 1), 2_400, 251, 800),
            (rate(24, 1), 8_000, 248, 0),
            (rate(24, 1), 2_304, 251, 304),
            (rate(24, 1), 3_100, 250, -900),
            (rate(30_000, 1_001), 0, 252, 0),
            (rate(30_000, 1_001), 3_200, 250, -3),
            (rate(30_000, 1_001), 2_304, 251, 702),
        ] {
            let plan = plan(&project(fps, 10), cue(252, impact)).unwrap();
            assert_eq!(
                (plan.at, plan.alignment_error_samples),
                (TimeCode(at), error),
                "{fps:?} {impact}"
            );
        }
    }

    #[test]
    fn the_whole_file_goes_on_a_new_lane_in_one_undo() {
        let mut document = project(rate(30, 1), 10);
        lane(4, TrackKind::Audio, "Music")
            .apply(&mut document)
            .unwrap();
        let plan = plan(&document, cue(252, 3_200)).unwrap();
        assert!(plan.creates_track);
        assert_eq!(plan.track, TrackId(5));
        assert_eq!(
            plan.operations,
            [
                lane(5, TrackKind::Audio, "SFX"),
                tick_at(5, 250),
                Operation::SetClipAudio {
                    clip: ClipId(1),
                    gain_tenth_db: -140,
                    fade_in_frames: TimeCode(0),
                    fade_out_frames: TimeCode(3),
                },
            ]
        );

        let core = Core::for_test(document.clone()).unwrap();
        let read = || match core.request(Command::Query(Query::Document)).unwrap() {
            Event::QueryResult(QueryResult::Document(document)) => document,
            event => panic!("unexpected event: {event:?}"),
        };
        core.request(Command::DoBatch(plan.operations)).unwrap();
        assert_eq!(read().duration, TimeCode(260));
        core.request(Command::Undo).unwrap();
        assert_eq!(*read(), document);
    }

    #[test]
    fn only_a_free_unmuted_sfx_lane_is_reused() {
        let mut document = project(rate(30, 1), 10);
        apply_batch(
            &mut document,
            &[
                lane(1, TrackKind::Video, "SFX"),
                lane(2, TrackKind::Audio, "SFX"),
                lane(3, TrackKind::Audio, "SFX"),
                Operation::SetTrackMix {
                    track: TrackId(2),
                    gain_tenth_db: 0,
                    pan_percent: 0,
                    mute: true,
                    solo: false,
                },
                tick_at(3, 240),
                tick_at(3, 260),
            ],
        )
        .unwrap();

        // Frames 250 to 260 fit exactly between the two clips.
        let fits = plan(&document, cue(252, 3_200)).unwrap();
        assert_eq!((fits.track, fits.creates_track), (TrackId(3), false));
        assert_eq!(fits.operations.len(), 2);
        for target in [251, 253] {
            let busy = plan(&document, cue(target, 3_200)).unwrap();
            assert_eq!((busy.track, busy.creates_track), (TrackId(4), true));
        }

        let on = |track| {
            let track = Some(TrackId(track));
            plan(
                &document,
                Cue {
                    track,
                    ..cue(253, 3_200)
                },
            )
        };
        assert!(on(2).unwrap_err().contains("audible"));
        assert!(on(3).unwrap_err().contains("overlaps"));
        assert!(on(1).unwrap_err().contains("cannot be placed"));
        assert!(on(8).unwrap_err().contains("does not exist"));
        Operation::SetTrackMix {
            track: TrackId(2),
            gain_tenth_db: 0,
            pan_percent: 0,
            mute: false,
            solo: true,
        }
        .apply(&mut document)
        .unwrap();
        assert_eq!(plan(&document, cue(252, 0)).unwrap().track, TrackId(2));
        assert!(plan(&document, cue(0, 0)).is_ok());
        tick_at(2, 0).apply(&mut document).unwrap();
        assert!(plan(&document, cue(0, 0)).unwrap_err().contains("solo"));
    }

    fn measured(document: &Document) -> Recording {
        Recording {
            asset: document.asset(TICK).unwrap().clone(),
            stream: 0,
            samples: 16_013,
        }
    }

    #[test]
    fn exact_start_can_share_both_edge_frames_but_no_samples() {
        let mut doc = project(rate(30, 1), 10);
        let recording = measured(&doc);
        let neighbor = |at| Operation::AddSampleAudio {
            track: TrackId(1),
            asset: TICK,
            at,
            source: 0..100,
            decoded_frames: recording.samples(),
        };
        apply_batch(
            &mut doc,
            &[
                lane(1, TrackKind::Audio, "SFX"),
                neighbor(13_596),
                neighbor(29_709),
            ],
        )
        .unwrap();
        let exact = |impact, track| {
            plan_exact(
                &doc,
                Cue {
                    track,
                    fade_out_frames: TimeCode::ZERO,
                    ..cue(10, impact)
                },
                &recording,
                0,
            )
        };
        let fit = exact(2_304, None).unwrap();
        assert!(!fit.creates_track);
        assert_eq!(fit.track, TrackId(1));
        assert_eq!(fit.at_sample, Some(13_696));
        for impact in [2_303, 2_305] {
            assert!(exact(impact, None).unwrap().creates_track);
            assert!(exact(impact, Some(TrackId(1))).is_err());
        }
        apply_batch(&mut doc, &fit.operations).unwrap();
        assert_eq!(doc.tracks[0].clips.len(), 3);
    }

    #[test]
    fn exact_placement_checks_recording_identity_and_each_sample_boundary() {
        let mut doc = project(rate(30_000, 1_001), 10);
        let recording = measured(&doc);
        let exact = |target, impact| Cue {
            fade_out_frames: TimeCode::ZERO,
            ..cue(target, impact)
        };
        let tail = plan_exact(&doc, exact(252, 16_012), &recording, 0).unwrap();
        assert_eq!(tail.at_sample.unwrap() + 16_012, 403_603);
        for (target, impact, fade) in [
            (0, 1, 0),
            (-1, 0, 0),
            (i64::MAX, 0, 0),
            (252, 16_013, 0),
            (252, 0, 16_014),
        ] {
            assert!(plan_exact(&doc, exact(target, impact), &recording, fade).is_err());
        }
        assert!(plan_exact(&doc, cue(252, 0), &recording, 0).is_err());
        doc.media_pool[0].path = "another.wav".into();
        assert!(plan_exact(&doc, exact(252, 0), &recording, 0).is_err());
    }

    #[test]
    fn ids_are_unused_by_every_timeline() {
        let mut inside = project(rate(30, 1), 10);
        apply_batch(
            &mut inside,
            &[lane(7, TrackKind::Audio, "SFX"), tick_at(7, 0)],
        )
        .unwrap();
        let mut document = project(rate(24, 1), 10);
        document.composites = vec![CompositeShot {
            id: CompositeId(1),
            name: "Card".to_owned(),
            template_fields: kinewright_core::TemplateFields::All,
            tracks: inside.tracks,
            markers: Vec::new(),
            audio_mix: inside.audio_mix,
            fps: inside.fps,
            resolution: inside.resolution,
            duration: inside.duration,
        }];

        let main = plan(&document, cue(252, 8_000)).unwrap();
        assert_eq!((main.track, main.at), (TrackId(8), TimeCode(248)));
        assert!(matches!(
            main.operations[2],
            Operation::SetClipAudio {
                clip: ClipId(2),
                ..
            }
        ));
        // Open at the shot, its own frame rate and lane are used.
        let shot = document.opened_at(CompositeId(1)).unwrap();
        let shot = plan(&shot, cue(252, 3_200)).unwrap();
        assert_eq!((shot.track, shot.at), (TrackId(7), TimeCode(250)));
    }

    #[test]
    fn sounds_that_do_not_fit_are_refused() {
        let document = project(rate(30, 1), 10);
        let refusal = |cue| plan(&document, cue).unwrap_err();

        for impact in [1_601, 2_400] {
            let first = plan(&document, cue(1, impact)).unwrap();
            assert_eq!(first.at, TimeCode::ZERO);
            assert_eq!(
                first.alignment_error_samples,
                i64::try_from(impact - 1_600).unwrap()
            );
        }
        assert!(refusal(cue(1, 2_401)).contains("before frame 0"));
        assert!(refusal(cue(1, 3_200)).contains("before frame 0"));

        assert!(plan(&document, cue(252, 15_999)).is_ok());
        assert!(refusal(cue(252, 16_000)).contains("past the end of asset"));
        assert!(refusal(cue(252, u64::MAX)).contains("past the end of asset"));
        // 9 source frames are 14,400 samples, but 7 frames at 24 fps are 14,000.
        let cut = plan(&project(rate(24, 1), 9), cue(252, 14_100)).unwrap_err();
        assert!(cut.contains("7-frame clip"), "{cut}");

        for target in [-1, i64::MIN, i64::MAX] {
            assert!(refusal(cue(target, 0)).contains("outside the timeline"));
        }
        for gain_tenth_db in [-601, 121] {
            let loud = Cue {
                gain_tenth_db,
                ..cue(252, 0)
            };
            assert!(refusal(loud).contains("audio gain"));
        }
        for (frames, reason) in [(11, "exceeding clip duration"), (-1, "fade-out")] {
            let faded = Cue {
                fade_out_frames: TimeCode(frames),
                ..cue(252, 0)
            };
            assert!(refusal(faded).contains(reason));
        }
        let missing = Cue {
            asset: AssetId(1),
            ..cue(252, 0)
        };
        assert!(refusal(missing).contains("does not exist"));
        let mut video = document.clone();
        video.media_pool[0].kind = MediaKind::AudioVideo;
        assert!(
            plan(&video, cue(252, 0))
                .unwrap_err()
                .contains("audio-only")
        );
    }
}
