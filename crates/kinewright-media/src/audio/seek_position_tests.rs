//! A read that starts in the middle of a file returns the samples that a read
//! from the start returns at the same place.
//!
//! The test encoder has no Opus, Vorbis or FLAC, so those files are stored,
//! each a few seconds of a rising tone from the system `FFmpeg` 9. The two
//! Opus files are plain libopus encodes whose packets were then stamped late
//! with the `setts` filter: 10 and 20 ms delays that last 4.8 seconds, plus
//! single late packets. That copies the recording this was found on, where the
//! delays lasted up to 3.5 seconds.
use super::*;
use crate::test_support::GeneratedMedia;

fn stored(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/seek")
        .join(name)
}

/// Six seconds in which no two moments sound alike.
fn encoded(rate: u32, arguments: &[&str], extension: &str) -> GeneratedMedia {
    let source =
        format!("aevalsrc=exprs=0.3*sin(2*PI*(150*t+220*t*t))+0.02*(random(0)-0.5):s={rate}:d=6");
    let mut all = vec!["-f", "lavfi", "-i", &source];
    all.extend(arguments);
    GeneratedMedia::ffmpeg("seek-position", &all, extension)
}

fn read(path: &Path, rate: u32, samples: std::ops::Range<u64>) -> Vec<f32> {
    let mut decoder = AudioDecoder::open(path, rate, 1, samples.start, samples.end).unwrap();
    let mut read = Vec::new();
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        read.extend(chunk);
    }
    read
}

/// Compare reads from many places with one read from the start.
fn assert_same_from_anywhere(path: &Path, tolerance: f32) {
    crate::initialize_ffmpeg().unwrap();
    for rate in [48_000, 44_100, 16_000] {
        let whole = read(path, rate, 0..u64::MAX);
        assert!(whole.iter().any(|sample| sample.abs() > 0.001));
        let length = whole.len() as u64;
        for start in (1..length).step_by(rate as usize * 7 / 16) {
            let end = length.min(start + u64::from(rate) / 2);
            let part = read(path, rate, start..end);
            let expected = &whole[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()];
            assert_eq!(part.len(), expected.len(), "{rate} Hz from {start}");
            let worst = (part.iter().zip(expected))
                .map(|(part, whole)| (part - whole).abs())
                .fold(0.0, f32::max);
            assert!(
                worst <= tolerance,
                "{}: {rate} Hz from {start} is off by {worst}",
                path.display()
            );
        }
    }
}

#[test]
fn opus_with_late_packets_reads_the_same_from_anywhere() {
    assert_same_from_anywhere(&stored("late-packets-opus-music.webm"), 0.0);
}

/// Opus's speech mode never quite forgets where it began, but what is left is
/// far below what 16-bit sound can hold.
#[test]
fn opus_speech_with_late_packets_is_in_the_same_place_from_anywhere() {
    assert_same_from_anywhere(&stored("late-packets-opus-speech.webm"), 1.0e-5);
}

#[test]
fn matroska_reads_the_same_from_anywhere() {
    assert_same_from_anywhere(&stored("vorbis.webm"), 0.0);
    let flac = stored("flac.flac");
    let flac = GeneratedMedia::ffmpeg(
        "seek-position",
        &["-i", flac.to_str().unwrap(), "-c", "copy"],
        "mkv",
    );
    assert_same_from_anywhere(flac.path(), 0.0);
    for codec in [
        &["-c:a", "pcm_s16le"][..],
        &["-c:a", "aac", "-aac_pns", "0"],
    ] {
        assert_same_from_anywhere(encoded(44_100, codec, "mkv").path(), 0.0);
    }
}

#[test]
fn other_containers_read_the_same_from_anywhere() {
    assert_same_from_anywhere(&stored("flac.flac"), 0.0);
    for (codec, extension) in [
        (&["-c:a", "pcm_s16le"][..], "wav"),
        (&["-c:a", "aac", "-aac_pns", "0"], "m4a"),
        (&["-c:a", "aac", "-aac_pns", "0"], "aac"),
    ] {
        assert_same_from_anywhere(encoded(44_100, codec, extension).path(), 0.0);
    }
}

