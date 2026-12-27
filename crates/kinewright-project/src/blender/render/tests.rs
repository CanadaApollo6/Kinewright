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
    let mut png = Vec::new();
    {
        let mut encoder = ::png::Encoder::new(&mut png, 3, 2);
        encoder.set_color(::png::ColorType::Rgba);
        encoder.set_depth(::png::BitDepth::Sixteen);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[89; 48])
            .unwrap();
    }
    frames.save(0, png.clone()).unwrap();
    frames.save(2, png.clone()).unwrap();
    frames.dir.install("complete.json", b"{}").unwrap();
    assert_eq!(frames.prefix(|_| Ok(())).unwrap(), 1);
    assert!(frames.read(2).is_err());
    assert!(frames.dir.find("complete.json", 128).unwrap().is_none());
    for i in 1..3 {
        frames.save(i, png.clone()).unwrap();
    }
    assert_eq!(frames.prefix(|_| Ok(())).unwrap(), 3);
    assert_eq!(frames.read(1).unwrap(), png);
    frames.dir.discard("000001.frame").unwrap();
    frames.dir.install("000001.frame", &[0; 65]).unwrap();
    assert!(frames.read(1).is_err());
    assert!(frames.prefix(|_| Ok(())).is_err());
    frames.clear().unwrap();
    assert_eq!(frames.prefix(|_| Ok(())).unwrap(), 0);
}

#[test]
fn a_test_frame_has_a_one_frame_preview_timeline() {
    let temp = TempDirectory::new("blender-still");
    let path = temp.path("test.mov");
    let mut bytes = vec![];
    {
        let mut encoder = ::png::Encoder::new(&mut bytes, 32, 18);
        encoder.set_color(::png::ColorType::Rgba);
        encoder.set_depth(::png::BitDepth::Sixteen);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[82; 32 * 18 * 8])
            .unwrap();
    }
    mux_png_movie(
        std::fs::File::create(&path).unwrap(),
        (32, 18),
        Rational::default(),
        1,
        |_| Ok(bytes.clone()),
        || false,
    )
    .unwrap();
    let media = kinewright_media::FfmpegMediaEngine::legacy_fixture().unwrap();
    let asset = media.probe(&path).unwrap();
    assert_eq!(asset.kind, MediaKind::Image);
    let doc = preview_document(&asset, (32, 18));
    assert_eq!(doc.duration, TimeCode(1));
    doc.validate().unwrap();
}
