//! Optional background noise reduction for a new voice take. It cannot separate speakers.

use std::{
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use kinewright_core::MediaError;

mod deep_filter;
#[cfg(test)]
mod tests;

const HOP: usize = 480;
const RATE: usize = 48_000;

fn check(stop: &AtomicBool) -> Result<(), MediaError> {
    if stop.load(Ordering::Relaxed) {
        return Err(MediaError::Cancelled);
    }
    Ok(())
}

fn error(reason: impl std::fmt::Display) -> MediaError {
    MediaError::Backend(format!("voice isolation: {reason}"))
}

/// Return the selected frames of interleaved 48 kHz stereo PCM. Call on a worker.
/// Include up to two seconds before and 100 ms after the selection as real context.
/// A zero mix bypasses the model. Try 50% for a noisy mono recording.
///
/// Supply the explicitly chosen `DeepFilterNet` 0.5.6 Linux x86-64 musl executable
/// with its bundled model. Never take this path from project content.
///
/// # Errors
/// Returns [`MediaError::Cancelled`] on stop. Rejects malformed or nonfinite PCM,
/// empty selections, more than 30 seconds, or a mix above 100%. A nonzero mix
/// needs at least 100 ms, full-scale or quieter input, the pinned executable,
/// and working Bubblewrap isolation. Refuses clipping and invalid model output.
pub fn isolate(
    model: &Path,
    stereo: &[f32],
    selection: Range<usize>,
    mix_percent: u8,
    stop: &AtomicBool,
) -> Result<Vec<f32>, MediaError> {
    check(stop)?;
    let frames = stereo.len() / 2;
    if !stereo.len().is_multiple_of(2)
        || selection.is_empty()
        || selection.end > frames
        || selection.len() > 30 * RATE
        || selection.start > 2 * RATE
        || frames - selection.end > RATE / 10
    {
        return Err(error("invalid stereo selection or context"));
    }
    if mix_percent > 100 {
        return Err(error("mix must be between 0 and 100%"));
    }
    for chunk in stereo.chunks(16384) {
        check(stop)?;
        if chunk
            .iter()
            .any(|x| !x.is_finite() || (mix_percent != 0 && x.abs() > 1.0))
        {
            return Err(error("invalid PCM level"));
        }
    }
    if mix_percent == 0 {
        return Ok(stereo[2 * selection.start..2 * selection.end].to_vec());
    }
    if selection.len() < RATE / 10 {
        return Err(error("select at least 100 ms of speech"));
    }
    let mut executable = deep_filter::snapshot(model, stop)?;
    process(stereo, selection, mix_percent, stop, |mono| {
        deep_filter::run(&mut executable, mono, stop)
    })
}

fn process(
    stereo: &[f32],
    selection: Range<usize>,
    mix_percent: u8,
    stop: &AtomicBool,
    mut render: impl FnMut(&[f32]) -> Result<Vec<f32>, MediaError>,
) -> Result<Vec<f32>, MediaError> {
    let frames = stereo.as_chunks::<2>().0;
    let dual_mono = frames.iter().all(|[l, r]| l.to_bits() == r.to_bits());
    let mut output = stereo[2 * selection.start..2 * selection.end].to_vec();
    // With -D, zero padding can silence the last three hops. Reserve one
    // more hop for a partial block, counting real postroll toward this guard.
    let guard = (4 * HOP).saturating_sub(frames.len() - selection.end);
    let exit = selection.len() - 1 - guard;
    let channels = if dual_mono { 1 } else { 2 };
    for channel in 0..channels {
        check(stop)?;
        let mut mono: Vec<_> = frames.iter().map(|frame| frame[channel]).collect();
        let peak = mono.iter().fold(0.0_f32, |p, sample| p.max(sample.abs()));
        let gain = (0.5 / peak).min(64.0);
        for sample in &mut mono {
            *sample *= gain;
        }
        check(stop)?;
        let wet = render(&mono)?;
        check(stop)?;
        for (i, frame) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let ramp = i.min(exit.saturating_sub(i)).min(HOP);
            let fade = f32::from(u16::try_from(ramp).map_err(error)?) / 480.0;
            let mix = f32::from(mix_percent) * 0.01 * fade;
            let dry = frame[channel];
            let sample = dry + mix * (wet[selection.start + i] / gain - dry);
            if !(-1.0..=1.0).contains(&sample) {
                return Err(error("processed sample would clip"));
            }
            frame[channel] = sample;
            if dual_mono {
                frame[1] = sample;
            }
        }
    }
    check(stop)?;
    Ok(output)
}
