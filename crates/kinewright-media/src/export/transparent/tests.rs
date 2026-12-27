//! What the files hold, compared with the renderer's own picture of the same
//! clip over a background, and what is left behind when an export stops.
use std::{collections::BTreeSet, fs, process::Command, sync::Arc};

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipContent, ClipId, Document, Export as _, Keyframe,
    KeyframeInterpolation, MatteChannel, TitlePosition, TrackId, TrackMatte, isolate_clip,
};

use super::*;
use crate::{
    LutLibrary,
    color_pipeline::decode_srgb,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, ORANGE, adjustment, clip, document, effect, opacity, solid, title_clip,
        with_transition, working as linear,
    },
    mo3_fixtures::{grouped, shot_clip, working},
    test_support::{TempDirectory, ffprobe_executable},
};

/// In linear light: two storage steps of the half-float working frame at the
/// value compared, and never less than one step of a nearly solid alpha, which
/// lets that much of a bright background through.
fn tolerance(value: f32) -> f32 {
    (value.abs() / 512.0).max(1.0 / 1024.0)
}
const BACKGROUNDS: [[u8; 3]; 2] = [[0; 3], [0xF0, 0x10, 0x30]];

type Exported = Result<TransparentExportReport, MediaError>;
type Drawn = Result<Option<LayerImage>, MediaError>;

fn export(document: &Document, clip: u64, folder: &Path, library: LutLibrary) -> Exported {
    let isolated = isolate_clip(document, ClipId(clip)).expect("the clip is exported alone");
    export_transparent(
        &isolated,
        folder,
        &ExportCancellation::default(),
        &crossbeam_channel::unbounded().0,
        fixture_gpu_or_skip().expect("a GPU"),
        LegacyRenderContext::fixture(Arc::new(library)),
    )
}

fn read(path: &Path) -> image::ImageBuffer<image::Rgba<u16>, Vec<u16>> {
    let image = image::open(path).expect("the file decodes");
    assert_eq!(image.color(), image::ColorType::Rgba16);
    image.into_rgba16()
}

/// A file over a flat colour, in linear light, as another program would do it.
fn over(path: &Path, background: [f32; 3]) -> Vec<[f32; 3]> {
    let unit = |code: u16| f32::from(code) / f32::from(u16::MAX);
    read(path)
        .pixels()
        .map(|image::Rgba([r, g, b, a])| {
            let (color, alpha) = ([*r, *g, *b].map(|code| decode_srgb(unit(code))), unit(*a));
            std::array::from_fn(|c| color[c] * alpha + background[c] * (1.0 - alpha))
        })
        .collect()
}

fn ellipse(id: u64, rgb: [u8; 3], blend_mode: BlendMode) -> Clip {
    let mask = [
        ("shape_token", 2),
        ("width_percent", 60),
        ("height_percent", 80),
        ("feather_percent", 20),
    ];
    solid(id, rgb, blend_mode, vec![effect(1, "mask", &mask)])
}

fn shaped(mut clip: Clip, track: u64, channel: MatteChannel, invert: bool) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(track),
        channel,
        invert,
    });
    clip
}

fn clip_mut(document: &mut Document, id: u64) -> &mut Clip {
    (document.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == ClipId(id))
        .expect("the clip is on the timeline")
}

/// Export `clip` of a project whose clip 1 is the background, and compare each
/// file over each background with the renderer's own frame of the project.
fn compare(label: &str, project: &Document, clip: u64, frames: &[i64], library: &Arc<LutLibrary>) {
    let mut renderer = FrameRenderer::legacy_fixture(fixture_gpu_or_skip().expect("a GPU"));
    renderer.set_lut_library(library.clone());
    let directory = TempDirectory::new("transparent-compare");
    let folder = directory.path("card");
    let report = export(project, clip, &folder, (**library).clone()).expect("the export runs");
    let start = isolate_clip(project, ClipId(clip)).unwrap().range.start.0;
    for rgb in BACKGROUNDS {
        let mut project = project.clone();
        let [r, g, b] = rgb;
        let color = kinewright_core::SolidColor { r, g, b };
        clip_mut(&mut project, 1).content = ClipContent::Solid(color);
        for at in frames {
            let file = folder.join(format!("card_{:05}.png", at - start + 1));
            let expected = working(&mut renderer, &project, *at);
            let expected = expected.pixels.as_chunks::<4>().0;
            let actual = over(&file, linear(rgb));
            assert_eq!(actual.len(), expected.len());
            let (mut worst, mut share) = (0.0_f32, 0.0_f32);
            for (a, e) in (actual.iter().zip(expected)).flat_map(|(a, e)| a.iter().zip(e)) {
                worst = worst.max((a - e).abs());
                share = share.max((a - e).abs() / tolerance(*e));
            }
            println!("TRANSPARENT {label};over={rgb:?};at={at};worst={worst:e};share={share}");
            assert!(
                share <= 1.0,
                "{label} over {rgb:?} at {at}: {worst}, {report:?}"
            );
        }
    }
}