/// The MP3 decoder rounds to 16 bits and carries each rounding error into the
/// next sample. Two reads were up to 1.4 steps apart, and 2.6 after resampling.
#[test]
fn mp3_reads_within_three_16_bit_steps_from_anywhere() {
    let step = 1.0 / 32_768.0;
    for (rate, extension) in [(44_100, "mp3"), (22_050, "mp3"), (44_100, "mkv")] {
        let mp3 = encoded(rate, &["-c:a", "libmp3lame"], extension);
        assert_same_from_anywhere(mp3.path(), 3.0 * step);
    }
}

pub(crate) fn with_hole(whole: &Path) -> GeneratedMedia {
    GeneratedMedia::ffmpeg(
        "seek-hole",
        &[
            "-i",
            whole.to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            "setts=ts=TS+gte(TS\\,2000)*1500",
        ],
        "mkv",
    )
}

/// A recording with a hole keeps its later sound where the picture is.
#[test]
fn sound_after_a_hole_is_placed_by_its_timestamp() {
    crate::initialize_ffmpeg().unwrap();
    let whole = encoded(48_000, &["-c:a", "pcm_s16le"], "mkv");
    let holed = with_hole(whole.path());
    let from = 5 * 48_000;
    let moved = read(holed.path(), 48_000, from..from + 4_800);
    let expected = read(whole.path(), 48_000, 0..u64::MAX);
    let hole = 1_500 * 48;
    // The container still rounds the stamp that places it to a millisecond.
    let place = (from - hole - 48..=from - hole + 48).find(|place| {
        let place = usize::try_from(*place).unwrap();
        expected[place..place + 4_800] == moved
    });
    assert!(place.is_some(), "the sound after the hole moved");
}

#[test]
fn a_replaced_file_is_counted_again() {
    let first = encoded(44_100, &["-c:a", "pcm_s16le"], "mkv");
    assert_same_from_anywhere(first.path(), 0.0);
    let second = encoded(44_100, &["-c:a", "aac", "-aac_pns", "0"], "mkv");
    std::fs::copy(second.path(), first.path()).unwrap();
    assert_same_from_anywhere(first.path(), 0.0);
}

/// The file with its packets copied into another container, some restamped.
fn copied(file: &Path, input: &[&str], output: &[&str], extension: &str) -> GeneratedMedia {
    let mut all = input.to_vec();
    all.extend(["-i", file.to_str().unwrap(), "-c", "copy"]);
    all.extend(output);
    GeneratedMedia::ffmpeg("seek-copy", &all, extension)
}

/// An edit list that starts more than a second into the coded sound says so as
/// codec delay, which a decoder would drop again after every seek.
#[test]
fn a_long_trim_at_the_start_reads_the_same_from_anywhere() {
    let sound = "aevalsrc=exprs=0.3*sin(2*PI*(150*t+220*t*t)):s=48000:d=8";
    let trimmed = GeneratedMedia::ffmpeg(
        "seek-trim",
        &[
            "-itsoffset",
            "-2.0",
            "-f",
            "lavfi",
            "-i",
            sound,
            "-c:a",
            "aac",
            "-aac_pns",
            "0",
        ],
        "mp4",
    );
    assert_same_from_anywhere(trimmed.path(), 0.0);
}

/// Copying a Matroska recording into an MP4 keeps its rounded stamps.
#[test]
fn an_mp4_copied_from_matroska_reads_the_same_from_anywhere() {
    for rate in [44_100, 48_000] {
        let recorded = encoded(rate, &["-c:a", "aac", "-aac_pns", "0"], "mkv");
        let mp4 = copied(recorded.path(), &[], &[], "mp4");
        assert_same_from_anywhere(mp4.path(), 0.0);
    }
    let late = stored("late-packets-opus-music.webm");
    assert_same_from_anywhere(copied(&late, &[], &[], "mp4").path(), 0.0);
}

