//! What the built-in graphics look like, pinned on the software Vulkan lane.
//!
//! Each pin is the average colour of every cell in a coarse grid laid over a
//! frame, so a moved, missing or recoloured layer shows up while a rounding
//! difference between Mesa versions does not.
//!
//! To look at the frames, set `KINEWRIGHT_GRAPHICS_FRAMES` to a folder and run
//! this module's tests. Each frame is drawn there again at twice the size, as
//! raw RGBA named `<graphic>-<width>x<height>-<words>-<moment>.rgba`. The same
//! run writes `pins.json`, which replaces the fixture after a deliberate change.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use kinewright_core::{
    BuiltInGraphic, Clip, ClipContent, ClipId, CompositeShot, Document, GraphicField, GraphicValue,
    Rational, SolidColor, TimeCode, Track, TrackId, TrackKind,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    render::{DecodeStrategy, FrameRenderer, RenderScale},
};

const LONG: &str = "Featherstonehaugh-Adeyemi";
const SIZES: [(u32, u32); 4] = [(480, 270), (270, 480), (270, 270), (360, 270)];
const GRID: u32 = 12;
/// The largest difference in one cell, in 8-bit steps.
const TOLERANCE: u8 = 2;
const PINS: &str = "tests/fixtures/built_in_graphics.json";

/// The words a person might type, short or as long as they come.
fn filled(graphic: BuiltInGraphic, long: bool) -> Vec<GraphicField> {
    let words: &[(&str, &str, &str)] = match graphic {
        BuiltInGraphic::LowerThird => &[
            ("Name", "Ana Li", LONG),
            ("Role", "Coach", "Tight ends coach and run game coordinator"),
        ],
        BuiltInGraphic::TitleCard => &[
            ("Kicker", "Part 2", "Part two of the draft value series"),
            (
                "Title",
                "Draft",
                "Why the league keeps getting tight ends wrong",
            ),
            (
                "Subtitle",
                "2026",
                "Ten seasons of picks, contracts and production in one chart",
            ),
        ],
        BuiltInGraphic::EndCard => &[
            ("Headline", "Thanks", "Thanks for watching this far"),
            (
                "Line",
                "More soon",
                "The full data and method are linked in the description",
            ),
            (
                "Link",
                "example.com",
                "example.com/featherstonehaugh-adeyemi",
            ),
        ],
        BuiltInGraphic::Callout => &[
            ("Label", "Pull", LONG),
            (
                "Detail",
                "Left guard",
                "Lines up inside, then releases late into the flat",
            ),
        ],
        BuiltInGraphic::BigStatistic => &[
            ("Statistic", "7", "1,234,567"),
            (
                "Caption",
                "starts",
                "Snaps played by first-round tight ends in their first four seasons",
            ),
            (
                "Source",
                "",
                "Source: league participation data, 2016 to 2025",
            ),
        ],
        BuiltInGraphic::PlayerComparison => &[
            ("Left name", "Ana Li", LONG),
            ("Left detail", "TE", "Tight end, Northwestern State"),
            ("Right name", "Eva Ray", "Montgomery Vandenberg-Castellanos"),
            ("Right detail", "TE", "Tight end, South Carolina Upstate"),
            ("Row 1 left", "17", "17"),
            ("Row 1 right", "16", "16"),
            ("Row 2 left", "81", "81"),
            ("Row 2 right", "104", "104"),
            ("Row 3 left", "1,012", "1,012"),
            ("Row 3 right", "998", "998"),
            ("Row 4 left", "9", "9"),
            ("Row 4 right", "11", "11"),
            (
                "Row 5 label",
                "Yards per catch",
                "Yards after the catch per reception",
            ),
            ("Row 5 left", "12.5", "12.5"),
            ("Row 5 right", "9.6", "9.6"),
        ],
    };
    let mut fields = graphic.fields();
    for (name, short, extended) in words {
        let field = fields
            .iter_mut()
            .find(|field| field.name == *name)
            .expect("the graphic has this field");
        field.value = GraphicValue::Text((*if long { extended } else { short }).to_owned());
    }
    fields
}

/// The graphic over a plain mid grey picture.
fn over_grey(shot: &CompositeShot) -> Document {
    let grey = ClipContent::Solid(SolidColor {
        r: 0x7A,
        g: 0x80,
        b: 0x86,
    });
    let backdrop = Track {
        id: TrackId(1_000),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![Clip::showing(
            ClipId(1_000),
            grey,
            TimeCode::ZERO..shot.duration,
            TimeCode::ZERO,
        )],
    };
    let document = Document {
        fps: shot.fps,
        resolution: shot.resolution,
        duration: shot.duration,
        tracks: std::iter::once(backdrop)
            .chain(shot.tracks.iter().cloned())
            .collect(),
        ..Document::default()
    };
    document.validate().expect("a graphic is a legal timeline");
    document
}