#[test]
fn files_over_a_background_match_the_renderers_own_picture() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let plate = || solid(1, GREY, BlendMode::Normal, vec![]);
    let tilted = effect(3, "transform", &[("scale_percent", 70), ("x_percent", 12)]);
    let single = [
        ("title", title_clip(2, TitlePosition::Center, vec![])),
        ("feather", ellipse(2, ORANGE, BlendMode::Normal)),
        (
            "half",
            solid(2, ORANGE, BlendMode::Normal, vec![opacity(1, 50)]),
        ),
        (
            "crossfade",
            with_transition(
                title_clip(2, TitlePosition::LowerThird, vec![]),
                "crossfade",
                7,
            ),
        ),
        (
            "wipe",
            with_transition(ellipse(2, BLUE, BlendMode::Normal), "wipe_left", 7),
        ),
        (
            "moved",
            title_clip(2, TitlePosition::Center, vec![tilted, opacity(4, 60)]),
        ),
    ];
    let none = Arc::new(LutLibrary::default());
    for (label, layer) in single {
        let project = document(vec![plate(), layer]);
        compare(label, &project, 2, &[0, 3, 8], &none);
    }

    // A shot with a soft edge, a half-transparent solid and blends inside it.
    let layers = document(vec![
        plate(),
        ellipse(2, ORANGE, BlendMode::Normal),
        solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 50)]),
        ellipse(4, GREY, BlendMode::Multiply),
        title_clip(5, TitlePosition::Center, vec![]),
        solid(6, ORANGE, BlendMode::Screen, vec![opacity(1, 30)]),
        adjustment(
            7,
            BlendMode::Normal,
            vec![effect(
                1,
                "primary_correction",
                &[("saturation_percent", 40)],
            )],
        ),
    ]);
    let mut shot = grouped(&layers, 1, &[2, 3, 4, 5, 6, 7]);
    let id = shot_clip(&mut shot, 1).id.0;
    compare("shot", &shot, id, &[0, 8], &none);

    for channel in MatteChannel::ALL {
        for invert in [false, true] {
            let matted = document(vec![
                plate(),
                shaped(
                    solid(2, ORANGE, BlendMode::Normal, vec![opacity(1, 70)]),
                    3,
                    channel,
                    invert,
                ),
                ellipse(3, BLUE, BlendMode::Normal),
            ]);
            compare("matte", &matted, 2, &[4], &none);
            let mut whole = grouped(&matted, 1, &[2, 3]);
            let id = shot_clip(&mut whole, 1).id.0;
            compare("matte in a shot", &whole, id, &[4], &none);
        }
    }
}

/// Footage, a still, LUTs, a push and three blend modes in one shot.
#[test]
fn footage_in_a_shot_matches_the_renderers_own_picture() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let directory = TempDirectory::new("transparent-footage");
    let (project, library, _media) = crate::preview::tests::c5_document(&directory);
    let mut project = (*project).clone();
    let clip = clip_mut(&mut project, 1);
    clip.effects.clear();
    let mut project = grouped(&project, 1, &[2, 3, 4, 5, 6]);
    clip_mut(&mut project, 7).enabled = false;
    // A picture that fills the frame would hide what is wrong with its alpha.
    let shot = shot_clip(&mut project, 1);
    shot.effects = vec![opacity(90, 60)];
    let (id, start) = (shot.id.0, shot.timeline_start.0);
    compare("footage", &project, id, &[start, start + 5, 20], &library);
}

/// The clip that shapes another is exported as its own picture, and the frames
/// where the shaped clip is off never show the one that shapes it.
#[test]
fn a_matte_and_the_clip_it_shapes_are_each_exported_as_themselves() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut project = document(vec![
        solid(1, GREY, BlendMode::Multiply, vec![]),
        shaped(
            solid(2, ORANGE, BlendMode::Normal, vec![]),
            3,
            MatteChannel::Alpha,
            false,
        ),
        solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 50)]),
    ]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    clip_mut(&mut project, 2).enabled_curve = Some(Box::new(AutomationCurve {
        keyframes: vec![key(0, 0), key(4, 1)],
        motion: None,
    }));
    drop(gpu);
    let directory = TempDirectory::new("transparent-matte");
    let first = |name: &str, frame: u32| {
        let image = read(&directory.path(name).join(format!("{name}_{frame:05}.png")));
        image.get_pixel(3, 3).0
    };
    let run = |clip, name: &str| {
        export(&project, clip, &directory.path(name), LutLibrary::default()).expect("it exports")
    };
    let half = u16::MAX / 2;
    let close = |pixel: [u16; 4], rgb: [u8; 3], alpha: u16| {
        let near = |a: u16, b: u16| a.abs_diff(b) <= 64;
        assert!(near(pixel[3], alpha), "{pixel:?}");
        for (code, expected) in pixel.iter().zip(rgb) {
            assert!(near(*code, u16::from(expected) * 257), "{pixel:?} {rgb:?}");
        }
    };
    assert_eq!(run(2, "shaped").empty_frames, 4);
    assert_eq!(first("shaped", 4), [0; 4]);
    close(first("shaped", 5), ORANGE, half);
    assert_eq!(run(3, "source").empty_frames, 0);
    close(first("source", 1), BLUE, half);
    // Multiplied with nothing below it, the clip is itself.
    run(1, "blended");
    close(first("blended", 9), GREY, u16::MAX);
}

/// A folder read by another decoder: how many files, their size and format,
/// and the colour tags.
#[test]
fn another_decoder_reads_the_count_size_and_colour_tags() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let project = document(vec![title_clip(1, TitlePosition::Center, vec![])]);
    let directory = TempDirectory::new("transparent-files");
    let folder = directory.path("Lower third");
    fs::create_dir(&folder).unwrap();
    let report = export(&project, 1, &folder, LutLibrary::default()).expect("the export runs");
    let mut names: Vec<_> = (fs::read_dir(&folder).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 9);
    assert_eq!(names[0], "Lower third_00001.png");
    assert_eq!(names[8], "Lower third_00009.png");
    assert_eq!(
        (report.first_file, report.last_file),
        (names[0].clone(), names[8].clone())
    );
    assert_eq!((report.frames, report.width, report.height), (9, 160, 88));
    let bytes: u64 = (names.iter())
        .map(|name| fs::metadata(folder.join(name)).unwrap().len())
        .sum();
    assert_eq!(
        (report.bytes, report.empty_frames, report.clipped_frames),
        (bytes, 0, 0)
    );
    assert_eq!(fs::read_dir(directory.root()).unwrap().count(), 1);

    let output = Command::new(ffprobe_executable())
        .args(["-v", "error", "-count_frames", "-show_entries"])
        .arg("stream=width,height,pix_fmt,color_transfer,color_primaries,nb_read_frames")
        .args(["-of", "default=noprint_wrappers=1", "-i"])
        .arg(folder.join("Lower third_%05d.png"))
        .output()
        .expect("ffprobe runs");
    let text = String::from_utf8(output.stdout).unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    println!("{text}{error}");
    for line in [
        "width=160",
        "height=88",
        "pix_fmt=rgba64be",
        "color_transfer=iec61966-2-1",
        "color_primaries=bt709",
        "nb_read_frames=9",
    ] {
        assert!(text.contains(line), "{line} in {text}{error}");
    }
}