/// Joining recordings leaves the padding of each one's last packet in the
/// middle, where the decoder drops it.
#[test]
fn joined_recordings_read_the_same_from_anywhere() {
    let part = stored("late-packets-opus-music.webm");
    let line = format!("file '{}'\n", part.display());
    let list = GeneratedMedia::from_bytes("seek-join", "txt", line.repeat(2).as_bytes());
    let joined = copied(list.path(), &["-f", "concat", "-safe", "0"], &[], "webm");
    assert_same_from_anywhere(joined.path(), 0.0);
}

/// Between these two rates the resampler repeats only once a second, so the
/// silence that lines it up is long and goes through in parts.
#[test]
fn a_rate_with_no_common_factor_reads_the_same_from_anywhere() {
    crate::initialize_ffmpeg().unwrap();
    let odd = encoded(95_999, &["-c:a", "pcm_s16le"], "wav");
    let whole = read(odd.path(), 48_000, 0..u64::MAX);
    for start in [100_001, 143_990, 200_003] {
        let part = read(odd.path(), 48_000, start..start + 4_800);
        let start = usize::try_from(start).unwrap();
        assert!(part == whole[start..start + 4_800], "from {start}");
    }
}

/// Eight-bit silence is the middle of its range. Silence of another value in
/// front of the first frame would ring in the resampler.
#[test]
fn eight_bit_sound_is_led_in_by_silence() {
    crate::initialize_ffmpeg().unwrap();
    let rate = 44_100_u32;
    let samples = vec![0x80_u8; 4 * 44_100];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + 4 * rate).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(rate.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend(b"\x01\0\x08\0data");
    wav.extend((4 * rate).to_le_bytes());
    wav.extend(samples);
    let quiet = GeneratedMedia::from_bytes("seek-quiet", "wav", &wav);
    let mut decoder = AudioDecoder::open(quiet.path(), 48_000, 1, 100_001, 110_000).unwrap();
    // Look at what the reader throws away before the place it was asked for.
    decoder.target_sample = 0;
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        assert!(chunk.iter().all(|sample| *sample == 0.0));
    }
}

#[test]
fn ambiguous_packet_positions_are_rejected() {
    crate::initialize_ffmpeg().unwrap();
    let sound = encoded(48_000, &["-c:a", "pcm_s16le"], "mkv");
    let repeated = copied(sound.path(), &[], &["-bsf:a", "setts=ts=0"], "mkv");
    let read = read_positioned_stereo(
        repeated.path(),
        None,
        0..144_000,
        &ExportCancellation::default(),
    );
    assert!(matches!(read, Err(MediaError::Backend(_))));
}

#[test]
fn aac_with_noise_synthesis_matches_on_both_sides_of_a_late_seek() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "positioned-aac",
        &[
            "-f",
            "lavfi",
            "-i",
            // Impulses 441 native samples either side of 30 seconds.
            r"aevalsrc=0.9*(eq(n\,1322559)+eq(n\,1323441))+0.05*sin(2*PI*451*t)+0.05*(random(0)-0.5):s=44100:d=35",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
        ],
        "m4a",
    );
    // The encoder can spread a one-sample impulse across several frames.
    // Decode continuously with the fixture CLI to locate the encoded peaks.
    let reference = GeneratedMedia::ffmpeg(
        "continuous-aac",
        &[
            "-i",
            file.path().to_str().unwrap(),
            "-ar",
            "48000",
            "-f",
            "f32le",
        ],
        "f32",
    );
    let reference = std::fs::read(reference.path()).unwrap();
    let linear = reference.as_chunks::<4>().0;
    let read = |range| {
        read_positioned_stereo(file.path(), None, range, &ExportCancellation::default()).unwrap()
    };
    let from = 28 * 48_000;
    let end = 35 * 48_000;
    let whole = read(from..end + 1024);
    assert_eq!(linear.len() as u64, end);
    assert_eq!(whole.source_frames, Some(end));
    assert_eq!(whole.samples.len() as u64, 2 * (end - from));
    for at in [30 * 48_000 - 480, 30 * 48_000 + 480] {
        let first = usize::try_from(at - from - 200).unwrap();
        let window = &whole.samples.as_chunks::<2>().0[first..first + 401];
        let (peak, pair) = window
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[0].abs().total_cmp(&b[0].abs()))
            .unwrap();
        let center = usize::try_from(at).unwrap();
        let encoded_peak = (center - 4..=center + 4)
            .max_by(|&a, &b| {
                f32::from_le_bytes(linear[a])
                    .abs()
                    .total_cmp(&f32::from_le_bytes(linear[b]).abs())
            })
            .unwrap();
        assert!(pair[0].abs() > 0.15);
        assert_eq!(peak + center - 200, encoded_peak, "impulse at {at}");
    }
    for start in [from + 701, 30 * 48_000 - 509, 32 * 48_000 + 111] {
        let seek = read(start..start + 4_800);
        let offset = usize::try_from(2 * (start - from)).unwrap();
        assert!(
            seek.samples == whole.samples[offset..offset + 9_600],
            "at {start}"
        );
    }
}

