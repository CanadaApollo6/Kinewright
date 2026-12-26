//! Shapes through a real H.264 export: every kind on one sheet, and an arrow
//! that draws itself to a player in footage.
//!
//! Tolerance, chosen before the first run: each exported frame is within two
//! codes of its preview on average, and 99 of 100 channels are within 24. Half
//! the colour detail is gone from an exported file, so coloured edges move more
//! than flat areas.
//!
//! `KINEWRIGHT_SHAPES_DIR` keeps the projects, the clips and the pictures.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use kinewright_core::{
    Analysis, Document, Effect, Export, ExportCancellation, ExportSettings, LineEnd, MediaAsset,
    Operation, ShapeKind, SolidColor, TimeCode, Track, TrackId, TrackKind, apply_batch,
};
use kinewright_media::{
    FfmpegMediaEngine, SessionMedia,
    test_support::{TempDirectory, single_clip_document},
};
use kinewright_project::{load_document, write_project_document};
use serde_json::{Value, json};

const SIZE: (u32, u32) = (1280, 720);
const WHITE: [u8; 3] = [245, 245, 245];
const RED: [u8; 3] = [226, 52, 44];
const NAVY: [u8; 3] = [18, 42, 82];
const SAND: [u8; 3] = [236, 190, 96];

/// An effect, its parameter, and each key's frame and stored value.
type Keys = (&'static str, &'static str, Vec<(i64, i64)>);

/// A shape as a person would describe it, in pixels of the frame.
struct Drawing {
    kind: ShapeKind,
    middle: [i64; 2],
    size: [i64; 2],
    radius: i64,
    fill: [u8; 3],
    outline: ([u8; 3], i64),
    turn: i64,
    keys: Vec<Keys>,
}

impl Drawing {
    fn new(kind: ShapeKind, middle: [i64; 2], size: [i64; 2], fill: [u8; 3]) -> Self {
        Self {
            kind,
            middle,
            size,
            radius: 0,
            fill,
            outline: (WHITE, 0),
            turn: 0,
            keys: Vec::new(),
        }
    }

    fn line(kind: ShapeKind, from: [i32; 2], to: [i32; 2], color: [u8; 3], width: i64) -> Self {
        let along = [0, 1].map(|axis| f64::from(to[axis] - from[axis]));
        let middle = [0, 1].map(|axis| i64::from(from[axis] + to[axis]) / 2);
        #[allow(clippy::cast_possible_truncation, reason = "within a small frame")]
        let rounded = |value: f64| value.round() as i64;
        Self {
            outline: (color, width),
            turn: rounded(along[1].atan2(along[0]).to_degrees() * 100.0),
            ..Self::new(kind, middle, [rounded(along[0].hypot(along[1])), 0], color)
        }
    }

    /// The operations that put it on a new track for `duration` frames.
    fn on(&self, track: u64, start: i64, duration: i64) -> [Operation; 2] {
        let length = |pixels: i64| pixels * 10_000 / 720;
        let mut look = json!({"id": 1, "name": "shape", "keyframes": {}, "parameters": {
            "width_basis_points": length(self.size[0]),
            "height_basis_points": length(self.size[1]),
            "corner_radius_basis_points": length(self.radius),
            "outline_width_basis_points": length(self.outline.1),
            "fill_red": self.fill[0], "fill_green": self.fill[1], "fill_blue": self.fill[2],
            "outline_red": self.outline.0[0], "outline_green": self.outline.0[1],
            "outline_blue": self.outline.0[2],
        }});
        let mut place = json!({"id": 2, "name": "transform", "keyframes": {}, "parameters": {
            "x_basis_points": (self.middle[0] - 640) * 10_000 / 1280,
            "y_basis_points": (self.middle[1] - 360) * 10_000 / 720,
            "rotation_centidegrees": self.turn,
        }});
        for (effect, name, keys) in &self.keys {
            let keys: Vec<_> = (keys.iter())
                .map(
                    |(at, value)| json!({"at": at, "value": value, "interpolation": "ease_in_out"}),
                )
                .collect();
            let owner = if *effect == "shape" {
                &mut look
            } else {
                &mut place
            };
            owner["keyframes"][name] = json!({"keyframes": keys});
        }
        let read = |value: Value| serde_json::from_value::<Effect>(value).unwrap();
        [
            video_track(track),
            Operation::AddShapeClip {
                track: TrackId(track),
                timeline_start: TimeCode(start),
                duration: TimeCode(duration),
                shape: self.kind,
                effects: vec![read(look), read(place)],
            },
        ]
    }
}

fn video_track(id: u64) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

