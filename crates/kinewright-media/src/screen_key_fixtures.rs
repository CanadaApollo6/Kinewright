//! MO5: a key that takes a lit green or blue screen out of the picture.
//!
//! The shader matches the CPU reference within R27's limits, set for MO2
//! before these ran: 1e-3 in linear light, and on the monitor 2 codes at most,
//! 1 at the 99th percentile and 0.25 on average. The quality of the key is
//! measured on a made-up shot whose matte and colours are known.

// Pixel arithmetic on a small raster.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]

use std::sync::Arc;

use half::f16;
use kinewright_core::{
    BlendMode, ClipContent, CompositeId, Effect, LinearRgbaImage, Operation, TimeCode,
};

use crate::{
    color_pipeline::{decode_bt709, encode_bt709},
    compositor::{Compositor, CompositorLayer, LayerMode, twin},
    frame::WorkingFrame,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{GREY, H, ORANGE, W, document, effect, matched, opacity, solid, working},
    mo5_fixtures::{exports_as_it_previews, moving},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    timeline::TransitionRenderParams,
};

type Rgb = [f32; 3];

const SCREEN: [u8; 3] = [46, 190, 72];
const BACKGROUND: [u8; 3] = [118, 92, 158];

fn linear(rgb: [u8; 3]) -> Rgb {
    rgb.map(|code| decode_bt709(f32::from(code) / 255.0))
}

/// A key on `rgb` by the screen, at the settings a new one starts with.
fn screen_key(id: u64, rgb: [u8; 3], more: &[(&str, i64)]) -> Effect {
    let [red, green, blue] = rgb.map(i64::from);
    let mut parameters = vec![
        ("key_red", red),
        ("key_green", green),
        ("key_blue", blue),
        ("method_token", 1),
    ];
    parameters.extend(more);
    effect(id, "chroma_key", &parameters)
}

/// A solid's colour in the codes a key stores, which are not a solid's own.
fn seen(rgb: [u8; 3]) -> [u8; 3] {
    working(rgb).map(|v| (encode_bt709(v) * 255.0).round() as u8)
}

/// 8-bit BT.709 codes as decoded footage reaches the compositor.
fn footage(width: u32, height: u32, codes: impl Iterator<Item = [u8; 3]>) -> WorkingFrame {
    let pixels = codes.flat_map(|rgb| {
        let [r, g, b] = linear(rgb).map(f16::from_f32);
        [r, g, b, f16::ONE]
    });
    WorkingFrame {
        width,
        height,
        pixels: Arc::new(pixels.collect()),
    }
}

fn plain((width, height): (u32, u32), rgb: [u8; 3]) -> WorkingFrame {
    let count = (width * height) as usize;
    footage(width, height, std::iter::repeat_n(rgb, count))
}

fn layers<'a>(
    behind: &'a WorkingFrame,
    picture: &'a WorkingFrame,
    effects: &'a [Effect],
) -> [CompositorLayer<'a, WorkingFrame>; 2] {
    let layer = |frame, effects| CompositorLayer {
        frame,
        effects,
        transition: TransitionRenderParams::default(),
        mode: LayerMode::NORMAL,
    };
    [layer(behind, &[]), layer(picture, effects)]
}

/// `picture` over a plain background, on the GPU and on the CPU reference.
fn composite(
    compositor: &Compositor,
    picture: &WorkingFrame,
    effects: &[Effect],
) -> [LinearRgbaImage; 2] {
    let size = (picture.width, picture.height);
    let behind = plain(size, BACKGROUND);
    let layers = layers(&behind, picture, effects);
    [
        compositor.render_working(size, &layers).expect("the GPU"),
        twin::render_working(size, &layers, None).expect("the reference"),
    ]
}

// ------------------------------------------------------------ the shot

const SHOT: [usize; 2] = [320, 180];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Screen,
    Skin,
    Hair,
    White,
    Grey,
    Yellow,
    Blue,
    Red,
}

const SKIN: [[u8; 3]; 7] = [
    [194, 150, 130],
    [115, 82, 68],
    [250, 214, 200],
    [224, 172, 105],
    [198, 134, 66],
    [93, 58, 41],
    [141, 85, 36],
];