/// One file brought back as a still looks as the clip did.
#[test]
fn a_file_brought_back_as_a_still_looks_the_same() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let project = document(vec![
        solid(1, BLUE, BlendMode::Normal, vec![]),
        ellipse(2, ORANGE, BlendMode::Normal),
    ]);
    let directory = TempDirectory::new("transparent-still");
    let folder = directory.path("card");
    export(&project, 2, &folder, LutLibrary::default()).expect("the export runs");
    let path = folder.join("card_00001.png");
    let still = crate::decode::probe_path(&path, kinewright_core::AssetId(1)).expect("it probes");
    let freeze = ClipContent::Freeze(kinewright_core::FreezeFrame {
        source_frame: TimeCode::ZERO,
    });
    let mut again = clip(2, freeze, BlendMode::Normal, vec![]);
    again.asset = still.id;
    let mut round = project.clone();
    round.media_pool = vec![still];
    *clip_mut(&mut round, 2) = again;
    round.validate().expect("the still plays");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let expected = working(&mut renderer, &project, 4);
    let worst = crate::mo3_fixtures::difference(&working(&mut renderer, &round, 4), &expected);
    println!("TRANSPARENT still;worst={worst:e}");
    assert!(worst <= 6.0e-3, "{worst}");
}

/// The engine's own entry: a missing file elsewhere in the project does not
/// matter, and one the clip needs fails and leaves nothing.
#[test]
fn only_the_media_of_the_clip_itself_is_needed() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let directory = TempDirectory::new("transparent-engine");
    let (project, _, _media) = crate::preview::tests::c5_document(&directory);
    let mut project = (*project).clone();
    for asset in &mut project.media_pool {
        asset.path = directory.path("gone.mp4");
    }
    let mut film = clip_mut(&mut project, 1).clone();
    film.effects.clear();
    *clip_mut(&mut project, 1) = film;
    project.lut_assets.clear();
    let engine = crate::FfmpegMediaEngine::legacy_fixture().expect("the engine starts");
    let run = |clip, name: &str| {
        let isolated = isolate_clip(&project, ClipId(clip)).expect("one clip");
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        engine.export_transparent(&isolated, &directory.path(name), cancel, progress)
    };
    let before = entries(directory.root());
    run(1, "film").expect_err("its footage is gone");
    assert_eq!(entries(directory.root()), before);
    assert_eq!(run(6, "title").expect("a title needs no media").frames, 22);
}

