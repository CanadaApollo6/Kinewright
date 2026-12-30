//! MO3: what a composite shot renders.
//!
//! The rule under test is one sentence: a shot looks like its layers would
//! have looked on the timeline, as long as none of them blends with something
//! that stayed outside. The rest pins what a layer sees inside a shot, where
//! there may be nothing below it.

use kinewright_core::{
    BlendMode, Clip, ClipContent, ClipId, CompositeId, DeliveryAspect, DeliveryVariant, Document,
    LinearRgbaImage, MediaError, Operation, TimeCode, TitleAlignment,
    document_for_delivery_variant,
};

use crate::{
    compositor::GpuContext,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_bench::run,
    mo2_fixtures::{adjustment, clip, document, effect, solid, title_clip, with_transition},
    perf_fixtures::{Workload, blend_heavy},
    render::{DecodeStrategy, FrameRenderer, FrameSizes, RenderScale, reader_demand},
    test_support::TempDirectory,
};

const GREY: [u8; 3] = [0x80, 0x80, 0x80];
const ORANGE: [u8; 3] = [0xF0, 0x90, 0x30];
const BLUE: [u8; 3] = [0x30, 0x60, 0xF0];
const WHITE: [u8; 3] = [0xFF; 3];

fn renderer(gpu: GpuContext) -> FrameRenderer {
    FrameRenderer::legacy_fixture(gpu)
}

pub(crate) fn working(
    renderer: &mut FrameRenderer,
    document: &Document,
    at: i64,
) -> LinearRgbaImage {
    try_working(renderer, document, at).expect("the frame renders")
}

fn try_working(
    renderer: &mut FrameRenderer,
    document: &Document,
    at: i64,
) -> Result<LinearRgbaImage, MediaError> {
    renderer.render_working(
        document,
        TimeCode(at),
        document.resolution,
        RenderScale::FullResolution,
        DecodeStrategy::Seek,
    )
}

/// The document with `clips` made into a shot called `id`.
pub(crate) fn grouped(document: &Document, id: u64, clips: &[u64]) -> Document {
    let mut grouped = document.clone();
    Operation::MakeComposite {
        composite: CompositeId(id),
        name: format!("Shot {id}"),
        clips: clips.iter().copied().map(ClipId).collect(),
    }
    .apply(&mut grouped)
    .expect("the clips make a shot");
    grouped.validate().expect("a valid document");
    grouped
}

/// The clip showing shot `id` on the main timeline.
pub(crate) fn shot_clip(document: &mut Document, id: u64) -> &mut Clip {
    document
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.content == ClipContent::Composite(CompositeId(id)))
        .expect("the shot is on the timeline")
}

/// The largest difference between two frames, in linear light.
pub(crate) fn difference(actual: &LinearRgbaImage, expected: &LinearRgbaImage) -> f32 {
    assert_eq!(
        (actual.width, actual.height),
        (expected.width, expected.height)
    );
    actual
        .pixels
        .iter()
        .zip(&expected.pixels)
        .map(|(a, e)| (a - e).abs())
        .fold(0.0, f32::max)
}

/// One storage step of the half-float working frame near 1.0.
pub(crate) const ONE_STEP: f32 = 1.0 / 1024.0;

fn pixel(image: &LinearRgbaImage, x: u32, y: u32) -> [f32; 3] {
    let index = ((y * image.width + x) * 4) as usize;
    [
        image.pixels[index],
        image.pixels[index + 1],
        image.pixels[index + 2],
    ]
}

fn close(actual: [f32; 3], expected: [f32; 3], label: &str) {
    for (a, e) in actual.iter().zip(expected) {
        assert!(
            (a - e).abs() <= 2.0e-3,
            "{label}: {actual:?} vs {expected:?}"
        );
    }
}

fn linear(rgb: [u8; 3]) -> [f32; 3] {
    let mut renderer = renderer(fixture_gpu_or_skip().expect("a GPU"));
    let plate = document(vec![solid(1, rgb, BlendMode::Normal, vec![])]);
    pixel(&working(&mut renderer, &plate, 4), 80, 44)
}