#[test]
fn rounded_matroska_stamps_agree_across_the_gap() {
    crate::initialize_ffmpeg().unwrap();
    let source = encoded(48_000, &["-c:a", "pcm_s16le"], "mkv");
    let file = with_hole(source.path());
    let read = |range| {
        read_positioned_stereo(file.path(), None, range, &ExportCancellation::default()).unwrap()
    };
    let whole = read(0..400_000);
    let end = whole.source_frames.unwrap();
    assert!(end.abs_diff(360_000) <= 48);
    assert!(
        whole.samples[2 * 97_000..2 * 167_000]
            .iter()
            .all(|s| *s == 0.0)
    );
    for start in [0, 95_000, 104_000, 165_000, 240_000, end - 321] {
        let part = read(start..start + 6_000);
        let first = usize::try_from(2 * start).unwrap();
        let last = (first + 12_000).min(whole.samples.len());
        assert!(part.samples == whole.samples[first..last], "at {start}");
    }
}

fn sequential_stereo(path: &Path) -> Vec<f32> {
    let mut decoder = AudioDecoder::open(path, 48_000, 2, 0, u64::MAX).unwrap();
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.next_chunk().unwrap() {
        samples.extend(chunk);
    }
    samples
}

#[test]
fn positioned_audio_keeps_coarse_stamps_and_late_opus_packets_contiguous() {
    crate::initialize_ffmpeg().unwrap();
    for name in [
        "late-packets-opus-music.webm",
        "late-packets-opus-speech.webm",
    ] {
        let path = stored(name);
        let expected = sequential_stereo(&path);
        let whole =
            read_positioned_stereo(&path, None, 0..10 * 48_000, &ExportCancellation::default())
                .unwrap();
        assert_eq!(whole.source_frames, Some(expected.len() as u64 / 2));
        assert!(whole.samples == expected, "{name}");
    }
}