fn entries(folder: &Path) -> BTreeSet<PathBuf> {
    (fs::read_dir(folder).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect()
}

const ROOMY: (usize, FreeSpace<'static>) = (4, &|_| Ok(u64::MAX));

/// Nine frames of 160x88 without a renderer.
fn plain() -> IsolatedClip {
    let project = document(vec![solid(1, GREY, BlendMode::Normal, vec![])]);
    isolate_clip(&project, ClipId(1)).unwrap()
}

#[allow(clippy::unnecessary_wraps, reason = "the shape a renderer has")]
fn flat(pixel: [f32; 4]) -> Drawn {
    let (width, height) = plain().document.resolution;
    Ok(Some(LayerImage {
        has_glow: false,
        image: kinewright_core::LinearRgbaImage {
            width,
            height,
            pixels: pixel.repeat((width * height) as usize),
        },
    }))
}

#[test]
fn a_stopped_export_leaves_nothing_behind() {
    let directory = TempDirectory::new("transparent-stop");
    let folder = directory.path("card");
    let cancel = ExportCancellation::default();
    let (progress, seen) = crossbeam_channel::unbounded();
    let run =
        |cancel: &ExportCancellation, free: (usize, FreeSpace<'_>), stop: &dyn Fn(i64) -> Drawn| {
            export_frames(&plain(), &folder, cancel, &progress, free, |at| stop(at.0))
        };
    let picture = || flat([0.2, 0.2, 0.2, 0.5]);
    let empty = |label: &str| assert_eq!(entries(directory.root()).len(), 0, "{label}");

    // Cancelled halfway, with files already written beside the final name.
    let result = run(&cancel, ROOMY, &|at| {
        assert!(!folder.exists());
        if at == 5 {
            cancel.cancel();
        }
        picture()
    });
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    empty("cancelled");
    // Cancelled on the last frame, when every file may be there.
    let cancel = ExportCancellation::default();
    let result = run(&cancel, ROOMY, &|at| {
        if at == 8 {
            cancel.cancel();
        }
        picture()
    });
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    empty("cancelled at the end");

    let go = ExportCancellation::default();
    let failing = |at| {
        if at == 5 {
            Err(MediaError::Backend("no frame".to_owned()))
        } else {
            picture()
        }
    };
    let error = run(&go, ROOMY, &failing).unwrap_err().to_string();
    assert!(error.contains("no frame"), "{error}");
    empty("failed");

    // The disk fills up after three files.
    let left = std::sync::atomic::AtomicI64::new(4);
    let filling = |_: &Path| {
        let full = left.fetch_sub(1, Ordering::SeqCst) <= 0;
        Ok(if full { SPACE_RESERVE } else { u64::MAX })
    };
    let error = run(&go, (4, &filling), &|_| picture())
        .unwrap_err()
        .to_string();
    assert!(error.contains("disk is almost full"), "{error}");
    empty("full");

    let sent: Vec<_> = seen.try_iter().collect();
    assert!(
        sent.iter()
            .all(|step| step.completed_frames < step.total_frames)
    );
    run(&go, ROOMY, &|_| picture()).expect("it runs");
    let last = seen.try_iter().last().unwrap();
    assert_eq!((last.completed_frames, last.total_frames), (9, 9));
    assert_eq!(entries(&folder).len(), 9);
}

#[test]
fn a_folder_with_files_in_it_is_never_written_to() {
    let directory = TempDirectory::new("transparent-folder");
    let folder = directory.path("card");
    let run = |during: &dyn Fn()| {
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        export_frames(&plain(), &folder, &cancel, &progress, ROOMY, |at| {
            if at == TimeCode(4) {
                during();
            }
            flat([0.0, 0.0, 0.0, 1.0])
        })
    };
    let put = || {
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("notes.txt"), "mine").unwrap();
    };
    let untouched = || {
        assert_eq!(entries(directory.root()), BTreeSet::from([folder.clone()]));
        assert_eq!(entries(&folder), BTreeSet::from([folder.join("notes.txt")]));
        assert_eq!(fs::read(folder.join("notes.txt")).unwrap(), b"mine");
    };
    // A file that appears while the export runs, then one that was there.
    let error = run(&put).unwrap_err().to_string();
    assert!(error.contains("already has files in it"), "{error}");
    untouched();
    let error = run(&|| panic!("nothing is drawn")).unwrap_err().to_string();
    assert!(error.contains("already has files in it"), "{error}");
    untouched();
    // The files of an earlier export count too.
    fs::remove_file(folder.join("notes.txt")).unwrap();
    run(&|| ()).expect("an empty folder is filled");
    let first = fs::metadata(folder.join("card_00001.png"))
        .unwrap()
        .modified()
        .unwrap();
    run(&|| ()).expect_err("the folder is full");
    let again = fs::metadata(folder.join("card_00001.png"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(first, again);

    let refused =
        |folder: &Path| check_transparent_export_folder(folder, &Document::default()).unwrap_err();
    assert!(refused(&folder.join("card_00001.png")).contains("is not a folder"));
    assert!(refused(&directory.path("a/b")).contains("does not exist"));
    std::os::unix::fs::symlink(&folder, directory.path("link")).unwrap();
    assert!(refused(&directory.path("link")).contains("is not a folder"));
}

#[test]
fn light_the_files_cannot_hold_is_counted() {
    let directory = TempDirectory::new("transparent-range");
    let cancel = ExportCancellation::default();
    let progress = crossbeam_channel::unbounded().0;
    let folder = directory.path("card");
    let report = export_frames(&plain(), &folder, &cancel, &progress, ROOMY, |at| {
        flat(match at.0 {
            // Half as see-through as it is bright, and the same with no red.
            0 | 1 => [0.9, 0.1, 0.1, 0.5],
            2 => [-0.1, 0.1, 0.1, 0.5],
            // Opaque pixels clip as they do in any export.
            3 => [4.0, 0.0, 0.0, 1.0],
            // Rounding in the renderer is not a loss.
            4 => [0.500_2, 0.5, 0.5, 0.5],
            5 => [0.0; 4],
            6 => return Ok(None),
            _ => [0.25, 0.25, 0.25, 0.5],
        })
    })
    .expect("it runs");
    assert_eq!((report.clipped_frames, report.empty_frames), (3, 2));
    let pixel = |file: &str| read(&folder.join(file)).get_pixel(0, 0).0;
    assert_eq!(pixel("card_00001.png")[0], u16::MAX);
    assert_eq!(pixel("card_00006.png"), [0; 4]);
    // 0.25 over 0.5 is half the light, which sRGB writes as 0.7354.
    assert_eq!(pixel("card_00009.png"), [48_192, 48_192, 48_192, 32_768]);
}

#[test]
fn a_picture_wider_than_a_device_can_draw_is_refused() {
    let directory = TempDirectory::new("transparent-large");
    let mut clip = plain();
    Arc::make_mut(&mut clip.document).resolution = (8194, 16);
    let (cancel, progress) = (
        ExportCancellation::default(),
        crossbeam_channel::unbounded().0,
    );
    let folder = directory.path("card");
    let result = export_frames(&clip, &folder, &cancel, &progress, ROOMY, |_| {
        panic!("nothing is drawn")
    });
    let error = result.unwrap_err().to_string();
    assert!(error.contains("8194x16 is too large"), "{error}");
    assert!(entries(directory.root()).is_empty());
}

/// The check before the folder appears finds a file cut short, one of another
/// size and one that holds another picture.
#[test]
fn a_damaged_file_is_found() {
    let directory = TempDirectory::new("transparent-damage");
    let path = directory.path("frame.png");
    let size = plain().document.resolution;
    let encode = |pixel| file::encode(flat(pixel).unwrap(), size).unwrap();
    let good = encode([0.2, 0.1, 0.0, 0.5]);
    fs::write(&path, &good.bytes).unwrap();
    assert_eq!(file::check(&path, size).unwrap(), good.bytes.len() as u64);
    assert_eq!(file::decoded_samples(&path).unwrap(), good.samples);
    assert_ne!(good.samples, encode([0.2, 0.1, 0.0, 0.6]).samples);
    assert!(file::check(&path, (size.1, size.0)).is_err());
    fs::write(&path, &good.bytes[..good.bytes.len() - 1]).unwrap();
    assert!(file::check(&path, size).is_err());
    let mut untagged = good.bytes;
    untagged.drain(33..46);
    fs::write(&path, untagged).unwrap();
    assert!(file::check(&path, size).is_err());
}

/// Files, a link and a folder that is not there, spelled so that a call could
/// take the link for what it points to.
#[test]
fn a_folder_is_the_same_however_its_end_is_written() {
    let directory = TempDirectory::new("transparent-spelling");
    let run = |folder: &Path, render: &dyn Fn() -> Drawn| {
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        export_frames(&plain(), folder, &cancel, &progress, ROOMY, |_| render())
    };
    fs::create_dir(directory.path("empty")).unwrap();
    std::os::unix::fs::symlink(directory.path("empty"), directory.path("link")).unwrap();
    for end in ["link", "link/", "link/."] {
        let error = run(&directory.root().join(end), &|| {
            panic!("nothing is drawn for {end}")
        });
        let error = error.unwrap_err().to_string();
        assert!(error.contains("link is not a folder"), "{error}");
    }
    for (end, name) in [("one/", "one"), ("two/.", "two"), ("empty/.", "empty")] {
        run(&directory.root().join(end), &|| flat([0.1, 0.1, 0.1, 1.0])).expect(end);
        assert_eq!(entries(&directory.path(name)).len(), 9);
        assert!(
            directory
                .path(name)
                .join(format!("{name}_00009.png"))
                .exists()
        );
    }
    for end in ["..", "one/..", "."] {
        run(&directory.root().join(end), &|| panic!("nothing is drawn")).expect_err(end);
    }
}

#[test]
fn a_place_where_media_belongs_is_never_taken() {
    let directory = TempDirectory::new("transparent-media");
    fs::create_dir_all(directory.path("real/empty")).unwrap();
    std::os::unix::fs::symlink(directory.path("real"), directory.path("linked")).unwrap();
    let asset = |id, path: PathBuf| MediaAsset {
        path,
        remote_locator: None,
        id: kinewright_core::AssetId(id),
        name: format!("media {id}"),
        duration: TimeCode(9),
        fps: kinewright_core::Rational::default(),
        kind: kinewright_core::MediaKind::Video,
        resolution: None,
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let mut clip = plain();
    Arc::make_mut(&mut clip.document).media_pool = vec![
        asset(1, PathBuf::new()),
        // None of these are there. The last is a picture of an older export.
        asset(2, directory.path("real/footage.mp4")),
        asset(3, directory.path("linked/away/film.mp4")),
        asset(4, directory.path("real/empty/card_00001.png")),
    ];
    let run = |folder: &str, render: &dyn Fn() -> Drawn| {
        let folder = directory.path(folder);
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        export_frames(&clip, &folder, &cancel, &progress, ROOMY, |_| render())
    };
    let before = entries(&directory.path("real"));
    for folder in [
        "real/footage.mp4",
        "linked/footage.mp4",
        "real/away",
        "linked/away",
        "real/empty",
    ] {
        let error = run(folder, &|| panic!("nothing is drawn for {folder}"));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("which this project uses"), "{error}");
    }
    assert_eq!(entries(&directory.path("real")), before);
    // A name that only starts the same is another place.
    run("real/footage", &|| flat([0.1, 0.1, 0.1, 1.0])).expect("it is free");
}

/// What a stopped export removes is in the folder it made, whatever that
/// folder's name leads to by then, and has a name it gave.
#[test]
fn only_the_exports_own_files_are_removed() {
    let directory = TempDirectory::new("transparent-remove");
    let (mine, folder) = (directory.path("mine"), directory.path("card"));
    fs::create_dir(&mine).unwrap();
    fs::write(mine.join("card_00001.png"), "mine").unwrap();
    let hidden = || {
        (entries(directory.root()).into_iter())
            .find(|path| path.to_string_lossy().contains(".kinewright-export-"))
            .expect("the hidden folder")
    };
    let run = |last: &dyn Fn()| {
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        export_frames(&plain(), &folder, &cancel, &progress, ROOMY, |at| {
            if at == TimeCode(8) {
                last();
                return Err(MediaError::Backend("no frame".to_owned()));
            }
            flat([0.1, 0.1, 0.1, 1.0])
        })
        .unwrap_err()
    };
    // The folder is moved, and its name now leads to the person's own files.
    let moved = directory.path("moved");
    run(&|| {
        let path = hidden();
        fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&mine, &path).unwrap();
    });
    assert_eq!(fs::read(mine.join("card_00001.png")).unwrap(), b"mine");
    assert!(entries(&moved).is_empty());
    fs::remove_file(hidden()).unwrap();

    let moved_again = directory.path("moved-again");
    run(&|| {
        let path = hidden();
        fs::rename(&path, &moved_again).unwrap();
        fs::create_dir(&path).unwrap();
    });
    assert!(entries(&moved_again).is_empty());
    fs::remove_dir(hidden()).expect("the replacement folder is still there");

    // A name matching the frame pattern is not proof that the export made it.
    run(&|| {
        std::os::unix::fs::symlink(mine.join("card_00001.png"), hidden().join("card_7.png"))
            .unwrap();
        fs::write(hidden().join("notes.txt"), "mine").unwrap();
    });
    assert_eq!(fs::read(mine.join("card_00001.png")).unwrap(), b"mine");
    let left = hidden();
    assert_eq!(
        entries(&left),
        BTreeSet::from([left.join("notes.txt"), left.join("card_7.png")])
    );
}

#[test]
fn frame_cleanup_preserves_files_it_did_not_create() {
    let directory = TempDirectory::new("transparent-collision");
    let folder = directory.path("card");
    let staging = Staging::create(&folder, 3).unwrap();
    let first = staging.file(0);
    let second = staging.file(1);
    let third = staging.file(2);
    staging.write(0, b"exported").unwrap();
    fs::rename(&first, directory.path("moved.png")).unwrap();
    fs::write(&first, b"replacement").unwrap();
    fs::write(&second, b"occupied").unwrap();
    assert!(staging.write(1, b"more").is_err());
    staging.write(2, b"exported").unwrap();
    drop(staging);
    assert!(!third.exists());
    assert_eq!(fs::read(first).unwrap(), b"replacement");
    assert_eq!(fs::read(second).unwrap(), b"occupied");
}

/// The frames held at a time fit in the memory set aside for them, and the
/// sizes most projects use keep every encoder.
#[test]
fn large_pictures_are_held_fewer_at_a_time() {
    let pace = |size| {
        let pace = Pace::new(size, 8);
        (pace.encoders, pace.waiting)
    };
    for size in [(1920, 1080), (2560, 1440), (3840, 2160), (4096, 2160)] {
        assert_eq!(pace(size), (4, 4), "{size:?}");
    }
    assert_eq!(pace((5120, 2880)), (2, 2));
    assert_eq!(pace((7680, 4320)), (1, 1));
    assert_eq!(pace((8192, 8192)), (1, 0));
    for size in [
        (16, 16),
        (5120, 2880),
        (6144, 3456),
        (7680, 4320),
        (8192, 4320),
    ] {
        let memory = Pace::new(size, 8).memory(size);
        assert!(memory <= 2 << 30, "{size:?}: {memory}");
    }
    assert_eq!(Pace::new((1920, 1080), 1).encoders, 1);
    assert_eq!(Pace::new((1920, 1080), 0).encoders, 1);
}

/// With one encoder: once it is cancelled, the frame that waits is not encoded.
#[test]
fn an_encoder_stops_at_a_cancel_while_the_renderer_is_busy() {
    let directory = TempDirectory::new("transparent-encoder");
    let folder = directory.path("card");
    let cancel = ExportCancellation::default();
    let a_hang = std::time::Duration::from_secs(45);
    let (drawing, busy) = crossbeam_channel::bounded::<()>(1);
    let (asked, asks) = crossbeam_channel::unbounded();
    let main = std::thread::current().id();
    let free = |_: &Path| {
        if std::thread::current().id() != main {
            if !cancel.is_cancelled() {
                busy.recv_timeout(a_hang).unwrap();
                cancel.cancel();
            }
            asked.send(()).unwrap();
        }
        Ok(u64::MAX)
    };
    let progress = crossbeam_channel::unbounded().0;
    let result = export_frames(&plain(), &folder, &cancel, &progress, (1, &free), |at| {
        if at == TimeCode(2) {
            // One frame is being written and one waits.
            drawing.send(()).unwrap();
            asks.recv_timeout(a_hang).unwrap();
            let next = asks.recv_timeout(std::time::Duration::from_millis(500));
            assert!(next.is_err(), "the waiting frame was encoded");
        }
        flat([0.1, 0.1, 0.1, 1.0])
    });
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert!(entries(directory.root()).is_empty());
}

/// A shot at half the project's frame rate, as the clip that shows it and as a
/// layer inside it.
#[test]
fn a_shot_with_its_own_frame_rate_matches_the_renderers_own_picture() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let mut fading = opacity(1, 100);
    fading.keyframes = std::collections::BTreeMap::from([(
        "percent".to_owned(),
        AutomationCurve {
            keyframes: vec![key(0, 10), key(8, 90)],
            motion: None,
        },
    )]);
    let layers = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, ORANGE, BlendMode::Normal, vec![fading]),
    ]);
    let mut project = grouped(&layers, 1, &[2]);
    let slower =
        kinewright_core::Rational::new(project.fps.numerator(), project.fps.denominator() * 2)
            .unwrap();
    project.composites[0].fps = slower;
    let shown = shot_clip(&mut project, 1);
    let id = shown.id.0;
    clip_mut(&mut project, 1).source_range.end = TimeCode(18);
    project.duration = TimeCode(18);
    project.validate().expect("the shot plays at half the rate");
    // Each frame of the shot shows for two of the project's.
    compare(
        "own rate",
        &project,
        id,
        &[0, 1, 9, 17],
        &Arc::new(LutLibrary::default()),
    );
    let directory = TempDirectory::new("transparent-rate");
    let run = |clip, name: &str| {
        export(&project, clip, &directory.path(name), LutLibrary::default()).expect("it exports")
    };
    let (whole, inside) = (run(id, "whole"), run(2, "inside"));
    assert_eq!((whole.frames, whole.fps), (18, project.fps));
    assert_eq!((inside.frames, inside.fps), (9, slower));
    let alpha = |name: &str, frame: u32| {
        let image = read(&directory.path(name).join(format!("{name}_{frame:05}.png")));
        image.get_pixel(3, 3).0[3]
    };
    for frame in [1, 4, 9] {
        for shown in [frame * 2 - 1, frame * 2] {
            let (whole, inside) = (alpha("whole", shown), alpha("inside", frame));
            assert!(whole.abs_diff(inside) <= 64, "{shown}: {whole} {inside}");
        }
    }
    assert_ne!(alpha("inside", 1), alpha("inside", 9));
}

