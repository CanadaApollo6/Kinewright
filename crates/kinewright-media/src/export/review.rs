//! Read-only review. Use the playback seek mixer and the delivery encoder,
//! without a project mutation, output path, queued job or persisted artifact.
use super::{
    AUDIO_CHANNELS, AUDIO_RATE, AudioMixer, DeliveryEncodeDepth, DeliveryProfile, Document,
    ExportCancellation, ExportChecks, ExportSource, GpuContext, MediaError, TimeCode,
    VideoPacketDuration, backend, encode_document, ffmpeg, frame_to_samples, owned::BoundedStage,
};
use kinewright_core::{ReviewFormat, ReviewMedia};
use rustix::fs::{MemfdFlags, memfd_create};
use std::{
    cell::Cell,
    fs::File,
    io::{Read, Seek},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_MP4_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn oversize() -> MediaError {
    MediaError::Backend("review exceeds 2 MiB, request a shorter range".into())
}

// Fit landscape and portrait into the same pixel budget. Round down to
// even dimensions for 4:2:0. Never stretch a vertical clip into landscape.
fn resolution((w, h): (u32, u32)) -> Result<(u32, u32), MediaError> {
    if w == 0 || h == 0 {
        return Err(MediaError::Backend("invalid review resolution".into()));
    }
    let long = w.max(h);
    let scaled = |side: u32| {
        let pixels = u64::from(side) * u64::from(long.min(640)) / u64::from(long);
        u32::try_from(pixels).unwrap_or(640).max(2) & !1
    };
    Ok((scaled(w), scaled(h)))
}

fn sample_count(document: &Document, range: &Range<TimeCode>) -> u64 {
    let at = |frame| frame_to_samples(frame, AUDIO_RATE, document.fps);
    document
        .timeline()
        .audio_end(range.end, AUDIO_RATE)
        .saturating_sub(at(range.start))
}

// Use the same absolute sample boundaries as the mixer. At 30000/1001 fps,
// 48 kHz alternates between 1601 and 1602 samples per picture frame.
fn frame_peaks(
    document: &Document,
    range: &Range<TimeCode>,
    samples: &[f32],
) -> Result<Vec<i16>, MediaError> {
    let mut remaining = samples;
    (range.start.0..range.end.0)
        .map(|at| {
            let len = sample_count(document, &(TimeCode(at)..TimeCode(at + 1)))
                * u64::from(AUDIO_CHANNELS);
            let (frame, rest) = usize::try_from(len)
                .ok()
                .and_then(|n| remaining.split_at_checked(n))
                .ok_or_else(|| MediaError::Backend("frame peak exceeds review mix".into()))?;
            remaining = rest;
            let peak = frame
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            #[allow(
                clippy::cast_possible_truncation,
                reason = "rounded dBFS of a finite f32 with a -120 dB floor fits i16"
            )]
            let dbfs = crate::audio::amplitude_db(peak).round() as i16;
            Ok(dbfs)
        })
        .collect()
}

pub(super) fn mix(
    document: &Document,
    range: Range<TimeCode>,
    checks: &ExportChecks<'_>,
) -> Result<Vec<f32>, MediaError> {
    let expected = sample_count(document, &range) * u64::from(AUDIO_CHANNELS);
    let mut mixer =
        AudioMixer::for_range(document, range, AUDIO_RATE, AUDIO_CHANNELS, checks.inputs)?;
    let mut samples = Vec::new();
    while let Some(chunk) = mixer.next_chunk()? {
        checks.check()?;
        samples.extend_from_slice(&chunk);
    }
    if expected == 0 || samples.len() as u64 != expected {
        return Err(MediaError::Backend(
            "review mix did not cover its requested interval".into(),
        ));
    }
    Ok(samples)
}

fn audio_review(
    document: &Document,
    range: Range<TimeCode>,
    checks: &ExportChecks<'_>,
) -> Result<ReviewMedia, MediaError> {
    let samples = mix(document, range.clone(), checks)?;
    Ok(ReviewMedia {
        frame_peak_dbfs: Some(frame_peaks(document, &range, &samples)?),
        bytes: crate::audio::pcm16_wav(&samples, AUDIO_RATE, AUDIO_CHANNELS)?,
        resolution: None,
        sample_frames: sample_count(document, &range),
    })
}