/// Each stereo pair encodes its frame number in base 30,000. Neither
/// channel is zero, so a silent frame can only come from the edit clock.
fn assert_drifting_restart(filter: &str, gap: usize) {
    crate::initialize_ffmpeg().unwrap();
    let steady = GeneratedMedia::ffmpeg(
        "spectral-restart",
        &[
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=(1+mod(n\,30000))/32768|-(1+floor(n/30000))/32768:s=48000:n=960:d=32",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    // Make each packet seekable. A long cluster gives the predictor
    // several extra seconds to catch up before the 22 ms stamp.
    let file = copied(
        steady.path(),
        &[],
        &["-bsf:a", filter, "-cluster_time_limit", "1"],
        "mkv",
    );
    let mut expected = sequential_stereo(steady.path());
    assert_eq!(expected.len(), 2 * 32 * 48_000);
    expected.splice(96_000..96_000, std::iter::repeat_n(0.0, 2 * gap));
    let end = 32 * 48_000 + gap;
    let restart = 30 * 48_000;
    // Playback absorbs a 30 ms gap. Exercise each order of cache population.
    let playback = |path: &Path| read(path, 48_000, 1_440_000..1_441_920);
    if gap != 0 && filter.contains("-floor") {
        assert_eq!(playback(file.path()), playback(steady.path()));
    }
    for range in [
        0..49_441,
        24_000..restart + 24_000,
        restart..restart + 1,
        restart - 1..end + 1,
    ] {
        let read = read_positioned_stereo(
            file.path(),
            None,
            range.start as u64..range.end as u64,
            &ExportCancellation::default(),
        )
        .unwrap();
        let reference = &expected[2 * range.start..2 * range.end.min(end)];
        for (i, (actual, wanted)) in read
            .samples
            .as_chunks::<2>()
            .0
            .iter()
            .zip(reference.as_chunks::<2>().0)
            .enumerate()
        {
            assert_eq!(actual, wanted, "{filter} at frame {}", range.start + i);
        }
        assert_eq!(read.samples.len(), reference.len());
        assert_eq!(read.source_frames, (range.end > end).then_some(end as u64));
    }
    if gap != 0 {
        assert_eq!(playback(file.path()), playback(steady.path()));
    }
}

#[test]
fn negative_drift_crosses_the_jitter_limit_at_restart() {
    assert_drifting_restart("setts=ts=TS-floor(TS/1320)", 0);
}

#[test]
fn positive_drift_crosses_the_jitter_limit_at_restart() {
    assert_drifting_restart("setts=ts=TS+floor(TS/1320)", 0);
}

#[test]
fn negative_drift_does_not_hide_an_earlier_gap_at_restart() {
    assert_drifting_restart(r"setts=ts=TS+gte(TS\,1000)*30-floor(TS/1250)", 1_440);
}

#[test]
fn positive_drift_does_not_move_an_earlier_gap_at_restart() {
    assert_drifting_restart(r"setts=ts=TS+gte(TS\,1000)*30+floor(TS/1250)", 1_440);
}

// A second short edit only needs preroll and its own packets.
fn cached_edit(path: &Path, start: u64) -> Vec<f32> {
    let mut packets = 0;
    packet_index::tests::hooked(
        move |point| {
            if point == packet_index::tests::Point::Packet {
                packets += 1;
                assert!(packets < 500, "decoded the prefix for a cached seek");
            }
        },
        || {
            read_positioned_stereo(
                path,
                None,
                start..start + 960,
                &ExportCancellation::default(),
            )
            .unwrap()
            .samples
        },
    )
}

#[test]
fn gradual_timestamp_drift_does_not_break_a_continuous_run() {
    crate::initialize_ffmpeg().unwrap();
    let steady = GeneratedMedia::ffmpeg(
        "spectral-drift",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25+0.05*(random(0)-0.5):s=48000:n=960:d=135",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let read = |path: &Path| {
        read_positioned_stereo(
            path,
            None,
            124 * 48_000..136 * 48_000,
            &ExportCancellation::default(),
        )
        .unwrap()
    };
    let expected = read(steady.path());
    let check_cached_seek = |path: &Path| {
        let late = cached_edit(path, 124 * 48_000);
        assert_eq!(late, expected.samples[..1_920]);
    };
    check_cached_seek(steady.path());
    for drift in ["1.0008", "0.9992"] {
        let filter = format!("setts=ts=TS*{drift}");
        let drifting = copied(steady.path(), &[], &["-bsf:a", &filter], "mkv");
        let actual = read(drifting.path());
        assert_eq!(actual.source_frames, Some(135 * 48_000));
        assert!(actual.samples == expected.samples, "{drift}");
        check_cached_seek(drifting.path());
    }
}

#[test]
fn negative_drift_longer_than_preroll_does_not_create_silence() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "spectral-long-drift",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25:s=8000:n=160:d=1352",
            "-c:a",
            "pcm_s16le",
            "-bsf:a",
            "setts=ts=TS-floor(TS/1250)",
            "-cluster_time_limit",
            "1",
        ],
        "mkv",
    );
    // The packet timestamp is now 1.08 seconds behind the sound.
    let start = 1_350 * 48_000;
    let late = read_positioned_stereo(
        file.path(),
        None,
        start..start + 960,
        &ExportCancellation::default(),
    )
    .unwrap();
    assert_eq!(late.samples.len(), 1_920);
    assert!(late.samples.iter().all(|sample| *sample > 0.1));
    assert_eq!(late.samples, cached_edit(file.path(), start));
}

