//! Exact edits never infer a source boundary from a picture frame.
use super::{find_clip, validate_track_compatibility};
use crate::{
    AUDIO_EDIT_RATE, AssetId, AudioEdit, Clip, ClipContent, ClipId, Document, OpError, Rational,
    SampleAudio, SampleEnvelope, TimeCode, Timeline, Track, TrackId, TrackKind, frame_to_samples,
    frames_covering_samples, sample_audio::invalid,
};
use std::ops::Range;

pub(super) fn validate(
    timeline: Timeline<'_>,
    track: &Track,
    clip: &Clip,
    audio: &SampleAudio,
) -> Result<(), OpError> {
    let asset = timeline
        .project
        .asset(clip.asset)
        .ok_or(OpError::MissingAsset(clip.asset))?;
    validate_track_compatibility(asset, track)?;
    if track.kind != TrackKind::Audio || !clip.plays_in_real_time() {
        return Err(invalid(
            clip.id,
            "sample edits need a real-time recording on an audio track",
        ));
    }
    if clip.transition_in.is_some()
        || clip.enabled_curve.is_some()
        || clip.audio_gain_curve.is_some()
        || clip.audio_fade_in_frames != TimeCode::ZERO
        || clip.audio_fade_out_frames != TimeCode::ZERO
    {
        return Err(invalid(
            clip.id,
            "clear frame fades, transitions and frame automation before editing in samples",
        ));
    }
    let project = audio
        .project()
        .map_err(|_| invalid(clip.id, "check the sample range and decoded length"))?;
    if clip.timeline_start != audio.frames(timeline.fps)?.start
        || clip.source_range != frames_covering_samples(&audio.source, AUDIO_EDIT_RATE, asset.fps)
        || clip.source_range.is_empty()
        || frame_to_samples(clip.source_range.end, AUDIO_EDIT_RATE, asset.fps) < audio.source.end
    {
        return Err(invalid(
            clip.id,
            "the frame bounds disagree with the sample edit",
        ));
    }
    if let Some(repair) = audio.spectral_repair()
        && (repair.frames.is_empty()
            || repair.frames.end > audio.decoded_frames
            || repair.frames.end - repair.frames.start > 30 * u64::from(AUDIO_EDIT_RATE)
            || repair.band_hz.is_empty()
            || repair.band_hz.end > AUDIO_EDIT_RATE / 2
            || repair.attenuation_tenth_db > 1_200)
    {
        return Err(invalid(
            clip.id,
            "check the spectral repair range, band and attenuation",
        ));
    }
    if let Some(shape) = audio.envelope() {
        let fits = |start: u64, length| {
            start
                .checked_add(length)
                .is_some_and(|end| end <= shape.length)
        };
        // The envelope belongs to the original cut. A replacement recording
        // can be shorter, but its active window must still fit the envelope.
        if i64::try_from(shape.length).is_err()
            || !fits(shape.offset, project.end - project.start)
            || !fits(shape.fade_in, shape.fade_out)
            || shape.gain.windows(2).any(|keys| keys[0].at >= keys[1].at)
            || shape.gain.iter().any(|key| {
                key.at >= shape.length
                    || !(crate::CLIP_GAIN_MIN..=crate::CLIP_GAIN_MAX).contains(&key.tenth_db)
            })
        {
            return Err(invalid(
                clip.id,
                "check the fade lengths and sample gain keys",
            ));
        }
    }
    Ok(())
}

fn refresh(clip: &mut Clip, fps: Rational, source_fps: Rational) -> Result<(), OpError> {
    if let ClipContent::SampleAudio(audio) = &clip.content {
        clip.timeline_start = audio.frames(fps)?.start;
        clip.source_range = frames_covering_samples(&audio.source, AUDIO_EDIT_RATE, source_fps);
    }
    Ok(())
}