/// A shot of a green screen lit unevenly, with everything a key finds hard:
/// strands of hair half a pixel to two pixels wide, arms smeared by motion
/// over 24 pixels, and screen light on every subject, most at the edge of a
/// face. It carries camera noise and is rounded to 8 bits.
struct Shot {
    picture: WorkingFrame,
    /// What is really there: the subject's own colour, how much of the pixel
    /// it covers, and what it mostly is.
    truth: Vec<(Rgb, f32, Kind)>,
}

/// What stands at a point, and how close to the edge of a face it is.
fn subject(x: f32, y: f32) -> Option<([u8; 3], Kind, f32)> {
    for (index, tone) in SKIN.iter().enumerate() {
        let centre = 26.0 + 44.0 * index as f32;
        let edge = ((x - centre) / 15.0).hypot((y - 52.0) / 20.0);
        if edge < 1.0 {
            return Some((*tone, Kind::Skin, edge));
        }
        let along = (34.0 - y) / 26.0;
        if along > 0.0 && along < 1.0 {
            for strand in 0_u8..7 {
                let lean = f32::from(strand) - 3.0;
                let half = 0.35 + 0.15 * f32::from(strand);
                let at = centre + lean * (4.0 + 3.0 * along) + 1.5 * (6.0 * along + lean).sin();
                if (x - at).abs() < half {
                    return Some(([48, 34, 28], Kind::Hair, 0.0));
                }
            }
        }
    }
    let shirts = [
        ([235, 235, 235], Kind::White),
        ([120, 120, 120], Kind::Grey),
        ([230, 200, 50], Kind::Yellow),
        ([40, 70, 170], Kind::Blue),
        ([190, 40, 40], Kind::Red),
    ];
    let inside = |index: usize| (1.0..34.0).contains(&(x - 12.0 - 62.0 * index as f32));
    let shirt = (0..5).find(|index| inside(*index))?;
    ((84.0..112.0).contains(&y)).then_some((shirts[shirt].0, shirts[shirt].1, 0.0))
}

/// The share of the shutter an arm covers a point for, as it moves 24 pixels.
fn arms(x: f32, y: f32) -> impl Iterator<Item = ([u8; 3], Kind, f32)> {
    let arms = [
        (SKIN[0], Kind::Skin, 40.0),
        (SKIN[1], Kind::Skin, 150.0),
        ([120, 120, 120], Kind::Grey, 250.0),
    ];
    arms.into_iter().filter_map(move |(tone, kind, start)| {
        let covered = (0_u8..16).filter(|step| {
            let left = start + (f32::from(*step) + 0.5) * 1.5;
            x > left && x < left + 26.0 && y > 130.0 && y < 164.0
        });
        let share = covered.count() as f32 / 16.0;
        (share > 0.0).then_some((tone, kind, share))
    })
}