#[test]
fn a_filter_tail_can_straddle_the_seek_boundary() {
    crate::initialize_ffmpeg().unwrap();
    let mut samples = vec![0.0; 30 * 44_100 + 9];
    samples[30 * 44_100] = 1.0;
    samples[30 * 44_100 + 8] = -1.0;
    let file = GeneratedMedia::from_bytes(
        "spectral-boundary",
        "wav",
        &crate::test_support::wav_f32(&samples, 44_100, 1),
    );
    let boundary = 30 * 48_000;
    let read = |range| {
        read_positioned_stereo(file.path(), None, range, &ExportCancellation::default()).unwrap()
    };
    let whole = read(0..boundary + 100);
    assert_eq!(whole.source_frames, Some(boundary + 10));
    let tail = read(boundary - 1..boundary + 100);
    assert_eq!(tail.source_frames, whole.source_frames);
    assert_eq!(tail.samples, whole.samples[2 * (30 * 48_000 - 1)..]);
    assert!(tail.samples[2] > 0.5);
    assert!(tail.samples[20] < -0.4);
    assert_eq!(read(boundary..boundary + 1).samples, tail.samples[2..4]);
}

/// An unplaceable packet at 35s must not prevent editing through 32s.
fn check_later_overlap(codec: &str, filter: &str) {
    crate::initialize_ffmpeg().unwrap();
    let clean = GeneratedMedia::ffmpeg(
        "spectral-overlap",
        &[
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=0.37*sin(2*PI*(150*t+3*t*t))|-0.21*sin(2*PI*230*t):s=48000:n=1920:d=37",
            "-c:a",
            codec,
        ],
        "mkv",
    );
    let remux = |stamps: &str| {
        copied(
            clean.path(),
            &[],
            &["-bsf:a", stamps, "-cluster_time_limit", "1"],
            "mkv",
        )
    };
    let reference = remux("setts=ts=TS");
    let damaged = remux(filter);
    let read = |path: &Path, seconds: u64| {
        let start = seconds * 48_000;
        read_positioned_stereo(
            path,
            None,
            start..start + 48_000,
            &ExportCancellation::default(),
        )
    };
    for second in [2, 31] {
        let expected = read(reference.path(), second).unwrap();
        let actual = read(damaged.path(), second).unwrap();
        assert_eq!(expected.samples.len(), 96_000);
        assert!(expected.samples.iter().any(|sample| sample.abs() > 0.1));
        assert!(actual.samples == expected.samples, "{codec} at {second}");
        assert_eq!(actual.source_frames, None);
    }
    let valid = read(reference.path(), 35).unwrap();
    assert_eq!(valid.samples.len(), 96_000);
    assert!(valid.samples.iter().any(|sample| sample.abs() > 0.1));
    let Err(MediaError::Backend(reason)) = read(damaged.path(), 35) else {
        panic!("the ambiguous edit must be refused for {codec}");
    };
    assert!(
        reason.contains("Cannot determine audio sample position"),
        "{reason}"
    );
    // A refusal at the overlap cannot invalidate the earlier read.
    assert!(
        read(damaged.path(), 31).unwrap().samples == read(reference.path(), 31).unwrap().samples,
        "{codec} at 31 seconds after an ambiguous read"
    );
}

#[test]
fn later_timestamp_overlap_does_not_reject_an_earlier_pcm_edit() {
    check_later_overlap("pcm_s16le", r"setts=ts=TS-30*gte(TS\,35000)");
}

#[test]
fn later_timestamp_overlap_does_not_reject_an_earlier_compressed_edit() {
    check_later_overlap("aac", r"setts=ts=TS-max(0\,min(50\,(TS-35000)/2))");
}