pub(crate) fn review_range(
    document: &Document,
    range: Range<TimeCode>,
    format: ReviewFormat,
    gpu: GpuContext,
    source: ExportSource<'_>,
) -> Result<ReviewMedia, MediaError> {
    let sample_frames = sample_count(document, &range);
    let mut settings = DeliveryProfile::SourceMaster.export_settings(
        document,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::for_agent_request(),
    );
    settings.resolution = resolution(document.resolution)?;
    settings.fps = document.fps;
    settings.video_bitrate = 1_200_000;
    settings.audio_bitrate = 128_000;
    settings.loudness_normalization = None;
    let checks = ExportChecks {
        settings: &settings,
        inputs: match source {
            ExportSource::Owned(inputs) => Some(inputs.as_ref()),
            ExportSource::Legacy(_) => None,
        },
        packet_bytes_left: Cell::new(Some(MAX_MP4_BYTES)),
        review: Some(range.clone()),
    };
    checks.check()?;
    if format == ReviewFormat::FramesAndAudio {
        return audio_review(document, range, &checks);
    }

    // MP4 needs a seekable writer to finalize its index. Limit coded packets
    // before interleaving and also bound the actual file including headers.
    let mut file =
        File::from(memfd_create("kinewright-review", MemfdFlags::CLOEXEC).map_err(backend)?);
    let exceeded = Arc::new(AtomicBool::new(false));
    let writer = BoundedStage {
        file: file.try_clone().map_err(backend)?,
        limit: MAX_MP4_BYTES,
        exceeded_limit: Arc::clone(&exceeded),
    };
    let (progress, _) = crossbeam_channel::unbounded();
    let encoded = encode_document(
        document,
        &checks,
        &progress,
        gpu,
        source,
        VideoPacketDuration::OneFrame,
        || {
            let io = ffmpeg::format::context::StreamIo::from_write_seek(writer).map_err(backend)?;
            ffmpeg::format::output_to_stream(io, None, Some("mp4")).map_err(backend)
        },
    );
    if exceeded.load(Ordering::Relaxed) {
        return Err(oversize());
    }
    encoded?;
    super::output::check_staged(file.try_clone().map_err(backend)?, &settings)?;
    file.rewind().map_err(backend)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(backend)?;
    Ok(ReviewMedia {
        bytes,
        resolution: Some(settings.resolution),
        frame_peak_dbfs: None,
        sample_frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_follow_fractional_frame_edges_from_a_nonzero_in_point() {
        let document = Document {
            fps: kinewright_core::Rational::new(30_000, 1_001).unwrap(),
            ..Document::default()
        };
        // Absolute edges are 1601, 3203, 4804, 6406. These right-channel
        // impulses touch the last sample of frame 1 and first of frame 3.
        let mut samples = vec![0.0; 2 * (6406 - 1601)];
        samples[2 * (3202 - 1601) + 1] = -0.5;
        samples[2 * (4804 - 1601) + 1] = 1.0;
        assert_eq!(
            frame_peaks(&document, &(TimeCode(1)..TimeCode(4)), &samples).unwrap(),
            [-6, -120, 0]
        );
    }

    #[test]
    fn sample_edits_review_and_delivery_from_frame_two_to_five() {
        use crate::test_support::{GeneratedMedia, wav_f32};
        use kinewright_core::{AssetId, Operation, Rational, TrackId};
        crate::initialize_ffmpeg().unwrap();
        let mut pcm = vec![0.0; 8009 * 2];
        for (frame, value) in [(3202, 0.25), (3203, 0.5), (8007, -0.5), (8008, 0.25)] {
            pcm[2 * frame..2 * frame + 2].copy_from_slice(&[value, -value]);
        }
        let media = GeneratedMedia::from_bytes(
            "review-edges",
            "wav",
            &wav_f32(&pcm, AUDIO_RATE, AUDIO_CHANNELS),
        );
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../kinewright-core/tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let mut doc: Document =
            serde_json::from_value(cases["AddSampleAudio"]["document"].clone()).unwrap();
        doc.fps = Rational::new(30_000, 1001).unwrap();
        doc.media_pool[0].fps = Rational::new(25, 1).unwrap();
        doc.media_pool[0].path = media.path().to_owned();
        Operation::AddSampleAudio {
            track: TrackId(1),
            asset: AssetId(1),
            at: 3202,
            source: 3202..8009,
            decoded_frames: 8009,
        }
        .apply(&mut doc)
        .unwrap();
        let range = TimeCode(2)..TimeCode(5);
        let settings = DeliveryProfile::SourceMaster.export_settings(
            &doc,
            DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        );
        let output = audio_review(&doc, range.clone(), &ExportChecks::legacy(&settings)).unwrap();
        assert_eq!(output.sample_frames, 4805);
        assert_eq!(output.frame_peak_dbfs.unwrap(), [-6, -120, -6]);
        let stems = crate::export::mix_audio_stems(&doc, range, &settings).unwrap();
        assert_eq!(stems.master.len(), 9610);
        assert_eq!(stems.master, pcm[2 * 3203..2 * 8008]);
        let wav = GeneratedMedia::from_bytes("review-output", "wav", &output.bytes);
        assert_eq!(
            crate::decoded_audio_frames(wav.path(), &settings.cancellation).unwrap(),
            4805
        );
        let rendered = crate::audio::decode_audio_samples_with_source(
            wav.path(),
            0..4805,
            true,
            AUDIO_RATE,
            AUDIO_CHANNELS,
            &settings.cancellation,
            None,
        )
        .unwrap();
        for (actual, expected) in rendered.iter().zip(stems.master) {
            assert!((actual - expected).abs() <= 1.0 / 32768.0);
        }
    }
}