/// The average colour of each cell, row by row, as hex.
fn cells(rgba: &[u8], (width, height): (u32, u32)) -> Vec<[u8; 3]> {
    let mut cells = Vec::new();
    for row in 0..GRID {
        for column in 0..GRID {
            let mut sum = [0_u64; 3];
            let mut count = 0;
            for y in row * height / GRID..(row + 1) * height / GRID {
                for x in column * width / GRID..(column + 1) * width / GRID {
                    let at = ((y * width + x) * 4) as usize;
                    for (sum, value) in sum.iter_mut().zip(&rgba[at..at + 3]) {
                        *sum += u64::from(*value);
                    }
                    count += 1;
                }
            }
            cells.push(sum.map(|sum| u8::try_from((sum + count / 2) / count).unwrap()));
        }
    }
    cells
}

fn hex(cells: &[[u8; 3]]) -> String {
    cells
        .iter()
        .flatten()
        .fold(String::new(), |mut hex, value| {
            let _ = write!(hex, "{value:02x}");
            hex
        })
}

fn check(pinned: &str, actual: &[[u8; 3]]) -> Result<(), String> {
    let actual = actual.as_flattened();
    if pinned.len() != actual.len() * 2 {
        return Err("no pin of this size".to_owned());
    }
    for (index, value) in actual.iter().enumerate() {
        let pinned = u8::from_str_radix(&pinned[index * 2..index * 2 + 2], 16).unwrap();
        if pinned.abs_diff(*value) > TOLERANCE {
            return Err(format!("cell {} is {value}, pinned at {pinned}", index / 3));
        }
    }
    Ok(())
}

const MOMENTS: [&str; 3] = ["start", "middle", "end"];

/// The graphic on the way in, at rest and on the way out.
fn frames(
    renderer: &mut FrameRenderer,
    graphic: BuiltInGraphic,
    size: (u32, u32),
    long: bool,
) -> [(String, Vec<u8>); 3] {
    let built = graphic
        .build(size, Rational::default(), &filled(graphic, long))
        .expect("the graphic fits");
    let document = over_grey(&built.shot);
    let last = built.shot.duration.0 - 1;
    let words = if long { "long" } else { "short" };
    let mut at = [11, last / 2, last - 9].into_iter();
    MOMENTS.map(|moment| {
        let frame = renderer
            .render(
                &document,
                TimeCode(at.next().expect("each moment has a frame")),
                size,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect("the frame renders");
        (
            format!("{}-{}x{}-{words}-{moment}", graphic.id(), size.0, size.1),
            frame.rgba.to_vec(),
        )
    })
}

/// Every graphic in every shape on the way in, at rest and on the way out.
#[test]
fn built_in_graphics_match_their_pinned_frames() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let review = std::env::var_os("KINEWRIGHT_GRAPHICS_FRAMES").map(std::path::PathBuf::from);
    let pins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PINS);
    let pins: BTreeMap<String, String> = std::fs::read(pins)
        .map(|pins| serde_json::from_slice(&pins).expect("the pins are JSON"))
        .unwrap_or_default();
    let mut found = BTreeMap::new();
    let mut wrong = Vec::new();
    for graphic in BuiltInGraphic::ALL {
        for size in SIZES {
            for long in [false, true] {
                if let Some(folder) = &review {
                    let twice = (size.0 * 2, size.1 * 2);
                    for (name, rgba) in frames(&mut renderer, graphic, twice, long) {
                        std::fs::write(folder.join(format!("{name}.rgba")), rgba).unwrap();
                    }
                }
                for (name, rgba) in frames(&mut renderer, graphic, size, long) {
                    let cells = cells(&rgba, size);
                    if let Err(reason) = check(pins.get(&name).map_or("", String::as_str), &cells) {
                        wrong.push(format!("{name}: {reason}"));
                    }
                    found.insert(name, hex(&cells));
                }
            }
        }
    }
    if let Some(folder) = &review {
        let pins = serde_json::to_string_pretty(&found).unwrap() + "\n";
        std::fs::write(folder.join("pins.json"), pins).unwrap();
        return;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `graphics_are_checked_at_the_size_the_viewer_draws` in the core crate holds the
/// designs to the same sizes.
#[test]
fn the_viewer_draws_the_sizes_graphics_are_checked_at() {
    for (size, shown) in [
        ((3_840, 2_160), (1_280, 720)),
        ((1_080, 1_920), (720, 1_280)),
        ((1_080, 2_340), (590, 1_278)),
        ((769, 1_367), (720, 1_279)),
        ((720, 1_640), (561, 1_277)),
        ((640, 360), (640, 360)),
        ((u32::MAX, u32::MAX), (1_280, 1_280)),
    ] {
        let scale = RenderScale::Proxy {
            max_width: crate::engine::monitor_max_width(size),
        };
        assert_eq!(scale.output_resolution(size), shown, "{size:?}");
    }
}
