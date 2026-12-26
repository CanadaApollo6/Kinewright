use super::*;

fn without_model(input: &[f32], range: Range<usize>, mix: u8) -> Result<Vec<f32>, MediaError> {
    isolate(Path::new(""), input, range, mix, &AtomicBool::new(false))
}

#[test]
fn bypass_is_bit_exact_in_frames_even_for_one_frame_without_a_model() {
    let dry = [0.1, 0.2, -0.0, 0.8, 0.3, 0.4];
    let out = without_model(&dry, 1..2, 0).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(out[1].to_bits(), dry[3].to_bits());
}

#[test]
fn cancellation_precedes_model_access_and_bypass() {
    for mix in [0, 50] {
        assert!(matches!(
            isolate(
                Path::new(""),
                &vec![0.1; 9600],
                0..4800,
                mix,
                &AtomicBool::new(true)
            ),
            Err(MediaError::Cancelled)
        ));
    }
}

#[test]
fn bounds_are_checked_before_slicing_or_processing() {
    let input = vec![0.1; 2 * (96_000 + 1_440_000 + 4800)];
    assert_eq!(
        without_model(&input, 96_000..1_536_000, 0).unwrap().len(),
        2_880_000
    );
    for range in [
        0..0,
        1..usize::MAX,
        96_001..1_536_000,
        96_000..1_535_999,
        96_000..1_536_001,
    ] {
        assert!(without_model(&input, range, 0).is_err());
    }
    assert!(without_model(&[0.0; 3], 0..1, 0).is_err());
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(without_model(&[value, 0.1], 0..1, 0).is_err());
    }
    for (range, mix, reason) in [(0..4800, 101, "mix"), (0..4799, 100, "100 ms")] {
        let err = without_model(&input[..9600], range, mix).unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
    }
}

#[test]
fn real_handles_keep_wet_audio_until_the_exit_fade_and_eof_stays_dry() {
    for (post, guard) in [(0, 1920), (480, 1440), (4800, 0)] {
        let start = 731;
        let end = start + 4800;
        let input = vec![0.125; 2 * (end + post)];
        let mut calls = 0;
        let out = process(&input, start..end, 50, &AtomicBool::new(false), |mono| {
            calls += 1;
            assert_eq!(mono.len(), end + post);
            Ok(vec![0.; mono.len()])
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(out.len(), 9600);
        assert!(
            out.as_chunks::<2>()
                .0
                .iter()
                .all(|[l, r]| l.to_bits() == r.to_bits())
        );
        let exit = 4799 - guard;
        assert_eq!(out[0].to_bits(), 0.125_f32.to_bits());
        assert_eq!(out[960].to_bits(), 0.0625_f32.to_bits());
        assert_eq!(out[2 * (exit - 480)].to_bits(), 0.0625_f32.to_bits());
        assert!((out[2 * (exit - 240)] - 0.09375).abs() < 1e-6);
        assert!(
            out[2 * exit..]
                .iter()
                .all(|v| v.to_bits() == 0.125_f32.to_bits())
        );
    }
}

#[test]
fn channel_gain_is_bounded_reversible_and_keeps_sample_offsets() {
    let mut input = [0.001, -0.75].repeat(11_000);
    input[3001 * 2] = 0.002;
    let mut peaks = Vec::new();
    let out = process(&input, 1000..9000, 100, &AtomicBool::new(false), |mono| {
        peaks.push(mono.iter().copied().reduce(f32::max).unwrap());
        Ok(mono.iter().map(|x| x * 0.5).collect())
    })
    .unwrap();
    assert_eq!(peaks.len(), 2);
    assert!((0.06..=0.13).contains(&peaks[0]));
    assert!((-0.6..0.0).contains(&peaks[1]));
    assert!((out[4002] - 0.001).abs() < 1e-7);
    assert!((out[4003] + 0.375).abs() < 1e-7);
    assert!((out[4004] - 0.0005).abs() < 1e-7);
}

#[test]
fn refuses_clipping_or_cancellation_during_processing() {
    for bad in [0.99, f32::NAN] {
        assert!(
            process(
                &vec![1.0; 9600],
                0..4800,
                100,
                &AtomicBool::new(false),
                |mono| Ok(vec![bad; mono.len()])
            )
            .is_err()
        );
    }
    let stop = AtomicBool::new(false);
    let result = process(&vec![0.1; 9600], 0..4800, 50, &stop, |mono| {
        stop.store(true, Ordering::Relaxed);
        Ok(mono.to_vec())
    });
    assert!(matches!(result, Err(MediaError::Cancelled)));
}

#[test]
fn rejects_missing_and_impostor_models_before_launch() {
    let tmp = crate::test_support::TempDirectory::new("wrong-voice-model");
    let path = tmp.path("deep-filter");
    let run = || {
        isolate(
            &path,
            &vec![0.25; 9600],
            0..4800,
            50,
            &AtomicBool::new(false),
        )
    };
    assert!(run().is_err());
    let file = std::fs::File::create_new(&path).unwrap();
    assert!(run().is_err());
    file.set_len(36_417_296).unwrap();
    assert!(run().unwrap_err().to_string().contains("SHA-256"));
}