fn place(doc: &mut Document, track: TrackId, mut clip: Clip) -> Result<(), OpError> {
    let asset = doc
        .asset(clip.asset)
        .ok_or(OpError::MissingAsset(clip.asset))?;
    refresh(&mut clip, doc.fps, asset.fps)?;
    let target = doc
        .tracks
        .iter_mut()
        .find(|t| t.id == track)
        .ok_or(OpError::MissingTrack(track))?;
    target.clips.push(clip);
    target.clips.sort_by_key(Clip::placement_key);
    Ok(())
}

pub(super) fn add(
    doc: &mut Document,
    track: TrackId,
    asset: AssetId,
    at: u64,
    source: Range<u64>,
    decoded_frames: u64,
) -> Result<(), OpError> {
    let mut clip = Clip::showing(
        doc.next_clip_id()?,
        ClipContent::SampleAudio(SampleAudio {
            at,
            source,
            decoded_frames,
            settings: None,
        }),
        TimeCode::ZERO..TimeCode::ZERO,
        TimeCode::ZERO,
    );
    clip.asset = asset;
    place(doc, track, clip)
}

fn convert(doc: &Document, clip: &mut Clip, decoded_frames: u64) -> Result<(), OpError> {
    clip.require_frame_edit()?;
    let span = doc.timeline().audio_samples(clip)?;
    let length = span
        .project_end
        .checked_sub(span.project_start)
        .ok_or(OpError::TimeOverflow)?;
    let end = span
        .source_start
        .checked_add(length)
        .ok_or(OpError::TimeOverflow)?
        .min(span.source_end)
        .min(decoded_frames);
    clip.content = ClipContent::SampleAudio(SampleAudio {
        at: span.project_start,
        source: span.source_start..end,
        decoded_frames,
        settings: None,
    });
    Ok(())
}

fn trim(audio: &mut SampleAudio, source: Range<u64>) -> Result<(), OpError> {
    let shift = |at: u64| {
        u64::try_from(i128::from(at) + i128::from(source.start) - i128::from(audio.source.start))
            .map_err(|_| OpError::TimeOverflow)
    };
    audio.at = shift(audio.at)?;
    if let Some(shape) = audio
        .settings
        .as_deref_mut()
        .and_then(|settings| settings.envelope.as_mut())
    {
        shape.offset = shift(shape.offset)?;
    }
    audio.source = source;
    Ok(())
}

fn join(
    doc: &mut Document,
    track: usize,
    index: usize,
    left: &mut Clip,
    right: ClipId,
) -> Result<(), OpError> {
    let fail = || {
        invalid(
            right,
            "choose matching adjacent pieces of the same recording",
        )
    };
    let next = doc.tracks[track]
        .clips
        .get(index)
        .filter(|c| c.id == right)
        .ok_or_else(fail)?;
    let part = next.sample_audio().ok_or_else(fail)?;
    let mut expected = left.clone();
    expected.id = right;
    let ClipContent::SampleAudio(audio) = &mut expected.content else {
        return Err(fail());
    };
    if part.source.start != audio.source.end {
        return Err(fail());
    }
    trim(audio, part.source.clone())?;
    expected.timeline_start = next.timeline_start;
    expected.source_range = next.source_range.clone();
    if expected != *next {
        return Err(fail());
    }
    if let ClipContent::SampleAudio(audio) = &mut left.content {
        audio.source.end = part.source.end;
    }
    doc.tracks[track].clips.remove(index);
    Ok(())
}

