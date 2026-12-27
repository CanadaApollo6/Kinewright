use super::*;
use kinewright_media::test_support::TempDirectory;

#[test]
fn restart_before_mux_discards_stale_frames_after_a_gap() {
    let temp = TempDirectory::new("blender-frames");
    let frames = Frames {
        dir: Directory::open(&temp.path("")).unwrap(),
        size: (3, 2),
        count: 3,
    };
    let png = picture();
    frames.save(0, png.clone()).unwrap();
    frames.save(2, png.clone()).unwrap();
    frames.dir.install("complete.json", b"{}").unwrap();
    assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 1);
    assert!(frames.read(2).is_err());
    assert!(frames.dir.find("complete.json", 128).unwrap().is_none());
    for i in 1..3 {
        frames.save(i, png.clone()).unwrap();
    }
    assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 3);
    assert_eq!(frames.read(1).unwrap(), png);
    frames.dir.discard("000001.frame").unwrap();
    frames.dir.install("000001.frame", &[0; 65]).unwrap();
    assert!(frames.read(1).is_err());
    assert!(frames.prefix(false, |_| Ok(())).is_err());
    frames.clear().unwrap();
    assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 0);
}

#[test]
fn a_test_frame_is_one_frame_and_fits_the_preview_on_both_axes() {
    for (size, expected) in [
        ((32, 18), (32, 18)),
        ((1, 1024), (1, 512)),
        ((1024, 1), (512, 1)),
        ((360, 720), (256, 512)),
    ] {
        check_preview(size, expected);
    }
}

fn check_preview(size: (u32, u32), expected: (u32, u32)) {
    let temp = TempDirectory::new("blender-still");
    let path = temp.path("test.mov");
    let mut bytes = vec![];
    {
        let mut encoder = ::png::Encoder::new(&mut bytes, size.0, size.1);
        encoder.set_color(::png::ColorType::Rgba);
        encoder.set_depth(::png::BitDepth::Sixteen);
        encoder.set_source_srgb(::png::SrgbRenderingIntent::Perceptual);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255, 255, 0, 0, 0, 0, 255, 255].repeat((size.0 * size.1) as usize))
            .unwrap();
    }
    mux_png_movie(
        std::fs::File::create(&path).unwrap(),
        size,
        Rational::default(),
        1,
        |_| Ok(bytes.clone()),
        || false,
    )
    .unwrap();
    let media = kinewright_media::FfmpegMediaEngine::legacy_fixture().unwrap();
    let asset = media.probe(&path).unwrap();
    assert_eq!(asset.kind, MediaKind::Image);
    let doc = preview_document(&asset, size);
    assert_eq!(doc.duration, TimeCode(1));
    doc.validate().unwrap();
    let image = preview(&asset, &media).unwrap();
    assert_eq!((image.width, image.height), expected, "{size:?}");
    assert!(
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[0] > 245 && p[1] < 8 && p[2] < 8 && p[3] == 255)
    );
}

fn picture() -> Vec<u8> {
    let mut png = Vec::new();
    {
        let mut encoder = ::png::Encoder::new(&mut png, 3, 2);
        encoder.set_color(::png::ColorType::Rgba);
        encoder.set_depth(::png::BitDepth::Sixteen);
        encoder.set_source_srgb(::png::SrgbRenderingIntent::Perceptual);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[89; 48])
            .unwrap();
    }
    png
}

#[test]
fn an_explicit_new_take_never_packages_a_previous_attempt() {
    let temp = TempDirectory::new("blender-retake");
    let frames = Frames {
        dir: Directory::open(&temp.path("")).unwrap(),
        size: (3, 2),
        count: 2,
    };
    for saved in 1..=2 {
        for i in 0..saved {
            frames.save(i, picture()).unwrap();
        }
        if saved == frames.count {
            frames.dir.install("complete.json", b"{}").unwrap();
        }
        assert_eq!(frames.prefix(true, |_| Ok(())).unwrap(), 0);
        assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 0);
        assert!(frames.dir.find("complete.json", 128).unwrap().is_none());
        assert!(frames.read(0).is_err());
    }
}

#[test]
fn loss_of_session_or_script_permission_stops_checkpoint_writes() {
    let temp = TempDirectory::new("blender-collect");
    let frames = Frames {
        dir: Directory::open(&temp.path("")).unwrap(),
        size: (3, 2),
        count: 4,
    };
    let mut received = 0;
    let revoked = std::cell::Cell::new(false);
    let result = frames.collect(
        0,
        false,
        || revoked.get(),
        |_, _| {
            received += 1;
            if received == 2 {
                revoked.set(true);
            }
            Ok(picture())
        },
    );
    assert_eq!(result.unwrap_err(), "Blender cancelled.");
    assert_eq!(received, 2);
    assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 1);
}

#[test]
fn a_worker_with_a_bad_last_picture_never_extends_a_checkpoint() {
    let temp = TempDirectory::new("blender-partial");
    let frames = Frames {
        dir: Directory::open(&temp.path("")).unwrap(),
        size: (3, 2),
        count: 3,
    };
    frames.save(0, picture()).unwrap();
    let saved = frames.collect(
        1,
        true,
        || false,
        |name, _| {
            Ok(if name == "frame-000000.png" {
                picture()
            } else {
                vec![123]
            })
        },
    );
    assert!(saved.is_err());
    assert_eq!(frames.prefix(false, |_| Ok(())).unwrap(), 1);
}
