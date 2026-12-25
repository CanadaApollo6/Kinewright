//! Generated recordings of one event by several cameras, for sync and
//! multicam tests. Every camera frame carries its own number as a row of
//! light and dark blocks, so a rendered picture says which frame it is.

use std::f64::consts::TAU;

use kinewright_core::Rational;

use crate::test_support::GeneratedMedia;

/// The sound of one event, as syllables in time.
pub(crate) struct Event {
    syllables: Vec<Syllable>,
    noise: u64,
}

struct Syllable {
    start: f64,
    length: f64,
    pitch: f64,
    /// Loudness of the harmonics near each formant.
    formants: [(f64, f64); 3],
    level: f64,
}

/// One microphone at the event.
#[derive(Clone)]
pub(crate) struct Recorder {
    /// Seconds into the event when it starts.
    pub(crate) start: f64,
    pub(crate) length: f64,
    /// Seconds that sound takes to reach it.
    pub(crate) delay: f64,
    level: f64,
    noise: f64,
    clock: f64,
}

impl Recorder {
    pub(crate) const fn new(start: f64, length: f64) -> Self {
        Self {
            start,
            length,
            delay: 0.0,
            level: 0.5,
            noise: 0.002,
            clock: 1.0,
        }
    }

    pub(crate) const fn far(mut self, delay: f64) -> Self {
        self.delay = delay;
        self
    }

    pub(crate) const fn quiet(mut self, level: f64) -> Self {
        self.level = level;
        self
    }

    pub(crate) const fn noisy(mut self, noise: f64) -> Self {
        self.noise = noise;
        self
    }

    /// Run the recorder's clock at this many times the true rate.
    pub(crate) const fn clock(mut self, clock: f64) -> Self {
        self.clock = clock;
        self
    }
}

/// A small fixed random sequence, so every run hears the same event.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        #[allow(clippy::cast_precision_loss, reason = "32 random bits")]
        let value = (self.0 >> 32) as f64 / f64::from(u32::MAX);
        value
    }

    fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.roll()
    }
}

impl Event {
    /// Speech-like sound: syllables in phrases, with pauses between.
    pub(crate) fn talk(seed: u64, seconds: f64) -> Self {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ (seed + 1).wrapping_mul(0x1234_5678_9ABC_DEF1));
        for _ in 0..8 {
            dice.roll();
        }
        let mut syllables = Vec::new();
        let mut at = 0.1;
        while at < seconds {
            // Four to twelve syllables.
            let phrase = 4.0 + (dice.roll() * 9.0).floor();
            for _ in (0..12_u32).take_while(|said| f64::from(*said) < phrase) {
                let length = dice.between(0.07, 0.28);
                syllables.push(Syllable {
                    start: at,
                    length,
                    pitch: dice.between(95.0, 230.0),
                    formants: [
                        (dice.between(280.0, 850.0), 1.0),
                        (dice.between(900.0, 2_200.0), dice.between(0.2, 0.7)),
                        (dice.between(2_300.0, 3_400.0), dice.between(0.05, 0.4)),
                    ],
                    level: dice.between(0.3, 1.0),
                });
                at += length + dice.between(0.01, 0.12);
            }
            at += dice.between(0.25, 1.3);
        }
        Self {
            syllables,
            noise: seed,
        }
    }

    /// What a microphone at the event records, as mono samples.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "sample positions in a short fixture"
    )]
    pub(crate) fn recorded_by(&self, recorder: &Recorder, rate: u32) -> Vec<f32> {
        let rate = f64::from(rate);
        // A clock running fast lays down more samples for the same moment.
        let per_second = rate * recorder.clock;
        let mut samples = vec![0.0_f64; (recorder.length * rate).round() as usize];
        for syllable in &self.syllables {
            let from = syllable.start + recorder.delay - recorder.start;
            let first = (from * per_second).ceil().max(0.0) as usize;
            let last = ((from + syllable.length) * per_second).max(0.0) as usize;
            for index in first..last.min(samples.len()) {
                let into = index as f64 / per_second - from;
                samples[index] += syllable.sound(into, rate / 2.0) * recorder.level;
            }
        }
        let mut dice = Dice(
            self.noise.wrapping_mul(977) + recorder.start.to_bits() + recorder.length.to_bits(),
        );
        samples
            .into_iter()
            .map(|sample| {
                let hiss = dice.between(-recorder.noise, recorder.noise);
                (sample + hiss).clamp(-1.0, 1.0) as f32
            })
            .collect()
    }
}

