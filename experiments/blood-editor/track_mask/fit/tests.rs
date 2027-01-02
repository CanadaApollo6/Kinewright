use super::*;

const W: u32 = 256;
const H: u32 = 144;
const CENTER: [f64; 2] = [119.5, 69.5];
const HALF: f64 = 15.0;

type Paint = dyn Fn(f64, f64) -> [f64; 3];

fn texture(x: f64, y: f64, seed: f64) -> [f64; 3] {
    let wave = |a: f64, b: f64, phase: f64| (a * x + b * y + phase + seed * (a + 2.0 * b)).sin();
    let common = 0.14 * wave(0.31, 0.12, 0.3) + 0.12 * wave(-0.17, 0.37, 1.1);
    [
        0.5 + common + 0.10 * wave(0.52, -0.41, 2.0),
        0.5 + common + 0.10 * wave(0.11, 0.23, 0.7),
        0.5 + common + 0.10 * wave(0.24, -0.13, 4.0),
    ]
}

fn surface(x: f64, y: f64) -> [f64; 3] {
    texture(x, y, 0.0)
}

fn quadrants(x: f64, y: f64) -> [f64; 3] {
    match (x.abs().max(y.abs()) < 11.0, x < 0.0, y < 0.0) {
        (false, _, _) => [0.1, 0.1, 0.12],
        (_, true, true) => [0.9, 0.2, 0.15],
        (_, false, true) => [0.15, 0.8, 0.35],
        (_, true, false) => [0.15, 0.35, 0.9],
        (_, false, false) => [0.95, 0.85, 0.15],
    }
}

fn inverse(warp: [f64; 8], x: f64, y: f64) -> Option<[f64; 2]> {
    let [tx, ty, a, b, c, d, p, q] = warp;
    let (x, y) = (x - CENTER[0] - tx, y - CENTER[1] - ty);
    let (e, f, g, h) = (a - x * p, b - x * q, c - y * p, d - y * q);
    let det = e * h - f * g;
    let at = [(x * h - f * y) / det, (e * y - g * x) / det];
    (1.0 + p * at[0] + q * at[1] > 0.0).then_some(at)
}

fn noise(index: u32, seed: u32) -> f64 {
    let mut v = index.wrapping_mul(0x9E37_79B1) ^ seed.wrapping_mul(0x85EB_CA77);
    v = (v ^ (v >> 15)).wrapping_mul(0x2C1B_3C6D);
    v = (v ^ (v >> 12)).wrapping_mul(0x297A_2D39);
    f64::from(v ^ (v >> 15)) / f64::from(u32::MAX) - 0.5
}

fn render(
    warp: [f64; 8],
    paint: &Paint,
    light: [f64; 2],
    grain: f64,
    cover: impl Fn(f64, f64) -> bool,
) -> RgbaImage {
    const FINE: u32 = 4;
    let mut pixels = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let mut sum = [0.0; 3];
            for k in 0..FINE * FINE {
                let at =
                    |v: u32, k: u32| f64::from(v) + (f64::from(k) + 0.5) / f64::from(FINE) - 0.5;
                let (px, py) = (at(x, k % FINE), at(y, k / FINE));
                let rgb = if cover(px, py) {
                    texture(py, px, 9.0).map(|v| 1.0 - v)
                } else {
                    match inverse(warp, px, py) {
                        Some([u, v]) if u.abs().max(v.abs()) < HALF + 7.0 => paint(u, v),
                        _ => texture(px * 0.7, py * 0.8, 5.0),
                    }
                };
                for (total, value) in sum.iter_mut().zip(rgb) {
                    *total += value / f64::from(FINE * FINE);
                }
            }
            for (c, value) in sum.iter().enumerate() {
                let speckle = grain
                    * noise(
                        y * W + x,
                        (grain * 1.0e6 + warp[0] * 977.0) as u32 + c as u32,
                    );
                let value = value * light[0] + light[1] + speckle;
                pixels.push((value * 255.0).round().clamp(0.0, 255.0) as u8);
            }
            pixels.push(255);
        }
    }
    RgbaImage {
        width: W,
        height: H,
        pixels,
    }
}

fn plain(warp: [f64; 8]) -> RgbaImage {
    render(warp, &surface, [1.0, 0.0], 0.0, |_, _| false)
}

fn grid(half: i32) -> Vec<[f64; 3]> {
    (-half..=half)
        .flat_map(|y| (-half..=half).map(move |x| [f64::from(x), f64::from(y), 1.0]))
        .collect()
}