impl Shot {
    fn new() -> Self {
        let [width, height] = SHOT;
        let screen = linear(SCREEN);
        let mut seed = 7_u32;
        let mut noise = move || {
            let mut sum = -1.5;
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
                sum += (seed >> 8) as f32 / 8_388_608.0;
            }
            sum * 0.008
        };
        let mut codes = Vec::with_capacity(width * height);
        let mut truth = Vec::with_capacity(width * height);
        for index in 0..width * height {
            let (x, y) = ((index % width) as f32, (index / width) as f32);
            let (across, down) = (x / width as f32, y / height as f32);
            // A third darker in the far corner than at the brightest.
            let lit = 0.88 + 0.18 * ((across - 0.4) * 4.0).cos() * ((down - 0.5) * 2.5).cos()
                - 0.22 * across * down;
            let tint = [1.0 + 0.1 * (down - 0.5), 1.0, 1.0 + 0.15 * (across - 0.5)];
            let (mut colour, mut lit_colour, mut cover) = ([0.0; 3], [0.0; 3], 0.0);
            let mut kind = (Kind::Screen, 0.0);
            let mut add = |tone: [u8; 3], what: Kind, edge: f32, share: f32| {
                let spill = if what == Kind::Skin {
                    0.03 + 0.1 * edge.powi(4)
                } else {
                    0.04
                };
                let own = linear(tone);
                for c in 0..3 {
                    colour[c] += share * own[c];
                    lit_colour[c] += share * (own[c] + spill * screen[c]);
                }
                cover += share;
                if share > kind.1 {
                    kind = (what, share);
                }
            };
            for sample in 0_u8..16 {
                let step = |n: u8| (f32::from(n) + 0.5) / 4.0;
                if let Some((tone, what, edge)) =
                    subject(x + step(sample % 4), y + step(sample / 4))
                {
                    add(tone, what, edge, 1.0 / 16.0);
                }
            }
            for (tone, what, share) in arms(x + 0.5, y + 0.5) {
                add(tone, what, 0.5, share);
            }
            codes.push(std::array::from_fn(|c| {
                let light = lit_colour[c] + (1.0 - cover) * screen[c] * lit * tint[c];
                let code = (encode_bt709(light) + noise()).clamp(0.0, 1.0);
                (code * 255.0).round() as u8
            }));
            let own = colour.map(|v| if cover > 0.0 { v / cover } else { 0.0 });
            truth.push((own, cover, kind.0));
        }
        let picture = footage(width as u32, height as u32, codes.into_iter());
        Self { picture, truth }
    }

    /// How far a key is from the truth.
    fn measure(&self, compositor: &Compositor, key: &Effect) -> Quality {
        // The key over black and over white gives back its colour and matte.
        let over = |code: u8| {
            let size = (self.picture.width, self.picture.height);
            let behind = plain(size, [code; 3]);
            let layers = layers(&behind, &self.picture, std::slice::from_ref(key));
            let image = compositor.render_working(size, &layers);
            image.expect("the GPU").pixels
        };
        let (black, white) = (over(0), over(255));
        let background = linear(BACKGROUND);
        let mut quality = Quality::default();
        for ((own, cover, kind), (dark, light)) in
            self.truth.iter().zip(black.chunks(4).zip(white.chunks(4)))
        {
            let alpha = 1.0 - (light[1] - dark[1]);
            let error = (alpha - cover).abs();
            let shown: Rgb = std::array::from_fn(|c| dark[c] + (1.0 - alpha) * background[c]);
            let wanted: Rgb =
                std::array::from_fn(|c| own[c] * cover + (1.0 - cover) * background[c]);
            quality.matte.add(error);
            quality.picture.add(difference(shown, wanted));
            if *cover >= 0.98 {
                quality.subject.add(error);
                let colour = difference(std::array::from_fn(|c| dark[c] / alpha.max(0.01)), *own);
                match kind {
                    Kind::Skin => quality.skin.add(colour),
                    Kind::Yellow => quality.yellow.add(colour),
                    Kind::White | Kind::Grey => quality.neutral.add(colour),
                    _ => {}
                }
            } else if *cover <= 0.02 {
                quality.screen.add(error);
            } else {
                quality.edge.add(error);
                quality.edge_picture.add(difference(shown, wanted));
            }
        }
        quality
    }
}

#[derive(Default)]
struct Mean(f32, f32);

impl Mean {
    fn add(&mut self, value: f32) {
        self.0 += value;
        self.1 += 1.0;
    }

    fn get(&self) -> f32 {
        self.0 / self.1.max(1.0)
    }
}

/// Mean errors: mattes from 0 to 1, colours in CIELAB ΔE.
#[derive(Default)]
struct Quality {
    matte: Mean,
    edge: Mean,
    subject: Mean,
    screen: Mean,
    picture: Mean,
    edge_picture: Mean,
    skin: Mean,
    neutral: Mean,
    yellow: Mean,
}

impl Quality {
    fn print(&self, label: &str) {
        println!(
            "MO5_KEY {label}: matte={:.4} edge={:.4} subject={:.4} screen={:.4} \
             picture_dE={:.2} edge_dE={:.2} skin_dE={:.2} neutral_dE={:.2} yellow_dE={:.2}",
            self.matte.get(),
            self.edge.get(),
            self.subject.get(),
            self.screen.get(),
            self.picture.get(),
            self.edge_picture.get(),
            self.skin.get(),
            self.neutral.get(),
            self.yellow.get(),
        );
    }
}