#[test]
fn a_backward_stamp_can_dispute_sound_inside_the_previous_packet() {
    crate::initialize_ffmpeg().unwrap();
    let clean = GeneratedMedia::ffmpeg(
        "spectral-backward-stamp",
        &[
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=0.37*sin(2*PI*(150*t+3*t*t))|-0.21*sin(2*PI*230*t):s=48000:n=4800:d=37",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    for (overlap, stamps) in [
        (35_000_u64, r"setts=ts=TS-90*gte(TS\,35000)"),
        (500_u64, r"setts=ts=TS-90*gte(TS\,500)"),
    ] {
        let damaged = copied(
            clean.path(),
            &[],
            &["-bsf:a", stamps, "-cluster_time_limit", "1"],
            "mkv",
        );
        let read = |path: &Path, range| {
            read_positioned_stereo(path, None, range, &ExportCancellation::default())
        };
        // The next packet contradicts the preceding one over 90 ms.
        let boundary = (overlap - 90) * 48;
        let safe = boundary - 480..boundary;
        let original = read(clean.path(), safe.clone()).unwrap();
        assert_eq!(original.samples.len(), 960);
        assert!(original.samples.iter().any(|sample| sample.abs() > 0.1));
        let actual = read(damaged.path(), safe).unwrap();
        assert!(
            actual.samples == original.samples,
            "lost the unambiguous prefix"
        );
        for range in [
            boundary + 10 * 48..boundary + 40 * 48 + 2047,
            boundary..boundary + 1,
            boundary - 1..boundary + 1,
        ] {
            let valid = read(clean.path(), range.clone()).unwrap();
            assert_eq!(valid.samples.len() as u64, 2 * (range.end - range.start));
            let Err(MediaError::Backend(reason)) = read(damaged.path(), range.clone()) else {
                panic!("the conflicting samples must be refused at {range:?}");
            };
            assert!(
                reason.contains("Cannot determine audio sample position"),
                "{reason}"
            );
        }
    }
}

fn check_numbered_stereo(start: u64, samples: &[f32]) {
    for (n, pair) in (start..).zip(samples.as_chunks::<2>().0) {
        let low = u16::try_from(n % 30_000 + 1).unwrap();
        let high = u16::try_from(n / 30_000 + 1).unwrap();
        let expected = [f32::from(low) / 32768.0, -f32::from(high) / 32768.0];
        assert_eq!(pair, &expected, "at {n}");
    }
}

fn converted_mix(path: &Path, end: u64, cancel: ExportCancellation) -> Vec<f32> {
    use kinewright_core::{AudioEdit, DeliveryEncodeDepth, DeliveryProfile, Operation};
    let asset = crate::decode::probe_path(path, AssetId(1)).unwrap();
    let mut doc = crate::test_support::single_clip_document(asset);
    doc.tracks[0].kind = TrackKind::Audio;
    Operation::EditSampleAudio {
        clip: ClipId(1),
        edit: AudioEdit::Convert {
            decoded_frames: end,
        },
    }
    .apply(&mut doc)
    .unwrap();
    let settings =
        DeliveryProfile::SourceMaster.export_settings(&doc, DeliveryEncodeDepth::Eight, cancel);
    crate::export::mix_audio(&doc, &settings).unwrap()
}

#[test]
fn a_late_nut_seek_keeps_the_counted_samples_after_timestamp_jitter() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "nut-jitter",
        &[
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=(1+mod(n\,30000))/32768|-(1+floor(n/30000))/32768:s=48000:n=960:d=32",
            "-c:a",
            "pcm_s16le",
            "-bsf:a",
            r"setts=ts=TS-480*gte(TS\,48000)",
        ],
        "nut",
    );
    let cancel = ExportCancellation::default();
    let end = decoded_audio_frames(file.path(), &cancel).unwrap();
    assert_eq!(end, 32 * 48_000);
    let start = 30 * 48_000 - 1;
    let read = read_positioned_stereo(file.path(), None, start..end + 1, &cancel).unwrap();
    check_numbered_stereo(start, &read.samples);
    assert_eq!(read.source_frames, Some(end));
    assert_eq!(read.samples.len() as u64, 2 * (end - start));

    let exported = converted_mix(file.path(), end, cancel);
    let offset = usize::try_from(2 * start).unwrap();
    assert_eq!(exported[offset..], read.samples);
}