/// Seven layers over real footage, with every kind of source, blend, grade and
/// transition the renderer has: grouped whole, in part, and in shots within
/// shots, they render as they did flat.
#[test]
fn mo3_a_shot_renders_as_its_layers_did_flat() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let directory = TempDirectory::new("mo3-flat");
    let (flat, lut, _media) = crate::preview::tests::c5_document(&directory);
    let mut renderer = renderer(gpu);
    renderer.set_lut_library(lut);
    // Clip 4 lies between; 6 is a title that crossfades in; 2 pushes in what
    // is below it and 3, 5 and 7 read it, so they need the footage with them.
    let whole = grouped(&flat, 1, &[1, 2, 3, 4, 5, 6, 7]);
    let lower = grouped(&flat, 1, &[1, 2, 3]);
    let title = grouped(&flat, 1, &[6]);
    let inner = grouped(&lower, 2, &[shot_clip(&mut lower.clone(), 1).id.0, 4, 5]);
    let nested = grouped(&inner, 3, &[shot_clip(&mut inner.clone(), 2).id.0, 6, 7]);
    for at in [0, 3, 4, 5, 8, 12, 23] {
        let expected = working(&mut renderer, &flat, at);
        for (label, shot) in [
            ("whole", &whole),
            ("lower", &lower),
            ("title", &title),
            ("nested", &nested),
        ] {
            let actual = working(&mut renderer, shot, at);
            let worst = difference(&actual, &expected);
            println!("MO3_FLAT shot={label};at={at};worst={worst:e}");
            assert!(worst <= ONE_STEP, "{label} at {at}: {worst}");
        }
    }
}

/// Delivered in another shape, a shot still looks like its layers would have:
/// footage fills the new frame and titles are set again for it.
#[test]
fn mo3_a_shot_is_delivered_in_another_shape_like_its_layers() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let directory = TempDirectory::new("mo3-vertical");
    let (flat, lut, _media) = crate::preview::tests::c5_document(&directory);
    let mut renderer = renderer(gpu);
    renderer.set_lut_library(lut);
    let whole = grouped(&flat, 1, &[1, 2, 3, 4, 5, 6, 7]);
    let nested = grouped(&whole, 2, &[shot_clip(&mut whole.clone(), 1).id.0]);
    let deliver = |document: &Document| {
        document_for_delivery_variant(
            document,
            DeliveryVariant::centered(DeliveryAspect::Vertical),
        )
        .expect("a vertical version")
    };
    let master = working(&mut renderer, &flat, 8);
    let flat = deliver(&flat);
    for at in [4, 8] {
        let expected = working(&mut renderer, &flat, at);
        assert!(expected.height > expected.width && master.width > master.height);
        for (label, shot) in [("whole", &whole), ("nested", &nested)] {
            let worst = difference(&working(&mut renderer, &deliver(shot), at), &expected);
            println!("MO3_VERTICAL shot={label};at={at};worst={worst:e}");
            assert!(worst <= ONE_STEP, "{label} at {at}: {worst}");
        }
    }
}

/// Playback takes every video frame from the readers and has no other way to get
/// one, so a shot must ask them for what its layers did, lookahead included.
#[test]
fn mo3_a_shot_asks_the_readers_for_its_footage() {
    let _ = crate::initialize_ffmpeg();
    let directory = TempDirectory::new("mo3-demand");
    let (flat, _lut, _media) = crate::preview::tests::c5_document(&directory);
    let shot = grouped(&flat, 1, &[1, 2, 3, 4, 5, 6, 7]);
    let nested = grouped(&shot, 2, &[shot_clip(&mut shot.clone(), 1).id.0]);
    let scale = RenderScale::Proxy { max_width: 1_280 };
    let raster = scale.output_resolution(flat.resolution);
    let ask = |document: &Document, at: i64| {
        let mut sizes = FrameSizes::default();
        let demand = reader_demand(document, TimeCode(at), raster, scale, 6, &mut sizes)
            .expect("the readers can serve it");
        let ahead: Vec<_> = (demand.required.iter())
            .map(|(source, _)| demand.sources[source].1.clone())
            .collect();
        (demand.required, ahead, demand.in_points, demand.generated)
    };
    let mut footage = 0;
    for at in 0..flat.duration.0 {
        let expected = ask(&flat, at);
        footage += expected.0.len();
        assert!(ask(&shot, at) == expected, "one shot, frame {at}");
        assert!(ask(&nested, at) == expected, "a shot in a shot, frame {at}");
    }
    assert!(footage > 0, "the fixture shows footage");
}