pub(super) fn edit(doc: &mut Document, id: ClipId, edit: &AudioEdit) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, id)?;
    let mut target = doc.tracks[track].id;
    if doc.tracks[track].kind != TrackKind::Audio {
        return Err(invalid(id, "choose a recording on an audio track"));
    }
    let mut clip = doc.tracks[track].clips.remove(index);
    if let AudioEdit::Convert { decoded_frames } = *edit {
        convert(doc, &mut clip, decoded_frames)?;
        return place(doc, target, clip);
    }
    let ClipContent::SampleAudio(audio) = &mut clip.content else {
        return Err(invalid(id, "convert this recording to samples first"));
    };
    let length = audio.source.end - audio.source.start;
    match *edit {
        AudioEdit::Convert { .. } => unreachable!(),
        AudioEdit::ReplaceTake {
            asset,
            decoded_frames,
        } => {
            let take = doc.asset(asset).ok_or(OpError::MissingAsset(asset))?;
            if take.kind != crate::MediaKind::Audio {
                return Err(invalid(id, "choose an audio-only recording"));
            }
            if decoded_frames != length
                || (asset == clip.asset && decoded_frames != audio.decoded_frames)
            {
                return Err(invalid(id, "the replacement must match the cut length"));
            }
            if audio.spectral_repair().is_some() {
                return Err(invalid(
                    id,
                    "clear the spectral repair before replacing this recording",
                ));
            }
            clip.asset = asset;
            audio.source = 0..decoded_frames;
            audio.decoded_frames = decoded_frames;
        }
        AudioEdit::Move { track, at } => {
            target = track;
            audio.at = at;
        }
        AudioEdit::Slip { source_start } => {
            audio.source = source_start
                ..source_start
                    .checked_add(length)
                    .ok_or(OpError::TimeOverflow)?;
        }
        AudioEdit::Trim { ref source } => trim(audio, source.clone())?,
        AudioEdit::Split { at } => {
            if at <= audio.at || at >= audio.project()?.end {
                return Err(invalid(id, "cut inside this recording"));
            }
            let cut = audio.source.start + (at - audio.at);
            let end = audio.source.end;
            audio.source.end = cut;
            let mut right = clip.clone();
            // Keep the parent id allocated until the new id is chosen.
            place(doc, target, clip)?;
            right.id = doc.next_clip_id()?;
            if let ClipContent::SampleAudio(audio) = &mut right.content {
                trim(audio, cut..end)?;
            }
            return place(doc, target, right);
        }
        AudioEdit::Join { right } => join(doc, track, index, &mut clip, right)?,
        AudioEdit::SpectralRepair { ref repair } => {
            // A later trim, split or slip can hide a valid repair.
            if let Some(region) = repair
                && region.enabled
                && region.attenuation_tenth_db != 0
                && (region.frames.end <= audio.source.start
                    || region.frames.start >= audio.source.end)
            {
                return Err(invalid(id, "select sound inside this recording"));
            }
            audio.edit_settings(|settings| settings.repair.clone_from(repair));
        }
        AudioEdit::Shape {
            fade_in,
            fade_out,
            ref gain,
        } => {
            audio.edit_settings(|settings| {
                settings.envelope =
                    (fade_in != 0 || fade_out != 0 || !gain.is_empty()).then(|| SampleEnvelope {
                        offset: 0,
                        length,
                        fade_in,
                        fade_out,
                        gain: gain.clone(),
                    });
            });
        }
    }
    place(doc, target, clip)
}

pub(super) fn check_order(
    previous: &Clip,
    previous_end: TimeCode,
    clip: &Clip,
    track: TrackId,
    fps: Rational,
) -> Result<(), OpError> {
    let (mut unsorted, mut overlap) = (
        clip.timeline_start < previous.timeline_start,
        clip.timeline_start < previous_end,
    );
    if overlap && (previous.sample_audio().is_some() || clip.sample_audio().is_some()) {
        let sample = |at| frame_to_samples(at, AUDIO_EDIT_RATE, fps);
        let start = |c: &Clip| {
            c.sample_audio()
                .map_or_else(|| sample(c.timeline_start), |a| a.at)
        };
        unsorted = start(clip) < start(previous);
        let end = match previous.sample_audio() {
            Some(audio) => audio.project()?.end,
            None => sample(previous_end),
        };
        overlap = start(clip) < end;
    }
    if unsorted {
        return Err(OpError::ClipsUnsorted {
            track,
            previous: previous.id,
            next: clip.id,
        });
    }
    if overlap {
        return Err(OpError::ClipOverlap {
            track,
            clip: previous.id,
            with: clip.id,
        });
    }
    Ok(())
}