/// The engine shared by callers without a source grant, as every other export.
#[test]
fn media_without_a_grant_refuses_an_export_with_transparency() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let directory = TempDirectory::new("transparent-grant");
    let session = crate::FfmpegMediaEngine::legacy_fixture().expect("the engine starts");
    let engine: &crate::FfmpegMediaEngine = &session;
    let progress = crossbeam_channel::unbounded().0;
    let cancel = ExportCancellation::default();
    let refused = engine.export_transparent(&plain(), &directory.path("card"), cancel, progress);
    assert!(
        matches!(refused, Err(MediaError::MediaAdmissionRequired)),
        "{refused:?}"
    );
}

fn parent_slide(end: i64) -> kinewright_core::Effect {
    let mut slide = effect(1, "transform", &[("x_percent", 0)]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    slide.keyframes.insert(
        "x_percent".to_owned(),
        AutomationCurve {
            keyframes: vec![key(0, -12), key(end, 12)],
            motion: None,
        },
    );
    slide
}

#[test]
fn a_matte_follows_its_parent_on_the_parents_own_clock() {
    let mut parent = solid(
        4,
        BLUE,
        BlendMode::Normal,
        vec![parent_slide(6), opacity(2, 0)],
    );
    parent.timeline_start = TimeCode(2);
    parent.source_range.end = TimeCode(7);
    let mut matte = ellipse(3, BLUE, BlendMode::Normal);
    matte.parent = Some(Box::new(kinewright_core::ParentLink {
        clip: Some(parent.id),
        ..Default::default()
    }));
    let project = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        shaped(
            solid(2, ORANGE, BlendMode::Normal, vec![]),
            3,
            MatteChannel::Alpha,
            false,
        ),
        matte,
        parent,
    ]);
    if fixture_gpu_or_skip().is_some() {
        compare(
            "carried matte",
            &project,
            2,
            &[0, 2, 5, 8],
            &Arc::new(LutLibrary::default()),
        );
    }
}