/// CIELAB ΔE (1976) between two linear Rec.709 colours.
fn difference(a: Rgb, b: Rgb) -> f32 {
    let lab = |rgb: Rgb| {
        let [r, g, b] = rgb.map(|v| v.max(0.0));
        let f = |v: f32| {
            if v > 0.008_856 {
                v.cbrt()
            } else {
                7.787 * v + 16.0 / 116.0
            }
        };
        let x = f((0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.9505);
        let y = f(0.2126 * r + 0.7152 * g + 0.0722 * b);
        let z = f((0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.089);
        [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
    };
    let (a, b) = (lab(a), lab(b));
    (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f32>().sqrt()
}

/// The old key at the settings a new one had, and at the best a search over
/// its three controls finds for this shot, against the new one untouched.
#[test]
fn the_screen_key_beats_the_old_key_on_a_hard_shot() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let shot = Shot::new();
    let old = |more: &[(&str, i64)]| {
        let [red, green, blue] = SCREEN.map(i64::from);
        let mut parameters = vec![("key_red", red), ("key_green", green), ("key_blue", blue)];
        parameters.extend(more);
        effect(1, "chroma_key", &parameters)
    };
    let before = shot.measure(&compositor, &old(&[]));
    before.print("old, untouched");
    let mut tuned: Option<(Quality, [i64; 3])> = None;
    for threshold in [8, 11, 14, 17, 20, 23, 26] {
        for softness in [4, 12, 20, 28, 36, 44, 52] {
            let spill = 100;
            let found = shot.measure(
                &compositor,
                &old(&[
                    ("threshold_percent", threshold),
                    ("softness_percent", softness),
                    ("spill_percent", spill),
                ]),
            );
            if tuned
                .as_ref()
                .is_none_or(|(best, _)| found.edge_picture.get() < best.edge_picture.get())
            {
                tuned = Some((found, [threshold, softness, spill]));
            }
        }
    }
    let (tuned, settings) = tuned.expect("a best setting");
    tuned.print(&format!("old, tuned to {settings:?}"));
    let after = shot.measure(&compositor, &screen_key(1, SCREEN, &[]));
    after.print("screen, untouched");

    // The matte, along edges and in the whole.
    assert!(after.edge.get() < 0.11, "edge {}", after.edge.get());
    assert!(after.edge.get() < 0.75 * before.edge.get().min(tuned.edge.get()));
    assert!(after.matte.get() < 0.03, "matte {}", after.matte.get());
    // Nobody has a hole in them, whatever colour they wear.
    assert!(after.subject.get() < 0.002, "{}", after.subject.get());
    assert!(after.yellow.get() < 2.5, "yellow {}", after.yellow.get());
    // Skin is closer to its own colour, and the picture as a whole is.
    assert!(after.skin.get() < 0.85 * tuned.skin.get().min(before.skin.get()));
    assert!(after.edge_picture.get() < 0.65 * tuned.edge_picture.get());
    assert!(after.edge_picture.get() < 0.35 * before.edge_picture.get());
}

/// Skin with no screen light on it stays what it was, at any setting of the
/// matte, so there is nothing to undo on a well lit shot.
#[test]
fn clean_skin_keeps_its_colour() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let picture = footage(7, 1, SKIN.into_iter());
    for removal in [0, 25, 90] {
        let key = screen_key(1, SCREEN, &[("screen_removal_percent", removal)]);
        let [kept, _] = composite(&compositor, &picture, &[key]);
        let [plain, _] = composite(&compositor, &picture, &[]);
        for (tone, (a, b)) in SKIN
            .iter()
            .zip(kept.pixels.chunks(4).zip(plain.pixels.chunks(4)))
        {
            let moved = difference([a[0], a[1], a[2]], [b[0], b[1], b[2]]);
            assert!(moved < 1.5, "{tone:?} moved by {moved}");
        }
    }
}

/// The shader is the reference on the shot, for green, blue and red screens
/// and every control at its ends.
#[test]
fn the_screen_key_looks_like_the_reference() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let shot = Shot::new().picture;
    let turned = |order: [usize; 3]| WorkingFrame {
        pixels: Arc::new(
            (shot.pixels.as_chunks::<4>().0.iter())
                .flat_map(|p| [p[order[0]], p[order[1]], p[order[2]], p[3]])
                .collect(),
        ),
        ..shot.clone()
    };
    let [r, g, b] = SCREEN;
    let mut cases = Vec::new();
    for more in [
        &[][..],
        &[
            ("screen_removal_percent", 0),
            ("screen_softness_percent", 100),
        ],
        &[
            ("screen_removal_percent", 95),
            ("screen_softness_percent", 0),
        ],
        &[
            ("screen_removal_percent", 40),
            ("screen_softness_percent", 30),
        ],
        &[("screen_spill_percent", 0)],
        &[("screen_balance_percent", 0)],
        &[
            ("screen_balance_percent", 100),
            ("screen_spill_percent", 60),
        ],
    ] {
        cases.push((shot.clone(), screen_key(1, SCREEN, more)));
    }
    cases.push((turned([0, 2, 1]), screen_key(1, [r, b, g], &[])));
    cases.push((turned([1, 0, 2]), screen_key(1, [g, r, b], &[])));
    // Keys nobody would pick: a grey one leaves the picture alone.
    cases.push((shot.clone(), screen_key(1, [128, 128, 128], &[])));
    cases.push((shot.clone(), screen_key(1, [0, 200, 200], &[])));
    let mut worst = 0.0_f32;
    for (index, (picture, key)) in cases.iter().enumerate() {
        let [gpu, reference] = composite(&compositor, picture, std::slice::from_ref(key));
        for (a, e) in gpu.pixels.iter().zip(&reference.pixels) {
            worst = worst.max((a - e).abs());
            assert!(
                (a - e).abs() <= 1e-3 * e.abs().max(1.0),
                "case {index}: {a} vs {e}"
            );
        }
    }
    println!("MO5_KEY_TWIN worst={worst}");
    let grey = &cases[9];
    let plain = composite(&compositor, &grey.0, &[]);
    let keyed = composite(&compositor, &grey.0, std::slice::from_ref(&grey.1));
    assert_eq!(plain[0].pixels, keyed[0].pixels);
}

/// Everything under the screen key's own controls leaves an old key's picture
/// bit for bit as it was.
#[test]
fn an_old_key_keeps_its_look() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let picture = Shot::new().picture;
    let old = [("key_red", 46), ("key_green", 190), ("key_blue", 72)];
    let plain = effect(1, "chroma_key", &old);
    let mut set = old.to_vec();
    set.extend([
        ("method_token", 0),
        ("screen_removal_percent", 70),
        ("screen_softness_percent", 10),
        ("screen_spill_percent", 0),
        ("screen_balance_percent", 0),
    ]);
    let [before, reference] = composite(&compositor, &picture, &[plain]);
    let [after, _] = composite(&compositor, &picture, &[effect(1, "chroma_key", &set)]);
    assert_eq!(before.pixels, after.pixels);
    for (a, e) in before.pixels.iter().zip(&reference.pixels) {
        assert!((a - e).abs() <= 1e-3, "{a} vs {e}");
    }
}