impl Syllable {
    fn sound(&self, into: f64, limit: f64) -> f64 {
        let rise = (into / 0.012).min(1.0);
        let fall = ((self.length - into) / 0.05).clamp(0.0, 1.0);
        self.formants
            .iter()
            .map(|(centre, level)| {
                let harmonic = (centre / self.pitch).round().max(1.0) * self.pitch;
                if harmonic >= limit {
                    0.0
                } else {
                    level * (TAU * harmonic * into).sin()
                }
            })
            .sum::<f64>()
            * rise
            * fall
            * self.level
            * 0.4
    }
}

pub(crate) const COUNTER_SIZE: (u32, u32) = (192, 64);
const COUNTER_BITS: u32 = 12;

/// Write one camera's recording: numbered pictures at `fps` and what its
/// microphone heard. `shade` tints the lower half so cameras can be told apart.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "frame counts in a short fixture"
)]
pub(crate) fn camera(
    label: &str,
    event: &Event,
    recorder: &Recorder,
    fps: Rational,
    shade: u8,
) -> GeneratedMedia {
    let rate = f64::from(fps.numerator()) / f64::from(fps.denominator());
    let frames = (recorder.length * rate).round() as u32;
    let mut pictures = Vec::new();
    for frame in 0..frames {
        for row in 0..COUNTER_SIZE.1 {
            for column in 0..COUNTER_SIZE.0 {
                let bit = column * COUNTER_BITS / COUNTER_SIZE.0;
                let lit = frame >> (COUNTER_BITS - 1 - bit) & 1 == 1;
                pictures.push(match (row < COUNTER_SIZE.1 / 2, lit) {
                    (true, true) => 235,
                    (true, false) => 16,
                    (false, _) => shade,
                });
            }
        }
        pictures.resize(
            pictures.len() + (COUNTER_SIZE.0 * COUNTER_SIZE.1 / 2) as usize,
            128,
        );
    }
    let pictures = GeneratedMedia::from_bytes(label, "yuv", &pictures);
    let sound = sound(label, event, recorder);
    let (pictures, sound) = (
        pictures.path().to_string_lossy().into_owned(),
        sound.path().to_string_lossy().into_owned(),
    );
    let size = format!("{}x{}", COUNTER_SIZE.0, COUNTER_SIZE.1);
    let rate = format!("{}/{}", fps.numerator(), fps.denominator());
    GeneratedMedia::ffmpeg(
        label,
        &[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s",
            &size,
            "-r",
            &rate,
            "-i",
            &pictures,
            "-i",
            &sound,
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-crf",
            "12",
            "-g",
            "24",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-vf",
            "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ],
        "mp4",
    )
}

/// Write what one microphone heard as a WAV file.
pub(crate) fn sound(label: &str, event: &Event, recorder: &Recorder) -> GeneratedMedia {
    let samples = event.recorded_by(recorder, 48_000);
    let bytes = crate::audio::pcm16_wav(&samples, 48_000, 1).unwrap();
    GeneratedMedia::from_bytes(label, "wav", &bytes)
}

/// Read the frame number out of a rendered RGBA picture of any size.
pub(crate) fn counter(width: u32, height: u32, rgba: &[u8]) -> u32 {
    let light = |bit: u32| {
        let column = (2 * bit + 1) * width / (2 * COUNTER_BITS);
        let at = ((height / 4) * width + column) as usize * 4;
        rgba[at] > 127
    };
    (0..COUNTER_BITS).fold(0, |value, bit| value << 1 | u32::from(light(bit)))
}