#[test]
fn a_replacement_for_the_staging_directory_is_never_published() {
    let directory = TempDirectory::new("transparent-publish");
    let folder = directory.path("card");
    let staging = Staging::create(&folder, 1).unwrap();
    staging.write(0, b"original").unwrap();
    let hidden = staging.path.clone();
    let moved = directory.path("moved");
    fs::rename(&hidden, &moved).unwrap();
    fs::create_dir(&hidden).unwrap();
    let mine = hidden.join("card_00001.png");
    fs::write(&mine, b"replacement").unwrap();
    let project = document(vec![solid(1, GREY, BlendMode::Normal, vec![])]);
    assert!(staging.publish(&folder, &project).is_err());
    assert!(!folder.exists());
    assert_eq!(fs::read(&mine).unwrap(), b"replacement");
    assert!(entries(&moved).is_empty());
}

#[test]
fn a_title_keeps_its_parents_motion_without_their_pictures() {
    use kinewright_core::ParentLink;
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let follows = |id| {
        Some(Box::new(ParentLink {
            clip: Some(ClipId(id)),
            ..ParentLink::default()
        }))
    };
    let slide = parent_slide(8);
    let root = solid(2, BLUE, BlendMode::Normal, vec![slide, opacity(2, 0)]);
    let mut parent = solid(
        3,
        ORANGE,
        BlendMode::Normal,
        vec![
            effect(3, "transform", &[("rotation_centidegrees", 1500)]),
            opacity(4, 0),
        ],
    );
    parent.parent = follows(2);
    let mut child = title_clip(4, TitlePosition::Center, vec![]);
    child.parent = follows(3);
    let project = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        root,
        parent,
        child,
    ]);
    let isolated = isolate_clip(&project, ClipId(4)).unwrap();
    for id in [2, 3] {
        let parent = isolated
            .document
            .timeline()
            .video_clips()
            .find(|clip| clip.id == ClipId(id))
            .unwrap();
        assert!(!parent.enabled);
        assert_eq!(parent.effects.len(), 1);
    }
    compare(
        "carried title",
        &project,
        4,
        &[0, 4, 8],
        &Arc::new(LutLibrary::default()),
    );
}
#[test]
fn glow_outside_the_letters_survives_export_over_black() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let title = |effects| {
        document(vec![
            solid(1, [0; 3], BlendMode::Normal, vec![]),
            moving_title(effects),
        ])
    };
    let bare = working(&mut renderer, &title(vec![]), 4);
    let mut glow = effect(
        3,
        "glow",
        &[
            ("threshold_percent", 0),
            ("strength_percent", 40),
            ("radius_basis_points", 500),
        ],
    );
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    glow.enabled_curve = Some(AutomationCurve {
        keyframes: vec![key(0, 1), key(5, 0)],
        motion: None,
    });
    let project = title(vec![glow]);
    let expected = working(&mut renderer, &project, 4);
    let directory = TempDirectory::new("transparent-glow");
    let folder = directory.path("card");
    export(&project, 2, &folder, LutLibrary::default()).expect("a glowing title");
    let plain_folder = directory.path("plain");
    export(&title(vec![]), 2, &plain_folder, LutLibrary::default()).unwrap();
    assert_eq!(
        read(&folder.join("card_00006.png")),
        read(&plain_folder.join("plain_00006.png"))
    );
    let actual = over(&folder.join("card_00005.png"), [0.0; 3]);
    let mut halo = 0;
    for ((original, lit), written) in bare
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.pixels.as_chunks::<4>().0)
        .zip(actual)
    {
        if original[0] == 0.0 && lit[0] > 0.005 {
            halo += 1;
            for (&light, value) in lit.iter().zip(written) {
                assert!(
                    (light - value).abs() <= tolerance(light),
                    "lost glow: {value} vs {light}"
                );
            }
        }
    }
    assert!(
        halo > 10,
        "expected a halo around the letters, got {halo} bright pixels"
    );
}

