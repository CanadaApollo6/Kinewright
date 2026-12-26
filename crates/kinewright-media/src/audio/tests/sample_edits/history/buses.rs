use super::*;

fn eq() -> Vec<Effect> {
    vec![audio_effect(2, "audio_eq", &[("low_gain_tenth_db", -240)])]
}

fn route(doc: &mut Document, indices: &[usize], effects: Vec<Effect>) {
    let shot = &mut doc.composites[0];
    let tracks = indices.iter().map(|&i| shot.tracks[i].id.0).collect();
    shot.audio_mix.buses.push(part_b_bus(1, tracks, effects));
    doc.validate().unwrap();
}

fn alone(doc: &Document, track: usize, rate: u32) -> Vec<f32> {
    let mut solo = doc.clone();
    solo.composites[0].tracks[1 - track].clips[0].enabled = false;
    playback(&solo, 0, rate)
}

fn check_frame_bus((rate, edge, frame): (u32, usize, usize)) {
    let (_media, mut doc) = mixed_bed(rate, false, edge - 1..edge);
    route(&mut doc, &[0], eq());
    let frames = alone(&doc, 0, rate);
    let mut expected = alone(&doc, 1, rate);
    assert!(frames[edge * 2].abs() > 0.001);
    check_pcm(&expected[2 * edge..2 * frame], &[0.25, -0.125]);
    expected[..2 * edge].fill(0.0);
    for (out, sample) in expected.iter_mut().zip(frames).skip(2 * frame) {
        *out += sample;
    }
    trim(&mut doc, 1, 2);
    check_seeks(&doc, rate, &expected, &[0, 1]);
}

#[test]
fn recording_does_not_advance_frame_bus_eq_at_44100() {
    check_frame_bus(CUT_44100);
}

#[test]
fn recording_does_not_advance_frame_bus_eq_at_96000() {
    check_frame_bus(CUT_96000);
}

fn check_recording_bus((rate, edge, _): (u32, usize, usize)) {
    let (_media, mut doc) = mixed_bed(rate, false, 0..0);
    route(&mut doc, &[1], eq());
    let recording = alone(&doc, 1, rate);
    assert!((0.015..0.017).contains(&recording[edge * 2]));
    assert_eq!(recording[edge * 2 + 1], -0.5 * recording[edge * 2]);
    for (left, right) in [(-60, 0), (0, -60), (-60, -60)] {
        let mut cut = doc.clone();
        split_shot(&mut cut, 1);
        cut.tracks[0].clips[0].audio_gain_tenth_db = left;
        cut.tracks[0].clips[1].audio_gain_tenth_db = right;
        let mut expected = recording.clone();
        let (before, after) = expected.split_at_mut(edge * 2);
        for (samples, gain) in [(before, left), (after, right)] {
            for sample in samples {
                *sample *= db_gain(i64::from(gain));
            }
        }
        check_seeks(&cut, rate, &expected, &[0, 1]);
    }
}

#[test]
fn split_plays_the_recording_bus_eq_once_at_44100() {
    check_recording_bus(CUT_44100);
}

#[test]
fn split_plays_the_recording_bus_eq_once_at_96000() {
    check_recording_bus(CUT_96000);
}

#[test]
fn shared_bus_limiter_retains_release_on_either_clock() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        for frame_bed in [true, false] {
            let loud_end = usize::try_from(1599 * rate / 48_000).unwrap();
            let (_media, mut doc) = mixed_bed(rate, frame_bed, 0..loud_end);
            route(&mut doc, &[0, 1], limiter());
            let mut reference = playback(&doc, 0, rate);
            assert!((0.12..0.13).contains(&reference[edge * 2]));
            assert_eq!(reference[edge * 2 + 1], -0.5 * reference[edge * 2]);
            if frame_bed {
                trim(&mut doc, 0, 1);
                check_seeks(&doc, rate, &reference[..2 * frame], &[0]);
            } else {
                reference[..2 * edge].fill(0.0);
                trim(&mut doc, 1, 2);
                check_seeks(&doc, rate, &reference, &[0, 1]);
            }
        }
    }
}