fn turned(tx: f64, ty: f64, degrees: f64, zoom: f64) -> [f64; 8] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [
        tx,
        ty,
        zoom * cos,
        -zoom * sin,
        zoom * sin,
        zoom * cos,
        0.0,
        0.0,
    ]
}

fn place(warp: [f64; 8], x: f64, y: f64) -> [f64; 2] {
    let [tx, ty, a, b, c, d, p, q] = warp;
    let depth = 1.0 + p * x + q * y;
    [tx + (a * x + b * y) / depth, ty + (c * x + d * y) / depth]
}

fn worst(found: [f64; 8], truth: [f64; 8]) -> f64 {
    grid(15)
        .iter()
        .map(|&[x, y, _]| {
            let (f, t) = (place(found, x, y), place(truth, x, y));
            (f[0] - t[0]).hypot(f[1] - t[1])
        })
        .fold(0.0, f64::max)
}

fn follow(
    name: &str,
    planar: bool,
    paint: &Paint,
    path: &[[f64; 8]],
    light: impl Fn(usize) -> [f64; 2],
    grain: f64,
    limit: f64,
) {
    let stop = AgentCancel::default();
    let first = render(IDENTITY, paint, light(0), grain, |_, _| false);
    let mut tracker = Tracker::new(&first, CENTER, &grid(15), planar).unwrap();
    let mut peak = 0.0_f64;
    for (index, &truth) in path.iter().enumerate() {
        let frame = render(truth, paint, light(index + 1), grain, |_, _| false);
        let found = tracker
            .step(&frame, &stop)
            .unwrap_or_else(|e| panic!("{name} frame {}: {e}", index + 1));
        let error = worst(found, truth);
        peak = peak.max(error);
        assert!(error <= limit, "{name} frame {}: {error:.3} px", index + 1);
        if !planar {
            assert!(found[2] == found[5] && found[3] == -found[4]);
            assert!(found[6] == 0.0 && found[7] == 0.0);
        }
    }
    println!("{name}: {peak:.4} px over {} frames", path.len());
}

fn similarity_path() -> Vec<[f64; 8]> {
    (1..=20)
        .map(f64::from)
        .map(|i| turned(1.37 * i, -0.63 * i, 2.3 * i, 1.0 + 0.021 * i))
        .collect()
}

fn planar_path() -> Vec<[f64; 8]> {
    (1..=20)
        .map(f64::from)
        .map(|i| {
            let mut warp = turned(0.83 * i, 0.41 * i, 0.9 * i, 1.0 + 0.008 * i);
            warp[2] -= 0.009 * i;
            warp[3] += 0.006 * i;
            warp[6] = 0.0007 * i;
            warp[7] = -0.0005 * i;
            warp
        })
        .collect()
}

#[test]
fn first_frame_is_identity() {
    for planar in [false, true] {
        let first = plain(IDENTITY);
        let mut tracker = Tracker::new(&first, CENTER, &grid(15), planar).unwrap();
        let found = tracker.step(&first, &AgentCancel::default()).unwrap();
        assert!(worst(found, IDENTITY) < 1.0e-3, "{found:?}");
    }
}

#[test]
fn similarity_follows_slide_turn_and_zoom() {
    let path = similarity_path();
    follow(
        "similarity",
        false,
        &surface,
        &path,
        |_| [1.0, 0.0],
        0.0,
        0.1,
    );
    let fade = |i: usize| [1.0 - 0.015 * i as f64, 0.006 * i as f64];
    follow(
        "similarity light + grain",
        false,
        &surface,
        &path,
        fade,
        0.06,
        0.2,
    );
    follow(
        "similarity quadrants",
        false,
        &quadrants,
        &path,
        |_| [1.0, 0.0],
        0.0,
        0.2,
    );
    let back: Vec<_> = (1..=15)
        .map(f64::from)
        .map(|i| turned(-1.1 * i, 0.4 * i, -3.0 * i, 1.0 - 0.025 * i))
        .collect();
    follow(
        "similarity shrink",
        false,
        &surface,
        &back,
        |_| [1.0, 0.0],
        0.0,
        0.2,
    );
}

#[test]
fn planar_follows_perspective() {
    let path = planar_path();
    follow("planar", true, &surface, &path, |_| [1.0, 0.0], 0.0, 0.15);
    let fade = |i: usize| [1.0 - 0.015 * i as f64, 0.006 * i as f64];
    follow(
        "planar light + grain",
        true,
        &surface,
        &path,
        fade,
        0.06,
        0.4,
    );
    follow(
        "planar quadrants",
        true,
        &quadrants,
        &path,
        |_| [1.0, 0.0],
        0.0,
        0.4,
    );
    follow(
        "planar on similarity",
        true,
        &surface,
        &similarity_path(),
        |_| [1.0, 0.0],
        0.0,
        0.2,
    );
}