fn moving_title(effects: Vec<kinewright_core::Effect>) -> kinewright_core::Clip {
    use kinewright_core::{Lettering, TextMove, TextOffsets, TextOrder, TextUnit};
    let mut layer = title_clip(2, TitlePosition::Center, effects);
    let ClipContent::Title(title) = &mut layer.content else {
        unreachable!()
    };
    title.lettering = Some(Box::new(Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Letter,
            order: TextOrder::Forwards,
            delay_hundredths: 200,
            length_frames: 4,
            offsets: TextOffsets {
                opacity_percent: 0,
                y_hundredths: 50,
                ..TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        }),
        ..Lettering::default()
    }));
    layer
}

#[test]
fn a_moving_title_keeps_its_frame_numbers_and_alpha() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let layer = moving_title(vec![]);
    let project = document(vec![solid(1, GREY, BlendMode::Normal, vec![]), layer]);
    let directory = TempDirectory::new("transparent-letters");
    let folder = directory.path("name");
    let report = export(&project, 2, &folder, LutLibrary::default()).unwrap();
    assert_eq!(report.frames, 9);
    assert_eq!(report.empty_frames, 1);
    let coverage = |frame: u32| {
        read(&folder.join(format!("name_{frame:05}.png")))
            .pixels()
            .map(|pixel| u64::from(pixel[3]))
            .sum::<u64>()
    };
    assert_eq!(coverage(1), 0);
    let middle = coverage(4);
    assert!(middle > 0 && middle < coverage(9));
    compare(
        "moving name",
        &project,
        2,
        &[0, 3, 8],
        &Arc::new(LutLibrary::default()),
    );
}

