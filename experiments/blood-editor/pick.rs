use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

use kinewright_core::{
    Analysis, ClipContent, ClipId, Document, ExportCancellation, LinearRgbaImage, TimeCode,
    TrackKind, encode_bt709_delivery, over_white, unkeyed_picture,
};
use kinewright_media::SessionMedia;

const REACH: u32 = 2;
const COVERED: u8 = 13;

type Picked = Result<[u8; 3], String>;

pub(super) struct KeySample {
    task: JoinHandle<Picked>,
    cancel: ExportCancellation,
}

impl KeySample {
    pub fn begin(
        media: Arc<SessionMedia>,
        document: Arc<Document>,
        clip: ClipId,
        at: TimeCode,
        x: f32,
        y: f32,
    ) -> Result<Self, String> {
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return Err("Click inside the picture".into());
        }
        check_shot(&document, clip, at)?;
        let cancel = ExportCancellation::default();
        let stop = cancel.clone();
        let task = thread::Builder::new()
            .name("key color".into())
            .spawn(move || sample(media.as_ref(), &document, clip, at, (x, y), &stop))
            .map_err(|e| e.to_string())?;
        Ok(Self { task, cancel })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn finish(self) -> Result<Option<[u8; 3]>, String> {
        let picked = self
            .task
            .join()
            .unwrap_or_else(|_| Err("Color sampling stopped unexpectedly".into()));
        if self.cancel.is_cancelled() {
            Ok(None)
        } else {
            picked.map(Some)
        }
    }
}

fn check_shot(document: &Document, clip: ClipId, at: TimeCode) -> Result<(), String> {
    let shot = document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .find(|shot| shot.id == clip)
        .ok_or("Select a video clip")?;
    if matches!(shot.content, ClipContent::Adjustment) {
        return Err("Adjustment clips have no picture".into());
    }
    let length = document.clip_duration(shot).map_err(|e| e.to_string())?;
    match at.0.checked_sub(shot.timeline_start.0) {
        Some(into) if (0..length.0).contains(&into) => Ok(()),
        _ => Err("Move the playhead onto the clip".into()),
    }
}

fn sample(
    media: &dyn Analysis,
    document: &Document,
    clip: ClipId,
    at: TimeCode,
    point: (f32, f32),
    cancel: &ExportCancellation,
) -> Picked {
    let shown = unkeyed_picture(document, clip).ok_or("Missing clip")?;
    let lit = over_white(&shown).map_err(|e| e.to_string())?;
    let light = |document: Document| {
        if cancel.is_cancelled() {
            return Err(String::from("Color sampling cancelled"));
        }
        let proof = media
            .working_proof_for_document(Arc::new(document), at)
            .map_err(|e| e.to_string())?;
        patch(&proof.image, point).ok_or_else(|| "Incomplete picture".into())
    };
    color(&light(shown)?, &light(lit)?).ok_or_else(|| "No picture there".into())
}

fn patch(image: &LinearRgbaImage, (x, y): (f32, f32)) -> Option<Vec<[f32; 3]>> {
    let under =
        |share: f32, size: u32| Some(((share * size as f32) as u32).min(size.checked_sub(1)?));
    let around =
        |middle: u32, size: u32| middle.saturating_sub(REACH)..(middle + REACH + 1).min(size);
    let clicked = (under(x, image.width)?, under(y, image.height)?);
    let others = around(clicked.1, image.height)
        .flat_map(|y| around(clicked.0, image.width).map(move |x| (x, y)))
        .filter(|&other| other != clicked);
    std::iter::once(clicked)
        .chain(others)
        .map(|(x, y)| {
            let start = (y as usize * image.width as usize + x as usize) * 4;
            let pixel = image.pixels.get(start..start + 3)?;
            Some([pixel[0], pixel[1], pixel[2]])
        })
        .collect()
}