fn tiny_nut(stamps: &str) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "tiny-nut",
        &[
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=(1+mod(n\,30000))/32768|-(1+floor(n/30000))/32768:s=48000:n=48:d=32",
            "-c:a",
            "pcm_s16le",
            "-bsf:a",
            stamps,
        ],
        "nut",
    )
}

#[test]
fn oversized_nut_keeps_numbered_stereo_through_seeks_and_export() {
    use std::cell::Cell;
    use std::rc::Rc;

    let file = tiny_nut("setts=ts=TS");
    let path = file.path();
    let index = packet_index::tests::count_with_limit(path, 1_024);
    assert!(index.all_packets_read(32_000));
    let cancel = ExportCancellation::default();
    let end = decoded_audio_frames(path, &cancel).unwrap();
    assert_eq!(end, 32 * 48_000);
    let restart = 30 * 48_000;
    for range in [restart..restart + 1, restart - 1..end + 1, end - 113..end] {
        let packets = Rc::new(Cell::new(0));
        let seen = Rc::clone(&packets);
        let part = packet_index::tests::hooked(
            move |point| {
                if point == packet_index::tests::Point::Packet {
                    seen.set(seen.get() + 1);
                }
            },
            || read_positioned_stereo(path, None, range.clone(), &cancel),
        )
        .unwrap();
        eprintln!("seek {range:?} read {} packets", packets.get());
        assert!(packets.get() < 6_000, "replayed the prefix");
        assert_eq!(part.source_frames, (range.end > end).then_some(end));
        assert_eq!(
            part.samples.len() as u64,
            2 * (range.end.min(end) - range.start)
        );
        check_numbered_stereo(range.start, &part.samples);
    }

    let exported = converted_mix(path, end, cancel);
    assert_eq!(exported.len() as u64, 2 * end);
    check_numbered_stereo(0, &exported);
    assert_eq!(packet_index::tests::scans(path), 0);
    let whole = read(path, 48_000, 0..end);
    assert_eq!(
        read(path, 48_000, restart..end),
        whole[usize::try_from(restart).unwrap()..]
    );
}

#[test]
fn oversized_nut_refuses_jitter_before_or_after_discarding_the_table() {
    // A single early packet is enough. Later stamps agree again.
    for stamp in [48_000, 960_000] {
        let file = tiny_nut(&format!(r"setts=ts=TS-24*eq(TS\,{stamp})"));
        let path = file.path();
        let index = packet_index::tests::count_with_limit(path, 1_024);
        assert!(index.is_empty());
        let cancel = ExportCancellation::default();
        assert_eq!(decoded_audio_frames(path, &cancel).unwrap(), 32 * 48_000);
        let restart = 30 * 48_000;
        let read = read_positioned_stereo(path, None, restart..restart + 1, &cancel);
        assert!(matches!(read, Err(MediaError::Backend(_))));
    }
}

#[test]
fn oversized_nut_keeps_the_first_disputed_pair_after_discarding_the_table() {
    crate::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "nut-overlap",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.1|-0.2:s=48000:n=4800:d=32",
            "-c:a",
            "pcm_s16le",
            "-bsf:a",
            r"setts=ts=TS-4320*gte(TS\,1440000)",
        ],
        "nut",
    );
    let index = packet_index::tests::count_with_limit(file.path(), 128);
    let disputed = 30 * 48_000 - 4_320;
    assert_eq!(index.disputed_from, Some(disputed));
    let cancel = ExportCancellation::default();
    let read = read_positioned_stereo(file.path(), None, 0..disputed.cast_unsigned() + 1, &cancel);
    assert!(matches!(read, Err(MediaError::Backend(_))));
}