/// The time one composited frame takes for the same layers laid out flat, in a
/// shot, and in a shot within a shot. Alternating the three keeps a slow spell
/// on the machine from falling on one of them.
#[test]
#[ignore = "MO3 perf lane: cargo test --release -p kinewright-media --lib mo3_a_shot_plays -- --ignored --nocapture"]
fn mo3_a_shot_plays_as_smoothly_as_its_layers() {
    let Workload(flat, _media) = blend_heavy(60);
    let ids: Vec<u64> = (flat.tracks.iter())
        .flat_map(|track| &track.clips)
        .map(|clip| clip.id.0)
        .collect();
    let shot = grouped(&flat, 1, &ids);
    let nested = grouped(&shot, 2, &[shot_clip(&mut shot.clone(), 1).id.0]);
    let software = std::env::var("MO3_SOFTWARE").is_ok();
    let mut means = [0.0; 3];
    for round in 0..2 {
        for (index, document) in [&flat, &shot, &nested].into_iter().enumerate() {
            let gpu = GpuContext::headless(software).expect("an adapter");
            let run = run(&gpu, document, std::time::Duration::ZERO, true);
            println!(
                "MO3_PERF round={round} nested={index} dims={:?} mean_ms={:.2} p95_ms={:.2} peak_mib={}",
                run.dims,
                run.mean_ms,
                run.p95_ms,
                gpu.ledger().peak_bytes() >> 20
            );
            means[index] += run.mean_ms / 2.0;
        }
    }
    println!("MO3_PERF means_ms={means:.2?}");
    // Drawing a shot is one more pass at the size of the frame.
    assert!(means[1] <= means[0] * 1.25, "a shot: {means:.2?}");
    assert!(means[2] <= means[0] * 1.5, "a shot in a shot: {means:.2?}");
}

/// A shot keeps its transparency: several see-through layers grouped together
/// cover what is below exactly as they did one by one.
#[test]
fn mo3_a_see_through_shot_covers_as_its_layers_did() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let half = |id, rgb, x| {
        let layer = [("scale_percent", 50), ("x_percent", x)];
        let effects = vec![
            effect(1, "transform", &layer),
            effect(2, "opacity", &[("percent", 50)]),
        ];
        solid(id, rgb, BlendMode::Normal, effects)
    };
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        half(2, ORANGE, -10),
        half(3, BLUE, 10),
        title_clip(4, kinewright_core::TitlePosition::Center, vec![]),
    ]);
    let mut shot = grouped(&flat, 1, &[2, 3, 4]);
    let composed = working(&mut renderer, &shot, 4);
    let worst = difference(&composed, &working(&mut renderer, &flat, 4));
    for track in shot.tracks.iter_mut().chain(&mut shot.composites[0].tracks) {
        for clip in &mut track.clips {
            clip.effects.push(effect(3, "crop", &[]));
        }
    }
    let general = working(&mut renderer, &shot, 4);
    assert!(
        composed.pixels == general.pixels,
        "a neutral crop changed the shot"
    );
    println!("MO3_SEE_THROUGH worst={worst:e}");
    assert!(worst <= 2.0 * ONE_STEP, "{worst}");
}

/// A lower third keeps its edge inside a shot, at the margin of the frame.
#[test]
fn mo3_an_aligned_title_keeps_its_edge_inside_a_shot() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    for alignment in [TitleAlignment::Left, TitleAlignment::Right] {
        let mut lower_third = title_clip(1, kinewright_core::TitlePosition::LowerThird, vec![]);
        let ClipContent::Title(title) = &mut lower_third.content else {
            unreachable!("a title clip");
        };
        title.alignment = alignment;
        let flat = document(vec![lower_third]);
        let shot = grouped(&flat, 1, &[1]);
        let frame = working(&mut renderer, &shot, 4);
        let worst = difference(&frame, &working(&mut renderer, &flat, 4));
        assert!(worst <= ONE_STEP, "{alignment:?}: {worst}");
        // Nothing of so short a title reaches the middle of the frame.
        let lit: Vec<u32> = (0..frame.height)
            .flat_map(|y| (0..frame.width).map(move |x| (x, y)))
            .filter(|(x, y)| pixel(&frame, *x, *y)[1] > 0.05)
            .map(|(x, _)| x)
            .collect();
        let middle = frame.width / 2;
        assert!(!lit.is_empty(), "{alignment:?} draws");
        assert!(
            lit.iter()
                .all(|x| (*x < middle) == (alignment == TitleAlignment::Left)),
            "{alignment:?} drew at {lit:?}"
        );
    }
}