/// These drawings over a plain colour, bottom first.
fn drawn(plate: [u8; 3], drawings: &[Drawing], duration: i64) -> Arc<Document> {
    let mut document = Document {
        resolution: SIZE,
        ..Document::default()
    };
    let [r, g, b] = plate;
    let mut operations = vec![
        video_track(1),
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(duration),
            color: SolidColor { r, g, b },
        },
    ];
    for (drawing, track) in drawings.iter().zip(2..) {
        operations.extend(drawing.on(track, 0, duration));
    }
    apply_batch(&mut document, &operations).unwrap();
    Arc::new(document)
}

fn frame(media: &SessionMedia, document: &Arc<Document>, at: i64) -> Vec<u8> {
    media
        .thumbnail_for_document(Arc::clone(document), TimeCode(at), SIZE.0)
        .unwrap()
        .pixels
}

fn export(media: &SessionMedia, document: &Arc<Document>, output: &Path) -> MediaAsset {
    let settings = ExportSettings {
        fps: document.fps,
        resolution: document.resolution,
        delivery_color: document.color_context.delivery.clone(),
        video_codec: "libx264".into(),
        audio_codec: "aac".into(),
        video_bitrate: 12_000_000,
        audio_bitrate: 128_000,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    };
    let (progress, _updates) = crossbeam_channel::unbounded();
    media
        .export_document(Arc::clone(document), output, settings, progress)
        .unwrap();
    media.probe(output).unwrap()
}

/// Where a test's files go: the folder to keep them in, else a temporary one.
struct Folder {
    temporary: TempDirectory,
    kept: Option<PathBuf>,
}

impl Folder {
    fn new(name: &str) -> Self {
        Self {
            temporary: TempDirectory::new(name),
            kept: std::env::var_os("KINEWRIGHT_SHAPES_DIR").map(PathBuf::from),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        (self.kept.as_ref()).map_or_else(|| self.temporary.path(name), |kept| kept.join(name))
    }
}

/// Save the project, load it, export it, and hold the file to the preview. The
/// file comes back as a project that plays it.
fn exported(
    media: &SessionMedia,
    document: &Arc<Document>,
    folder: &Folder,
    name: &str,
    frames: &[i64],
) -> Arc<Document> {
    let path = folder.path(&format!("{name}.kinewright"));
    write_project_document(document, &path, None).unwrap();
    let loaded = Arc::new(load_document(&path).unwrap().0);
    assert_eq!(&loaded, document);
    let file = export(media, &loaded, &folder.path(&format!("{name}.mp4")));
    assert_eq!(file.duration, loaded.duration);
    let file = Arc::new(single_clip_document(file));
    for at in frames {
        let (preview, decoded) = (frame(media, &loaded, *at), frame(media, &file, *at));
        let mut apart: Vec<_> = (preview.iter().zip(&decoded))
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        let sum: u64 = apart.iter().copied().map(u64::from).sum();
        let count = u64::try_from(apart.len()).unwrap();
        let rank = apart.len() * 99 / 100;
        let (_, high, _) = apart.select_nth_unstable(rank);
        println!("SHAPE_EXPORT {name} frame {at};sum={sum};of={count};p99={high}");
        assert!(sum <= 2 * count && *high <= 24, "{name} at {at}");
        if let Some(kept) = &folder.kept {
            let picture = image::RgbaImage::from_raw(SIZE.0, SIZE.1, decoded).unwrap();
            picture
                .save(kept.join(format!("{name}-{at:03}.png")))
                .unwrap();
        }
    }
    file
}

const ROUND_LINE: ShapeKind = ShapeKind::Line {
    start: LineEnd::Round,
    end: LineEnd::Round,
};

#[test]
fn a_sheet_of_every_shape_is_exported_as_it_is_previewed() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let bordered = |mut drawing: Drawing, radius| {
        (drawing.radius, drawing.outline) = (radius, (SAND, 10));
        drawing
    };
    let mut half = bordered(
        Drawing::new(ShapeKind::Ellipse, [1120, 180], [200, 200], NAVY),
        0,
    );
    half.keys = vec![("shape", "drawn_basis_points", vec![(0, 6_000)])];
    let mut tilted = bordered(
        Drawing::new(ShapeKind::Rectangle, [1120, 540], [210, 120], RED),
        30,
    );
    tilted.turn = 2_000;
    let polygon = |sides| ShapeKind::Polygon { sides };
    let drawings = [
        bordered(
            Drawing::new(ShapeKind::Rectangle, [160, 180], [220, 160], RED),
            0,
        ),
        bordered(
            Drawing::new(ShapeKind::Rectangle, [480, 180], [220, 160], RED),
            40,
        ),
        bordered(
            Drawing::new(ShapeKind::Ellipse, [800, 180], [240, 160], RED),
            0,
        ),
        half,
        Drawing::line(ROUND_LINE, [60, 400], [260, 320], WHITE, 12),
        Drawing::line(ShapeKind::ARROW, [380, 400], [580, 320], WHITE, 12),
        bordered(Drawing::new(polygon(3), [160, 540], [200, 180], RED), 0),
        bordered(Drawing::new(polygon(5), [480, 540], [200, 190], RED), 0),
        bordered(Drawing::new(polygon(8), [800, 540], [200, 200], RED), 24),
        tilted,
    ];
    let sheet = drawn([34, 38, 46], &drawings, 4);
    exported(&media, &sheet, &Folder::new("shapes-sheet"), "sheet", &[2]);
}