/// A subject whose edges keep their colour through 4:2:0 video, which halves
/// the colour's resolution: orange on green is 18 codes off by that alone.
const SUBJECT: [u8; 3] = [200, 160, 140];

/// A shot with a green screen in it, keyed as a whole: a soft shape going
/// across, over grey.
fn keyed_shot() -> kinewright_core::Document {
    let ellipse = [
        ("window_count", 1),
        ("window0_shape_token", 2),
        ("window0_feather_basis_points", 9_000),
    ];
    let shape = moving(
        effect(1, "mask", &ellipse),
        "window0_center_x_basis_points",
        2_000,
        8_000,
    );
    let clips = vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, SCREEN, BlendMode::Normal, vec![]),
        solid(3, SUBJECT, BlendMode::Normal, vec![shape]),
    ];
    let mut document = document(clips);
    document.fps = kinewright_core::Rational::new(10, 1).expect("a frame rate");
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Screen".to_owned(),
        clips: vec![kinewright_core::ClipId(2), kinewright_core::ClipId(3)],
    }
    .apply(&mut document)
    .expect("a shot");
    let mut clips = (document.tracks.iter_mut()).flat_map(|track| &mut track.clips);
    let shot = clips
        .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .expect("the shot's clip");
    let key = moving(
        screen_key(7, seen(SCREEN), &[]),
        "screen_removal_percent",
        10,
        60,
    );
    shot.effects = vec![key, opacity(8, 90)];
    document.validate().expect("a legal project");
    document
}