/// Inside a shot a blend mode acts only where there is something below it, in
/// proportion to how much; elsewhere the layer is simply there.
#[test]
fn mo3_a_blend_inside_a_shot_needs_something_below_it() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let narrow = vec![
        effect(1, "transform", &[("scale_x_percent", 50)]),
        effect(2, "opacity", &[("percent", 50)]),
    ];
    let flat = document(vec![
        solid(1, WHITE, BlendMode::Normal, vec![]),
        solid(2, ORANGE, BlendMode::Normal, narrow),
        solid(3, BLUE, BlendMode::Multiply, vec![]),
    ]);
    let shot = grouped(&flat, 1, &[2, 3]);
    let frame = working(&mut renderer, &shot, 4);
    let (orange, blue) = (linear(ORANGE), linear(BLUE));
    // Beside the orange card there is nothing to multiply with.
    close(pixel(&frame, 4, 44), blue, "over nothing");
    // The card is half there, so half of the multiply is.
    let over_card = std::array::from_fn(|c| 0.5 * blue[c] + 0.5 * blue[c] * orange[c]);
    close(pixel(&frame, 80, 44), over_card, "over the card");
}

/// An adjustment inside a shot grades the shot's own layers and leaves its
/// transparency alone, part-way through a fade too.
#[test]
fn mo3_an_adjustment_inside_a_shot_stays_inside_it() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let card = |effects: Vec<_>| {
        let mut all = vec![
            effect(1, "transform", &[("scale_percent", 50)]),
            effect(2, "opacity", &[("percent", 50)]),
        ];
        all.extend(effects);
        solid(2, ORANGE, BlendMode::Normal, all)
    };
    let look = || effect(3, "primary_correction", &[("exposure_milli_stops", -1_000)]);
    let plate = || solid(1, GREY, BlendMode::Normal, vec![]);
    let graded = document(vec![plate(), card(vec![look()])]);
    let flat = document(vec![
        plate(),
        card(vec![]),
        adjustment(3, BlendMode::Normal, vec![look()]),
    ]);
    let shot = grouped(&flat, 1, &[2, 3]);
    let worst = difference(
        &working(&mut renderer, &shot, 4),
        &working(&mut renderer, &graded, 4),
    );
    println!("MO3_ADJUSTMENT worst={worst:e}");
    assert!(worst <= 2.0 * ONE_STEP, "{worst}");
    assert!(
        difference(
            &working(&mut renderer, &flat, 4),
            &working(&mut renderer, &shot, 4)
        ) > 0.1,
        "flat, the same adjustment also grades the plate"
    );

    // Part-way through a crossfade the look is part-way there, and the card is
    // as see-through as ever.
    let fading = document(vec![
        plate(),
        card(vec![]),
        with_transition(
            adjustment(3, BlendMode::Normal, vec![look()]),
            "crossfade",
            9,
        ),
    ]);
    let fading = grouped(&fading, 1, &[2, 3]);
    let plain = document(vec![plate(), card(vec![])]);
    let ends = [&plain, &graded].map(|end| pixel(&working(&mut renderer, end, 4), 80, 44));
    let middle = std::array::from_fn(|c| f32::midpoint(ends[0][c], ends[1][c]));
    close(
        pixel(&working(&mut renderer, &fading, 4), 80, 44),
        middle,
        "half faded in",
    );
}