#[test]
fn a_shared_master_limiter_hears_the_frame_bus_before_the_recording_edge() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_media, mut doc) = mixed_bed(rate, false, edge - 1..edge);
        route(&mut doc, &[0], eq());
        let mut mix = playback(&doc, 0, rate);
        assert!(mix[2 * (edge - 1)] > 0.9);
        assert!(mix[2 * edge] < 0.25);
        mix[2 * edge..2 * frame].copy_from_slice(&[0.25, -0.125]);

        let chain = chain_document(limiter());
        let delay = latency_offset(&chain, rate);
        mix.resize(mix.len() + 2 * delay, 0.0);
        let reference = run_chain(&chain, rate, 2, &mix, None);
        let filtered = &reference[2 * (edge + delay)..2 * (frame + delay)];
        assert!((0.12..0.14).contains(&filtered[0]));
        doc.composites[0].audio_mix.master.effects = limiter();
        let mut expected = playback(&doc, 0, rate);
        expected[..2 * edge].fill(0.0);
        expected[2 * edge..2 * frame].copy_from_slice(filtered);
        trim(&mut doc, 1, 2);
        check_seeks(&doc, rate, &expected, &[0, 1]);

        // An under-ceiling recording also pads the EQ bus by 5 ms.
        let shot = &mut doc.composites[0];
        let recording = shot.tracks[1].id;
        shot.audio_mix
            .buses
            .push(part_b_bus(2, vec![recording.0], limiter()));
        doc.validate().unwrap();
        check_seeks(&doc, rate, &expected, &[0, 1]);

        let shot = &mut doc.composites[0];
        let mut muted = shot.tracks[1].clone();
        muted.id = TrackId(99);
        muted.clips[0].id = ClipId(99);
        shot.audio_mix.tracks.push(track_mix(99, 0, 0, true, false));
        shot.audio_mix.buses[0].tracks.push(muted.id);
        shot.tracks.push(muted);
        doc.validate().unwrap();
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}

#[test]
fn a_recording_sidechain_settles_ducking_on_the_frame_bus() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let loud_end = usize::try_from(1599 * rate / 48_000).unwrap();
        let (_media, mut doc) = mixed_bed(rate, true, 0..loud_end);
        let shot = &mut doc.composites[0];
        let duck = audio_effect(1, "audio_ducking", &[("reduction_tenth_db", 120)]);
        let mut bus = part_b_bus(1, vec![shot.tracks[0].id.0], vec![duck]);
        bus.ducking_sidechain_tracks = vec![shot.tracks[1].id];
        shot.audio_mix.buses.push(bus);
        doc.validate().unwrap();
        let expected = playback(&doc, 0, rate);
        assert!((0.06..0.15).contains(&expected[2 * edge]));
        trim(&mut doc, 0, 1);
        check_seeks(&doc, rate, &expected[..2 * frame], &[0]);
    }
}

// At picture 4 the second source picture is one device sample shorter
// on the frame clock. The last sample now belongs to the recording.
#[test]
fn moved_shot_ends_with_the_recording_after_the_frame_bus_stops() {
    for (rate, frame, end) in [(44_100, 1471, 7357), (96_000, 3203, 16016)] {
        let (_media, mut doc) = mixed_bed(rate, false, 2 * frame - 1..2 * frame);
        route(&mut doc, &[0], eq());
        trim(&mut doc, 1, 2);
        Operation::MoveClip {
            clip: doc.tracks[0].clips[0].id,
            to_track: doc.tracks[0].id,
            to: TimeCode(4),
        }
        .apply(&mut doc)
        .unwrap();
        let frames = alone(&doc, 0, rate);
        let mut expected = alone(&doc, 1, rate);
        assert!(frames[2 * (end - 2)] > 0.7);
        check_pcm(&frames[2 * (end - 1)..], &[0.0, 0.0]);
        check_pcm(&expected[2 * (end - 1)..], &[0.25, -0.125]);
        for (out, sample) in expected.iter_mut().zip(frames) {
            *out += sample;
        }
        check_seeks(&doc, rate, &expected, &[0, 3, 4]);
    }
}

#[test]
fn shared_eq_does_not_duplicate_the_recording_tail_across_different_gains() {
    for (rate, edge, _) in [CUT_44100, CUT_96000] {
        let (_media, doc) = mixed_bed(rate, false, 0..0);
        for bus in [false, true] {
            let mut cut = doc.clone();
            if bus {
                route(&mut cut, &[0, 1], eq());
            } else {
                cut.composites[0].audio_mix.master.effects = eq();
            }
            let mut expected = alone(&cut, 1, rate);
            for sample in &mut expected[..2 * edge] {
                *sample *= db_gain(-60);
            }
            split_shot(&mut cut, 1);
            cut.tracks[0].clips[0].audio_gain_tenth_db = -60;
            check_seeks(&cut, rate, &expected, &[0, 1]);
        }
    }
}

#[test]
fn a_gain_on_the_wrapper_preserves_the_inner_bus_release() {
    for (rate, edge, _) in [CUT_44100, CUT_96000] {
        let loud_end = usize::try_from(1599 * rate / 48_000).unwrap();
        let (_media, mut doc) = mixed_bed(rate, false, 0..loud_end);
        route(&mut doc, &[0, 1], limiter());
        wrap_audio(&mut doc, 2);
        doc.composites[1].audio_mix.master.effects =
            vec![audio_effect(3, "audio_gain", &[("gain_tenth_db", -60)])];
        let mut expected = playback(&doc, 0, rate);
        assert!((0.06..0.07).contains(&expected[2 * edge]));
        expected[..2 * edge].fill(0.0);
        trim(&mut doc, 1, 2);
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}