/// The key works on a composite shot, with keys and opacity, and what is
/// previewed is what is exported.
#[test]
fn a_keyed_shot_exports_as_it_previews() {
    let Some(mut r) = fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture) else {
        return;
    };
    let document = keyed_shot();
    let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
    for at in [0, 4, 8] {
        let image = r
            .render_working(&document, TimeCode(at), (W, H), scale, strategy)
            .expect("the shot renders");
        let corner = ((H - 1) * W * 4) as usize;
        let middle = ((H / 2 * W + W / 2) * 4) as usize;
        let (behind, shape) = (working(GREY), working(SUBJECT));
        for c in 0..3 {
            // Opacity does not bring the screen back.
            assert!((image.pixels[corner + c] - behind[c]).abs() < 2e-3);
            if at == 4 {
                let over = 0.9 * shape[c] + 0.1 * behind[c];
                assert!((image.pixels[middle + c] - over).abs() < 2e-3);
            }
        }
    }
    exports_as_it_previews(&mut r, &document);
}

/// The picture a key's colour is picked from is the clip's own, whatever the
/// key, a mask, opacity, a matte or another clip hides of it.
#[test]
fn the_picture_to_pick_from_shows_the_screen() {
    let Some(mut r) = fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture) else {
        return;
    };
    let hidden = effect(9, "mask", &[("window_count", 1)]);
    let effects = vec![screen_key(7, seen(SCREEN), &[]), opacity(8, 20), hidden];
    let document = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, SCREEN, BlendMode::Multiply, effects),
        solid(3, ORANGE, BlendMode::Normal, vec![]),
    ]);
    let shown = kinewright_core::unkeyed_picture(&document, kinewright_core::ClipId(2));
    let image = matched(&mut r, &shown.expect("the clip"), 4, "unkeyed");
    for pixel in image.pixels.as_chunks::<4>().0 {
        for (shown, wanted) in pixel.iter().zip(working(SCREEN)) {
            assert!((shown - wanted).abs() < 2e-3);
        }
    }
}

/// The matte on its own is how much of the picture the key keeps.
#[test]
fn the_key_view_shows_the_matte() {
    let Some(mut r) = fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture) else {
        return;
    };
    // About halfway between the screen and the grey.
    let half = [94, 162, 104];
    let above = |[r, g, b]: Rgb| g - f32::midpoint(r, b);
    let kept = 1.0 - above(working(half)) / above(working(SCREEN));
    for (rgb, wanted) in [
        (SCREEN, 0.0),
        (GREY, 255.0),
        (half, 255.0 * (kept - 0.25) / (0.75 * 0.9)),
    ] {
        let clip = solid(
            2,
            rgb,
            BlendMode::Normal,
            vec![screen_key(7, seen(SCREEN), &[]), opacity(8, 20)],
        );
        let document = document(vec![solid(1, GREY, BlendMode::Normal, vec![]), clip]);
        let matte = crate::mask_window_fixtures::coverage(&mut r, &document, 7).expect("a matte");
        let seen = f32::from(matte[matte.len() / 2]);
        assert!((seen - wanted).abs() <= 3.0, "{rgb:?}: {seen} for {wanted}");
    }
}