/// An adjustment that blends does so whole wherever the shot has a picture,
/// however see-through: its source is that picture, so none of it is over
/// nothing.
#[test]
fn mo3_an_adjustment_blends_whole_over_a_see_through_card() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let half = vec![effect(1, "opacity", &[("percent", 50)])];
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, ORANGE, BlendMode::Normal, half),
        adjustment(3, BlendMode::Multiply, vec![]),
    ]);
    let shot = grouped(&flat, 1, &[2, 3]);
    let (grey, orange) = (linear(GREY), linear(ORANGE));
    let squared = std::array::from_fn(|c| 0.5 * orange[c] * orange[c] + 0.5 * grey[c]);
    let frame = working(&mut renderer, &shot, 4);
    close(
        pixel(&frame, 80, 44),
        squared,
        "a half-there card, multiplied",
    );
}

/// A push inside a shot moves the shot's layers and leaves nothing behind
/// where there was nothing.
#[test]
fn mo3_a_push_inside_a_shot_keeps_what_is_empty_empty() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let strip = |id, rgb| {
        let narrow = effect(1, "transform", &[("scale_y_percent", 50)]);
        solid(id, rgb, BlendMode::Normal, vec![narrow])
    };
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        strip(2, ORANGE),
        with_transition(strip(3, BLUE), "push_left", 9),
    ]);
    let shot = grouped(&flat, 1, &[2, 3]);
    let frame = working(&mut renderer, &shot, 4);
    let grey = linear(GREY);
    close(pixel(&frame, 80, 4), grey, "above the strips");
    close(pixel(&frame, 80, 84), grey, "below the strips");
    close(pixel(&frame, 20, 44), linear(BLUE), "arriving");
    close(pixel(&frame, 140, 44), linear(ORANGE), "leaving");
}

/// The clip showing a shot takes effects, blends and fades like any clip.
#[test]
fn mo3_a_shot_is_graded_moved_and_blended_like_a_clip() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let effects = || {
        vec![
            effect(1, "primary_correction", &[("exposure_milli_stops", -1_000)]),
            effect(2, "transform", &[("scale_percent", 50), ("x_percent", 20)]),
            effect(3, "opacity", &[("percent", 60)]),
        ]
    };
    let plate = || solid(1, GREY, BlendMode::Normal, vec![]);
    let direct = document(vec![
        plate(),
        with_transition(
            solid(2, ORANGE, BlendMode::Screen, effects()),
            "crossfade",
            5,
        ),
    ]);
    let mut shot = grouped(
        &document(vec![plate(), solid(2, ORANGE, BlendMode::Normal, vec![])]),
        1,
        &[2],
    );
    let showing = shot_clip(&mut shot, 1);
    showing.effects = effects();
    showing.blend_mode = BlendMode::Screen;
    let shot = {
        let showing = with_transition(shot_clip(&mut shot, 1).clone(), "crossfade", 5);
        *shot_clip(&mut shot, 1) = showing;
        shot
    };
    shot.validate().expect("a valid document");
    for at in [0, 2, 4, 8] {
        let worst = difference(
            &working(&mut renderer, &shot, at),
            &working(&mut renderer, &direct, at),
        );
        println!("MO3_OUTER at={at};worst={worst:e}");
        assert!(worst <= ONE_STEP, "at {at}: {worst}");
    }
}

/// A shot plays from the frame its clip starts at, at the clip's speed, and
/// shows nothing past its contents.
#[test]
fn mo3_a_shot_clip_trims_and_retimes_the_shot() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let mut first = solid(2, ORANGE, BlendMode::Normal, vec![]);
    first.source_range = TimeCode(0)..TimeCode(4);
    let mut second = solid(3, BLUE, BlendMode::Normal, vec![]);
    second.source_range = TimeCode(0)..TimeCode(3);
    second.timeline_start = TimeCode(4);
    let mut flat = document(vec![solid(1, GREY, BlendMode::Normal, vec![]), first]);
    flat.tracks[1].clips.push(second);
    let mut shot = grouped(&flat, 1, &[2, 3]);
    let (orange, blue, grey) = (linear(ORANGE), linear(BLUE), linear(GREY));
    let mut shows = |shot: &Document, at, rgb, label: &str| {
        close(pixel(&working(&mut renderer, shot, at), 80, 44), rgb, label);
    };
    shows(&shot, 3, orange, "the first card");
    shows(&shot, 4, blue, "the second card");
    shot_clip(&mut shot, 1).source_range = TimeCode(2)..TimeCode(11);
    shot.validate().expect("a shot clip may outlast its shot");
    shows(&shot, 1, orange, "trimmed in by two");
    shows(&shot, 2, blue, "trimmed in by two");
    shows(&shot, 5, grey, "past the contents");
    shot_clip(&mut shot, 1).source_range = TimeCode(0)..TimeCode(8);
    shot_clip(&mut shot, 1).speed_percent = 200;
    shot.validate().expect("a valid document");
    shows(&shot, 1, orange, "double speed");
    shows(&shot, 2, blue, "double speed");
}