/// A figure that runs across a court and stops, as a video file.
fn footage(media: &SessionMedia, output: &Path) -> MediaAsset {
    let run = |mut drawing: Drawing| {
        let stop = (drawing.middle[0] - 640) * 10_000 / 1280;
        drawing.keys = vec![(
            "transform",
            "x_basis_points",
            vec![(0, stop - 4_400), (40, stop)],
        )];
        drawing
    };
    let court = Drawing {
        outline: (WHITE, 6),
        ..Drawing::new(
            ShapeKind::Rectangle,
            [640, 470],
            [1160, 380],
            [44, 104, 150],
        )
    };
    let flat = ShapeKind::Line {
        start: LineEnd::Flat,
        end: LineEnd::Flat,
    };
    let skin = [214, 160, 122];
    let shirt = Drawing {
        radius: 20,
        ..Drawing::new(ShapeKind::Rectangle, [860, 400], [62, 92], [240, 214, 70])
    };
    let drawings = [
        court,
        Drawing::line(flat, [640, 280], [640, 660], WHITE, 5),
        run(Drawing::new(
            ShapeKind::Ellipse,
            [860, 540],
            [110, 24],
            [30, 78, 116],
        )),
        run(Drawing::line(ROUND_LINE, [850, 440], [836, 532], skin, 18)),
        run(Drawing::line(ROUND_LINE, [872, 440], [888, 532], skin, 18)),
        run(Drawing::line(ROUND_LINE, [884, 372], [926, 412], skin, 14)),
        run(shirt),
        run(Drawing::new(ShapeKind::Ellipse, [860, 326], [46, 52], skin)),
    ];
    export(media, &drawn([52, 122, 88], &drawings, 90), output)
}

#[test]
fn an_arrow_draws_itself_to_a_player_in_footage() {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let folder = Folder::new("shapes-arrow");
    let match_point = footage(&media, &folder.path("court.mp4"));
    let mut document = single_clip_document(match_point);
    let mut ring = Drawing {
        outline: (SAND, 7),
        ..Drawing::new(ShapeKind::Ellipse, [860, 540], [190, 56], WHITE)
    };
    ring.keys = vec![
        ("shape", "drawn_basis_points", vec![(0, 0), (12, 10_000)]),
        ("shape", "fill_opacity_basis_points", vec![(0, 0)]),
    ];
    let mut arrow = Drawing::line(ShapeKind::ARROW, [470, 130], [812, 306], RED, 14);
    arrow.keys = vec![("shape", "drawn_basis_points", vec![(0, 0), (16, 10_000)])];
    let operations: Vec<_> = [ring.on(2, 42, 48), arrow.on(3, 52, 38)].concat();
    apply_batch(&mut document, &operations).unwrap();
    let document = Arc::new(document);
    let file = exported(
        &media,
        &document,
        &folder,
        "arrow",
        &[30, 48, 56, 60, 64, 80],
    );

    // In the file, the tip moves along the line and stops at the player.
    let red_reach = |at| {
        let pixels = frame(&media, &file, at);
        let red = |pixel: &&[u8]| pixel[0] > 180 && pixel[1] < 90 && pixel[2] < 90;
        (0..SIZE.0 as usize)
            .rfind(|x| {
                let column = pixels.chunks(4).skip(*x).step_by(SIZE.0 as usize);
                column.take(400).any(|pixel| red(&pixel))
            })
            .unwrap_or(0)
    };
    let reached = [52, 56, 60, 64, 68, 80].map(red_reach);
    assert_eq!(reached[0], 0);
    assert!(reached[..5].is_sorted_by(|a, b| a < b), "{reached:?}");
    assert!(reached[5].abs_diff(812) <= 3, "{reached:?}");
}