#[test]
fn large_moves_stay_locked() {
    for (planar, limit) in [(false, 0.1), (true, 0.15)] {
        for warp in [
            turned(21.0, -11.0, 0.0, 1.0),
            turned(-9.0, 7.0, 8.0, 1.08),
            turned(3.0, 2.0, -10.0, 0.9),
        ] {
            follow(
                "jump",
                planar,
                &surface,
                &[warp],
                |_| [1.0, 0.0],
                0.0,
                limit,
            );
        }
    }
}

#[test]
fn partial_cover_is_ignored_and_major_cover_is_lost() {
    for planar in [false, true] {
        let truth = turned(1.5, -0.8, 2.0, 1.02);
        let covered = |share: f64| {
            let edge = CENTER[0] - HALF + 2.0 * HALF * share;
            render(truth, &surface, [1.0, 0.0], 0.0, move |x, _| x < edge)
        };
        let fresh = || Tracker::new(&plain(IDENTITY), CENTER, &grid(15), planar).unwrap();
        let stop = AgentCancel::default();
        let found = fresh().step(&covered(0.25), &stop).unwrap();
        let error = worst(found, truth);
        println!("cover planar={planar}: {error:.4} px");
        assert!(error < 0.4, "{error}");
        for share in [0.6, 0.8, 1.2] {
            let result = fresh().step(&covered(share), &stop);
            assert_eq!(result, Err(LOST.to_string()), "{planar} {share}");
        }
    }
}

#[test]
fn loss_keeps_the_last_pose_and_never_guesses() {
    for planar in [false, true] {
        let stop = AgentCancel::default();
        let mut tracker = Tracker::new(&plain(IDENTITY), CENTER, &grid(15), planar).unwrap();
        let flat = render(IDENTITY, &|_, _| [0.5; 3], [0.0, 0.5], 0.0, |_, _| false);
        let hiss = render(IDENTITY, &|_, _| [0.5; 3], [0.0, 0.5], 0.5, |_, _| false);
        assert_eq!(tracker.step(&flat, &stop), Err(LOST.to_string()));
        assert_eq!(tracker.step(&hiss, &stop), Err(LOST.to_string()));
        for seed in 1..=12 {
            let other = move |x: f64, y: f64| texture(y * 1.3, x * 0.8, f64::from(seed) * 3.7);
            let frame = render(IDENTITY, &other, [1.0, 0.0], 0.0, |_, _| false);
            let result = tracker.step(&frame, &stop);
            assert_eq!(result, Err(LOST.to_string()), "{planar} {seed}");
        }
        let gone = turned(300.0, 0.0, 0.0, 1.0);
        assert_eq!(tracker.step(&plain(gone), &stop), Err(LOST.to_string()));
        let truth = turned(1.2, 0.7, 1.0, 1.01);
        assert!(worst(tracker.step(&plain(truth), &stop).unwrap(), truth) < 0.1);
    }
}

#[test]
fn a_passing_cover_never_drags_the_match() {
    for planar in [false, true] {
        let stop = AgentCancel::default();
        let mut tracker = Tracker::new(&plain(IDENTITY), CENTER, &grid(15), planar).unwrap();
        let mut covered = 0.0;
        for i in 1..=20 {
            let truth = turned(0.3 * f64::from(i), 0.0, 0.5 * f64::from(i), 1.0);
            let share = 0.06 * f64::from(i);
            let edge = CENTER[0] + truth[0] - HALF + 2.0 * HALF * share;
            let frame = render(truth, &surface, [1.0, 0.0], 0.0, |x, _| x < edge);
            match tracker.step(&frame, &stop) {
                Ok(found) => {
                    assert!(worst(found, truth) < 0.5, "{planar} {share}");
                    covered = share;
                }
                Err(error) => assert_eq!(error, LOST),
            }
        }
        println!("passing cover planar={planar}: held to {covered:.2}");
        assert!((0.25..0.6).contains(&covered), "{covered}");
    }
}

#[test]
fn faint_grainy_detail_still_tracks() {
    let faint = |x: f64, y: f64| surface(x, y).map(|v| 0.5 + (v - 0.5) * 0.3);
    for (planar, limit) in [(false, 0.3), (true, 0.6)] {
        let path: Vec<_> = planar_path().into_iter().step_by(2).collect();
        let path = if planar { path } else { similarity_path() };
        follow(
            "faint",
            planar,
            &faint,
            &path[..6],
            |_| [1.0, 0.0],
            0.03,
            limit,
        );
    }
}