fn color(black: &[[f32; 3]], white: &[[f32; 3]]) -> Option<[u8; 3]> {
    let byte = |share: f32| (share.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (mut sum, mut total) = ([0_u32; 3], 0_u32);
    for (index, (black, white)) in black.iter().zip(white).enumerate() {
        let through = (0..3).map(|c| white[c] - black[c]).sum::<f32>() / 3.0;
        let kept = (1.0 - through).clamp(0.0, 1.0);
        let weight = byte(kept);
        if index == 0 && weight < COVERED {
            return None;
        }
        if weight == 0 {
            continue;
        }
        for (sum, light) in sum.iter_mut().zip(black) {
            *sum += u32::from(byte(encode_bt709_delivery(light / kept))) * u32::from(weight);
        }
        total += u32::from(weight);
    }
    Some(sum.map(|sum| ((sum + total / 2) / total) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{append, ingest};
    use kinewright_core::{
        Clip, Effect, EffectId, MediaSourceOrigin, Operation, ParamValue, SolidColor, TrackId,
        apply_batch,
    };
    use kinewright_media::{FfmpegMediaEngine, GpuContext};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    const W: u32 = 64;
    const H: u32 = 36;
    const FIRST: i64 = 10;
    const SCREEN: [u8; 3] = [46, 190, 72];
    const SUBJECT: [u8; 3] = [200, 40, 30];
    const SHEER: [u8; 3] = [40, 60, 210];

    fn png() -> Vec<u8> {
        let mut rows = Vec::new();
        for y in 0..H {
            rows.push(0);
            for x in 0..W {
                let (rgb, alpha) = match (x < W / 2, y < H / 2) {
                    (true, true) => (SCREEN, 255),
                    (false, true) => (SUBJECT, 255),
                    (true, false) => ([90; 3], 0),
                    (false, false) => (SHEER, 128),
                };
                rows.extend(rgb);
                rows.push(alpha);
            }
        }
        let length = u16::try_from(rows.len()).unwrap();
        let mut data = vec![0x78, 0x01, 0x01];
        data.extend(length.to_le_bytes());
        data.extend((!length).to_le_bytes());
        data.extend(&rows);
        let (low, high) = rows.iter().fold((1_u32, 0_u32), |(low, high), &byte| {
            let low = (low + u32::from(byte)) % 65_521;
            (low, (high + low) % 65_521)
        });
        data.extend((high << 16 | low).to_be_bytes());
        let mut header = [W, H].map(u32::to_be_bytes).concat();
        header.extend([8, 6, 0, 0, 0]);
        let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, body) in [(b"IHDR", header), (b"IDAT", data), (b"IEND", Vec::new())] {
            file.extend(u32::try_from(body.len()).unwrap().to_be_bytes());
            let chunk = [&kind[..], &body].concat();
            let crc = !chunk.iter().fold(u32::MAX, |crc, &byte| {
                (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                    (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
                })
            });
            file.extend(chunk);
            file.extend(crc.to_be_bytes());
        }
        file
    }

    fn coded(rgb: [u8; 3]) -> [u8; 3] {
        rgb.map(|code| {
            let srgb = f64::from(code) / 255.0;
            let light = if srgb <= 0.040_45 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            };
            let bt709 = if light < 0.018 {
                4.5 * light
            } else {
                1.099 * light.powf(0.45) - 0.099
            };
            (bt709 * 255.0).round() as u8
        })
    }

    fn near(found: Result<[u8; 3], String>, wanted: [u8; 3]) {
        let found = found.unwrap();
        assert!(
            found.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 1),
            "{found:?} for {wanted:?}"
        );
    }

    fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.into(),
            parameters: values
                .iter()
                .map(|&(name, value)| (name.into(), ParamValue::Integer(value)))
                .collect(),
            keyframes: Default::default(),
            enabled: true,
            enabled_curve: None,
        }
    }

    fn key(id: u64, [red, green, blue]: [u8; 3]) -> Effect {
        let values = [("key_red", red), ("key_green", green), ("key_blue", blue)];
        effect(
            id,
            "chroma_key",
            &values.map(|(name, value)| (name, i64::from(value))),
        )
    }

    fn shot(document: &mut Document, id: ClipId) -> &mut Clip {
        document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
            .find(|clip| clip.id == id)
            .unwrap()
    }

    fn over(document: &mut Document, content: ClipContent, effects: Vec<Effect>) -> ClipId {
        let id = ClipId(900);
        let end = document.duration;
        let mut clip = Clip::showing(id, content, TimeCode::ZERO..end, TimeCode::ZERO);
        clip.effects = effects;
        document.tracks[1].clips.push(clip);
        id
    }

    struct Studio {
        media: Arc<SessionMedia>,
        folder: tempfile::TempDir,
        _cache: tempfile::TempDir,
    }

    impl Studio {
        fn open() -> Self {
            let gpu = GpuContext::headless(true).unwrap();
            assert_eq!(gpu.device.adapter_info().device_type, wgpu::DeviceType::Cpu);
            let cache = tempfile::tempdir().unwrap();
            let engine =
                FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, cache.path().into()).unwrap();
            let grant = MediaSourceOrigin::new_project().legacy_media().unwrap();
            Self {
                media: Arc::new(engine).legacy_media(grant, Arc::new(ingest::project())),
                folder: tempfile::tempdir().unwrap(),
                _cache: cache,
            }
        }

        fn still(&self) -> (Document, ClipId) {
            let path = self.folder.path().join("screen.png");
            fs::write(&path, png()).unwrap();
            let mut document = ingest::project();
            document.resolution = (W, H);
            let lead = Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode::ZERO,
                duration: TimeCode(FIRST),
                color: SolidColor { r: 0, g: 0, b: 0 },
            };
            apply_batch(&mut document, &[lead]).unwrap();
            let operations = ingest::plan(&document, &[path], self.media.as_ref(), &()).unwrap();
            apply_batch(&mut document, &operations).unwrap();
            let (operations, clip) = append::plan(&document, document.media_pool[0].id).unwrap();
            apply_batch(&mut document, &operations).unwrap();
            (document, clip)
        }

        fn begin(
            &self,
            document: &Document,
            clip: ClipId,
            at: i64,
            (x, y): (f32, f32),
        ) -> Result<KeySample, String> {
            let document = Arc::new(document.clone());
            KeySample::begin(self.media.clone(), document, clip, TimeCode(at), x, y)
        }

        fn pick_at(
            &self,
            document: &Document,
            clip: ClipId,
            at: i64,
            point: (f32, f32),
        ) -> Result<[u8; 3], String> {
            let job = self.begin(document, clip, at, point)?;
            let start = Instant::now();
            while !job.finished() {
                assert!(start.elapsed() < Duration::from_secs(60));
                thread::sleep(Duration::from_millis(1));
            }
            job.finish().map(Option::unwrap)
        }

        fn pick(&self, document: &Document, clip: ClipId, x: f32, y: f32) -> Picked {
            self.pick_at(document, clip, FIRST, (x, y))
        }
    }

    #[test]
    fn a_click_takes_the_color_there_in_proportion_to_how_much_picture_there_is() {
        let studio = Studio::open();
        let (document, clip) = studio.still();
        let pick = |x, y| studio.pick(&document, clip, x, y);
        let row = |y: f32| (y + 0.5) / H as f32;
        let nothing = Err("No picture there".to_string());

        near(pick(0.25, 0.25), coded(SCREEN));
        near(pick(0.75, 0.25), coded(SUBJECT));
        near(pick(0.75, 0.75), coded(SHEER));
        near(pick(0.0, 0.0), coded(SCREEN));
        near(pick(1.0, 0.0), coded(SUBJECT));
        assert_eq!(pick(0.25, 0.75), nothing);
        assert_eq!(pick(0.25, row(18.0)), nothing);
        near(pick(0.25, row(17.0)), coded(SCREEN));

        let mut mixed = coded(SUBJECT);
        for (mixed, sheer) in mixed.iter_mut().zip(coded(SHEER)) {
            let sum = 2 * 255 * u32::from(*mixed) + 3 * 128 * u32::from(sheer);
            *mixed = ((sum + 447) / 894) as u8;
        }
        near(pick(0.75, row(18.0)), mixed);
    }

    #[test]
    fn the_picked_color_takes_the_screen_out_and_leaves_the_subject() {
        let studio = Studio::open();
        let (mut document, clip) = studio.still();
        let picked = studio.pick(&document, clip, 0.25, 0.25).unwrap();
        shot(&mut document, clip).effects.push(key(90, picked));

        let proof = studio
            .media
            .matte_proof_for_document(Arc::new(document), TimeCode(FIRST), clip, EffectId(90))
            .unwrap();

        let kept = |x: u32, y: u32| proof.coverage.pixels[((y * W + x) * 4) as usize];
        assert_eq!((kept(16, 9), kept(48, 9)), (0, 255));
    }

    #[test]
    fn nothing_that_hides_the_clip_changes_the_pick_and_framing_still_counts() {
        let studio = Studio::open();
        let (mut document, clip) = studio.still();
        let hidden = shot(&mut document, clip);
        hidden.enabled = false;
        hidden.effects.extend([
            key(91, coded(SCREEN)),
            effect(92, "opacity", &[("percent", 0)]),
            effect(93, "mask", &[("window_count", 1)]),
        ]);
        let grey = SolidColor {
            r: 128,
            g: 128,
            b: 128,
        };
        over(&mut document, ClipContent::Solid(grey), Vec::new());
        near(studio.pick(&document, clip, 0.25, 0.25), coded(SCREEN));

        let framing = &mut shot(&mut document, clip).effects[0];
        assert_eq!(framing.name, "transform");
        framing
            .parameters
            .insert("scale_percent".into(), ParamValue::Integer(50));
        near(studio.pick(&document, clip, 0.375, 0.375), coded(SCREEN));
        assert_eq!(
            studio.pick(&document, clip, 0.1, 0.1),
            Err("No picture there".into())
        );
    }

    #[test]
    fn a_pick_needs_a_point_in_the_picture_and_a_clip_with_one_at_the_playhead() {
        let studio = Studio::open();
        let (mut document, clip) = studio.still();
        let shown = document.clip(clip).unwrap();
        let end = FIRST + document.clip_duration(shown).unwrap().0;
        let middle = (0.25, 0.25);

        for point in [(-0.01, 0.5), (1.01, 0.5), (0.5, f32::NAN), (0.5, 1.5)] {
            assert_eq!(
                studio.begin(&document, clip, FIRST, point).err().unwrap(),
                "Click inside the picture"
            );
        }
        for at in [i64::MIN, FIRST - 1, end, i64::MAX] {
            assert_eq!(
                studio.begin(&document, clip, at, middle).err().unwrap(),
                "Move the playhead onto the clip"
            );
        }
        near(
            studio.pick_at(&document, clip, end - 1, middle),
            coded(SCREEN),
        );
        assert_eq!(
            studio.pick(&document, ClipId(4_000), 0.25, 0.25),
            Err("Select a video clip".into())
        );
        let brighter = vec![effect(94, "brightness", &[("percent", 20)])];
        let adjustment = over(&mut document, ClipContent::Adjustment, brighter);
        assert_eq!(
            studio.pick(&document, adjustment, 0.25, 0.25),
            Err("Adjustment clips have no picture".into())
        );
    }

    #[test]
    fn a_cancelled_pick_answers_nothing_whether_or_not_it_finished() {
        let studio = Studio::open();
        let (document, clip) = studio.still();
        for point in [(0.25, 0.25), (0.25, 0.75)] {
            let job = studio.begin(&document, clip, FIRST, point).unwrap();
            job.cancel();
            assert_eq!(job.finish(), Ok(None));

            let job = studio.begin(&document, clip, FIRST, point).unwrap();
            while !job.finished() {
                thread::yield_now();
            }
            job.cancel();
            assert_eq!(job.finish(), Ok(None));
        }
    }
}