/// The same shot used twice draws twice, and an edit inside it shows in both.
#[test]
fn mo3_an_edit_inside_a_shot_shows_everywhere_it_is_used() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let placed = |x| effect(1, "transform", &[("scale_percent", 40), ("x_percent", x)]);
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, ORANGE, BlendMode::Normal, vec![]),
    ]);
    let mut shot = grouped(&flat, 1, &[2]);
    shot_clip(&mut shot, 1).effects = vec![placed(-25)];
    let mut second = clip(
        90,
        ClipContent::Composite(CompositeId(1)),
        BlendMode::Normal,
        vec![placed(25)],
    );
    second.source_range = TimeCode(0)..TimeCode(9);
    shot.tracks.push(kinewright_core::Track {
        id: shot.next_track_id().expect("a track id"),
        clips: vec![second],
        ..shot.tracks[1].clone()
    });
    shot.validate().expect("a valid document");
    let frame = working(&mut renderer, &shot, 4);
    close(pixel(&frame, 40, 44), linear(ORANGE), "left");
    close(pixel(&frame, 120, 44), linear(ORANGE), "right");
    Operation::InComposite {
        composite: CompositeId(1),
        operation: Box::new(Operation::SetSolidColor {
            clip: ClipId(2),
            color: kinewright_core::SolidColor {
                r: BLUE[0],
                g: BLUE[1],
                b: BLUE[2],
            },
        }),
    }
    .apply(&mut shot)
    .expect("the card inside the shot is recoloured");
    let frame = working(&mut renderer, &shot, 4);
    close(pixel(&frame, 40, 44), linear(BLUE), "left, edited");
    close(pixel(&frame, 120, 44), linear(BLUE), "right, edited");
}

/// A layer that overflows inside a shot refuses the frame and names the clip
/// showing the shot, even when something covers it.
#[test]
fn mo3_an_overflow_inside_a_shot_names_the_shot_clip() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let boosts = (1..=4)
        .map(|id| effect(id, "primary_correction", &[("exposure_milli_stops", 5_000)]))
        .collect();
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, WHITE, BlendMode::Normal, boosts),
        solid(3, GREY, BlendMode::Normal, vec![]),
    ]);
    let mut shot = grouped(&flat, 1, &[2, 3]);
    let showing = shot_clip(&mut shot, 1).id;
    assert_eq!(
        try_working(&mut renderer, &shot, 3).err(),
        Some(MediaError::NonFiniteRender {
            layer: 1,
            clip: Some(showing),
            at: Some(TimeCode(3)),
        })
    );
}

/// Two bright see-through layers can add up to a straight colour past what a
/// frame can hold while everything stored is fine. The shot still renders.
#[test]
fn mo3_a_very_bright_see_through_shot_still_renders() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = renderer(gpu);
    let bright = |id| {
        let mut effects: Vec<_> = (1..=3)
            .map(|id| effect(id, "primary_correction", &[("exposure_milli_stops", 5_000)]))
            .collect();
        effects.push(effect(4, "opacity", &[("percent", 50)]));
        solid(id, WHITE, BlendMode::Add, effects)
    };
    let flat = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        bright(2),
        bright(3),
    ]);
    // 2^15 at half opacity, twice: 0.75 there, and brighter than a frame's top
    // once that is divided out.
    let shot = grouped(&flat, 1, &[2, 3]);
    let frame = try_working(&mut renderer, &shot, 3).expect("the shot renders");
    assert!(pixel(&frame, 80, 44)[0] > 30_000.0);
}