#[test]
fn two_mask_windows_leave_the_gap_between_them_clear() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let mask = effect(
        1,
        "mask",
        &[
            ("window_count", 2),
            ("window0_center_x_basis_points", 2_500),
            ("window1_center_x_basis_points", 7_500),
            ("window0_half_width_basis_points", 1_500),
            ("window1_half_width_basis_points", 1_500),
            ("window1_shape_token", 2),
            ("window1_feather_basis_points", 2_000),
        ],
    );
    let project = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(2, ORANGE, BlendMode::Normal, vec![mask]),
    ]);
    let directory = TempDirectory::new("transparent-windows");
    let folder = directory.path("card");
    export(&project, 2, &folder, LutLibrary::default()).unwrap();
    let image = read(&folder.join("card_00005.png"));
    let (w, h) = image.dimensions();
    let alpha = |x| image.get_pixel(x, h / 2)[3];
    assert_eq!(
        [alpha(w / 4), alpha(w / 2), alpha(3 * w / 4)],
        [u16::MAX, 0, u16::MAX]
    );
    assert!(image.pixels().any(|p| p[3] > 0 && p[3] < u16::MAX));
}

#[test]
fn a_frozen_clip_exports_with_a_reversing_blended_luma_matte() {
    use crate::mo4_fixtures::{SIZE, counting, running_back};

    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let (_media, asset) = counting(SIZE, 8, 8);
    let mut project = running_back(&asset, 50, true);
    let mut picture = project.tracks[0].clone();
    picture.id = TrackId(2);
    let mut held = shaped(picture.clips.remove(0), 1, MatteChannel::Luma, false);
    held.id = ClipId(2);
    held.timeline_start = TimeCode(9);
    held.source_range = TimeCode(1)..TimeCode(2);
    let freeze = held.time_remap.as_mut().unwrap();
    freeze.duration = TimeCode(6);
    freeze.curve.keyframes.truncate(1);
    freeze.curve.keyframes[0].value = 1_000;
    picture.clips.push(held);
    project.tracks.push(picture);
    project.duration = TimeCode(15);
    project.validate().unwrap();

    let directory = TempDirectory::new("transparent-reverse");
    let folder = directory.path("card");
    let report = export(&project, 2, &folder, LutLibrary::default()).unwrap();
    assert_eq!(report.frames, 6);

    // At 9..15 the matte shows 2, 1.5, 1, 0.5, 0, then nothing. The first
    // two bars are the low bits. Half linear white has BT.709 luma 0.706.
    let mix = 0.706_f32;
    let clear = [0.0, 0.0];
    let alpha = [[0.0, 1.0], [mix, mix], [1.0, 0.0], [mix, 0.0], clear, clear];
    for (index, expected) in alpha.into_iter().enumerate() {
        let image = read(&folder.join(format!("card_{:05}.png", index + 1)));
        let bars = [SIZE.0 / 20, 3 * SIZE.0 / 20].map(|x| image.get_pixel(x, SIZE.1 / 2).0);
        for (pixel, want) in bars.into_iter().zip(expected) {
            let actual = f32::from(pixel[3]) / f32::from(u16::MAX);
            assert!((actual - want).abs() < 0.02, "{index}: {bars:?}");
        }
        if index == 1 {
            // At equal alpha the frozen picture still reads as frame 1.
            assert!(bars[0][0] > 63_000 && bars[1][0] < 2_000, "{bars:?}");
        }
    }
}

#[test]
fn cc8_transparent_white_is_mapped_before_coverage_and_ignores_preview_peak() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let mut project = document(vec![solid(
        1,
        [255; 3],
        BlendMode::Normal,
        vec![opacity(1, 50)],
    )]);
    project.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let expected = kinewright_core::reference::eetf_to_target(203., 1000., 100.)
        .unwrap()
        .value
        / 100.;
    let directory = TempDirectory::new("transparent-hdr-white");
    for (name, peak) in [("reference", 100), ("bright", 500)] {
        project.color_context.management.preview.target_peak_nits = Some(peak);
        project.validate().unwrap();
        let folder = directory.path(name);
        export(&project, 1, &folder, LutLibrary::default()).unwrap();
        let file = read(&folder.join(format!("{name}_00001.png")));
        let pixel = file.get_pixel(0, 0).0;
        assert_eq!(pixel[3], 32768);
        for code in &pixel[..3] {
            let straight = decode_srgb(f32::from(*code) / 65535.);
            assert!(
                (f64::from(straight) - expected).abs() < 0.0001,
                "{pixel:?} vs {expected}"
            );
        }
    }
}