#[test]
fn small_regions_track_or_refuse() {
    for half in 3..=8 {
        for planar in [false, true] {
            let Ok(mut tracker) = Tracker::new(&plain(IDENTITY), CENTER, &grid(half), planar)
            else {
                assert!(half < 5, "{half} {planar}");
                continue;
            };
            let mut peak = 0.0_f64;
            for truth in &similarity_path()[..6] {
                let found = tracker
                    .step(&plain(*truth), &AgentCancel::default())
                    .unwrap();
                for [x, y, _] in grid(half) {
                    let (f, t) = (place(found, x, y), place(*truth, x, y));
                    peak = peak.max((f[0] - t[0]).hypot(f[1] - t[1]));
                }
            }
            println!("half {half} planar={planar}: {peak:.4} px");
            assert!(peak < 0.5);
        }
    }
}

#[test]
fn leaving_the_picture_is_lost() {
    for planar in [false, true] {
        let stop = AgentCancel::default();
        let mut tracker = Tracker::new(&plain(IDENTITY), CENTER, &grid(15), planar).unwrap();
        let mut lost = false;
        for i in 1..=16 {
            let truth = turned(10.0 * f64::from(i), 0.0, 0.0, 1.0);
            match tracker.step(&plain(truth), &stop) {
                Ok(found) => assert!(!lost && worst(found, truth) < 0.5, "{planar} {i}"),
                Err(error) => {
                    assert_eq!(error, LOST);
                    assert!(truth[0] > 110.0, "{planar} {i}");
                    lost = true;
                }
            }
        }
        assert!(lost);
    }
}

#[test]
fn weak_references_are_refused() {
    let refused = |paint: &Paint, planar: bool| {
        let image = render(IDENTITY, paint, [1.0, 0.0], 0.0, |_, _| false);
        Tracker::new(&image, CENTER, &grid(15), planar).err()
    };
    let plain_error = Some(PLAIN.to_string());
    for planar in [false, true] {
        assert_eq!(refused(&|_, _| [0.4; 3], planar), plain_error);
        assert_eq!(
            refused(&|x, _| [0.5 + 0.3 * (x * 0.4).sin(); 3], planar),
            plain_error
        );
        let rings = |x: f64, y: f64| [0.5 + 0.3 * (x.hypot(y) * 0.5).cos(); 3];
        assert_eq!(refused(&rings, planar), plain_error);
        let corner = |x: f64, y: f64| {
            if (x < 0.0) == (y < 0.0) {
                [0.8; 3]
            } else {
                [0.2; 3]
            }
        };
        assert_eq!(refused(&corner, planar), plain_error);
    }
    let first = plain(IDENTITY);
    let start = |center, probes: &[[f64; 3]]| Tracker::new(&first, center, probes, true).err();
    assert_eq!(start(CENTER, &grid(1)), Some(SMALL.to_string()));
    assert_eq!(start([-12.0, 70.0], &grid(15)), Some(OUTSIDE.to_string()));
    assert!(start([f64::NAN, 70.0], &grid(15)).is_some());
}

#[test]
fn cancelling_returns_no_pose() {
    let mut tracker = Tracker::new(&plain(IDENTITY), CENTER, &grid(15), true).unwrap();
    let stop = AgentCancel::default();
    stop.cancel();
    let truth = planar_path()[0];
    let result = tracker.step(&plain(truth), &stop);
    assert_eq!(result, Err(CANCELLED.to_string()));
    assert_eq!(tracker.pose.warp, IDENTITY);
    let found = tracker.step(&plain(truth), &AgentCancel::default());
    assert!(worst(found.unwrap(), truth) < 0.15);
}

#[test]
fn a_changed_or_torn_frame_is_refused() {
    let mut tracker = Tracker::new(&plain(IDENTITY), CENTER, &grid(15), false).unwrap();
    let mut frame = plain(IDENTITY);
    std::mem::swap(&mut frame.width, &mut frame.height);
    assert!(tracker.step(&frame, &AgentCancel::default()).is_err());
    std::mem::swap(&mut frame.width, &mut frame.height);
    frame.pixels.pop();
    assert!(tracker.step(&frame, &AgentCancel::default()).is_err());
}

#[test]
fn a_stationary_patch_can_change_exposure_before_moving() {
    let muted = |x: f64, y: f64| surface(x, y).map(|v| 0.3 + 0.4 * v);
    follow(
        "exposure step",
        true,
        &muted,
        &[IDENTITY, turned(1.0, 0.0, 0.0, 1.0)],
        |n| [1.0, if n == 0 { 0.0 } else { 0.22 }],
        0.0,
        0.35,
    );
}
