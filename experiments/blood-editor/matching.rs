use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

use kinewright_core::{
    Analysis, Document, ExportCancellation, FrameRounding, MediaAsset, Rational, SoundMatch,
    TimeCode, TrackKind, map_frames, map_frames_with_rounding, sound_match_reference,
};
use kinewright_media::SessionMedia;

const CANDIDATE_FRAMES: i64 = 64;

type Marks = Result<Vec<i64>, String>;

pub(super) struct Matching {
    task: JoinHandle<Marks>,
    cancel: ExportCancellation,
}

impl Matching {
    pub fn begin(
        media: Arc<SessionMedia>,
        document: Arc<Document>,
        selected: &[usize],
    ) -> Result<Self, String> {
        let mut selected = selected.to_vec();
        selected.sort_unstable();
        selected.dedup();
        if selected.len() < 2 {
            return Err("Select at least 2 sources".into());
        }
        let assets = selected
            .iter()
            .map(|&index| {
                let asset = document.media_pool.get(index).ok_or("Missing source")?;
                if !asset.kind.supports(TrackKind::Audio) {
                    return Err(refused(asset, SoundMatch::NoSound));
                }
                Ok(asset.clone())
            })
            .collect::<Result<Vec<_>, String>>()?;
        let sync = crate::timeline::sync_rate(&document);
        let pool = document.media_pool.len();
        let cancel = ExportCancellation::default();
        let stop = cancel.clone();
        let task = thread::Builder::new()
            .name("sound match".into())
            .spawn(move || {
                let found = measure(media.as_ref(), &assets, sync, &stop)?;
                let mut marks = vec![-1; pool];
                for (index, mark) in selected.into_iter().zip(found) {
                    marks[index] = mark;
                }
                Ok(marks)
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { task, cancel })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn finish(self) -> Result<Option<Vec<i64>>, String> {
        let marks = self
            .task
            .join()
            .unwrap_or_else(|_| Err("Sound matching stopped unexpectedly".into()));
        if self.cancel.is_cancelled() {
            Ok(None)
        } else {
            marks.map(Some)
        }
    }
}

fn refused(asset: &MediaAsset, found: SoundMatch) -> String {
    format!("{}: {}", asset.name, found.refusal().unwrap_or_default())
}

fn start(asset: &MediaAsset, found: SoundMatch) -> Result<i64, String> {
    match found {
        SoundMatch::Matched(offset) => Ok(offset.offset_microseconds),
        refusal => Err(refused(asset, refusal)),
    }
}

fn measure(
    media: &dyn Analysis,
    assets: &[MediaAsset],
    sync: Rational,
    cancel: &ExportCancellation,
) -> Marks {
    let reference = sound_match_reference(assets)
        .and_then(|id| assets.iter().position(|asset| asset.id == id))
        .ok_or("Missing sound source")?;
    let mut others = assets.to_vec();
    let first = others.remove(reference);
    let found = media
        .match_sound(&first, &others, cancel)
        .map_err(|e| e.to_string())?;
    if found.len() != others.len() {
        return Err("Incomplete sound match".into());
    }
    let mut starts = others
        .iter()
        .zip(found)
        .map(|(asset, found)| start(asset, found))
        .collect::<Result<Vec<_>, _>>()?;
    starts.insert(reference, 0);
    let takes: Vec<_> = assets
        .iter()
        .zip(starts)
        .map(|(asset, start)| Take {
            start,
            fps: asset.fps,
            frames: asset.duration.0,
        })
        .collect();
    common_marks(&takes, sync).ok_or_else(|| "No common sync frame".into())
}

struct Take {
    start: i64,
    fps: Rational,
    frames: i64,
}

fn common_marks(takes: &[Take], sync: Rational) -> Option<Vec<i64>> {
    let clock = Rational::new(1_000_000, 1).ok()?;
    let latest = takes.iter().map(|take| take.start).max()?;
    let up = |frames, from, to| {
        map_frames_with_rounding(TimeCode(frames), from, to, FrameRounding::Ceil).ok()
    };
    let mut limit = up(1, sync, clock)?.0;
    for take in takes {
        limit = limit.max(up(1, take.fps, clock)?.0);
    }
    takes
        .iter()
        .filter_map(|take| {
            let first = up(latest - take.start, clock, take.fps)?.0;
            Some(
                (first..take.frames.min(first + CANDIDATE_FRAMES))
                    .filter_map(move |frame| Some(take.start + up(frame, take.fps, clock)?.0)),
            )
        })
        .flatten()
        .filter_map(|instant| {
            let mut marks = Vec::with_capacity(takes.len());
            let (mut least, mut most) = (i64::MAX, i64::MIN);
            for take in takes {
                let into = instant - take.start;
                let mark = map_frames(TimeCode(into), clock, take.fps).ok()?;
                if mark.0 >= take.frames {
                    return None;
                }
                let counted = map_frames(mark, take.fps, sync).ok()?;
                let error = map_frames(counted, sync, clock).ok()?.0 - into;
                least = least.min(error);
                most = most.max(error);
                marks.push(mark.0);
            }
            Some((most - least, instant, marks))
        })
        .min_by_key(|&(spread, instant, _)| (spread, instant))
        .filter(|(spread, ..)| *spread <= limit)
        .map(|(.., marks)| marks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{movie::Movie, timeline::Timeline};
    use kinewright_core::{
        AssetId, Clip, ClipContent, ClipId, MediaKind, MediaSourceOrigin, SolidColor, SoundOffset,
        apply_batch,
    };
    use kinewright_media::{FfmpegMediaEngine, GpuContext};
    use kinewright_project::bundle::BundleWriteAdmission;
    use std::{
        f64::consts::TAU,
        fs,
        path::PathBuf,
        time::{Duration, Instant},
    };

    const RATE: u32 = 48_000;

    fn rate(numerator: u32, denominator: u32) -> Rational {
        Rational::new(numerator, denominator).unwrap()
    }

    fn talk(seed: u64, seconds: f64) -> Vec<f32> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64 ^ seed.wrapping_mul(0x1234_5678_9ABC_DEF1);
        let mut between = move |low: f64, high: f64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            low + (high - low) * f64::from((state >> 32) as u32) / f64::from(u32::MAX)
        };
        let per_second = f64::from(RATE);
        let mut samples: Vec<_> = (0..(seconds * per_second) as usize)
            .map(|_| between(-0.002, 0.002) as f32)
            .collect();
        let mut at = 0.1;
        while at < seconds {
            for _ in 0..between(4.0, 12.0) as u32 {
                let length = between(0.07, 0.28);
                let tones = [
                    (between(280.0, 850.0), 1.0),
                    (between(900.0, 2_200.0), between(0.2, 0.7)),
                    (between(2_300.0, 3_400.0), between(0.05, 0.4)),
                ];
                let level = between(0.3, 1.0) * 0.25;
                let from = (at * per_second) as usize;
                let to = samples.len().min(((at + length) * per_second) as usize);
                for (index, sample) in samples.iter_mut().enumerate().take(to).skip(from) {
                    let into = index as f64 / per_second - at;
                    let envelope = (into / 0.012).min(1.0) * ((length - into) / 0.05).min(1.0);
                    let tone: f64 = tones
                        .iter()
                        .map(|(hertz, share)| share * (TAU * hertz * into).sin())
                        .sum();
                    *sample += (tone * envelope * level) as f32;
                }
                at += length + between(0.01, 0.12);
            }
            at += between(0.25, 1.3);
        }
        samples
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
                media: Arc::new(engine).legacy_media(grant, Arc::new(crate::ingest::project())),
                folder: tempfile::tempdir().unwrap(),
                _cache: cache,
            }
        }

        fn probe(&self, path: PathBuf) -> MediaAsset {
            self.media.probe(&path.canonicalize().unwrap()).unwrap()
        }

        fn sound(&self, name: &str, samples: &[f32], from: f64, length: f64) -> MediaAsset {
            let at = |seconds: f64| (seconds * f64::from(RATE)) as usize;
            let samples = &samples[at(from)..at(from + length)];
            let bytes = u32::try_from(samples.len() * 2).unwrap();
            let mut wav = b"RIFF".to_vec();
            wav.extend((36 + bytes).to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16_u32.to_le_bytes());
            wav.extend([1_u16, 1].map(u16::to_le_bytes).concat());
            wav.extend([RATE, RATE * 2].map(u32::to_le_bytes).concat());
            wav.extend([2_u16, 16].map(u16::to_le_bytes).concat());
            wav.extend(b"data");
            wav.extend(bytes.to_le_bytes());
            wav.extend(
                samples
                    .iter()
                    .flat_map(|sample| ((sample * 32_767.0) as i16).to_le_bytes()),
            );
            let path = self.folder.path().join(format!("{name}.wav"));
            fs::write(&path, wav).unwrap();
            self.probe(path)
        }

        fn camera(&self, name: &str, sound: MediaAsset, fps: Rational) -> MediaAsset {
            let mut doc = crate::ingest::project();
            doc.fps = fps;
            doc.resolution = (320, 180);
            let id = sound.id;
            doc.media_pool.push(sound);
            let (operations, _) = crate::append::plan(&doc, id).unwrap();
            apply_batch(&mut doc, &operations).unwrap();
            doc.tracks[0].clips.push(Clip::showing(
                ClipId(99),
                ClipContent::Solid(SolidColor {
                    r: 40,
                    g: 40,
                    b: 40,
                }),
                TimeCode::ZERO..doc.duration,
                TimeCode::ZERO,
            ));
            doc.validate().unwrap();
            let path = self.folder.path().join(format!("{name}.mp4"));
            let movie = Movie::begin(self.media.clone(), Arc::new(doc), path.clone()).unwrap();
            movie.finish().unwrap().unwrap();
            let asset = self.probe(path);
            assert_eq!((asset.kind, asset.fps), (MediaKind::AudioVideo, fps));
            asset
        }

        fn begin(&self, pool: &[&MediaAsset], selected: &[usize]) -> Result<Matching, String> {
            let mut doc = crate::ingest::project();
            doc.media_pool = (1..)
                .zip(pool)
                .map(|(id, asset)| MediaAsset {
                    id: AssetId(id),
                    ..(*asset).clone()
                })
                .collect();
            Matching::begin(self.media.clone(), Arc::new(doc), selected)
        }

        fn matched(&self, pool: &[&MediaAsset], selected: &[usize]) -> Marks {
            let job = self.begin(pool, selected)?;
            let start = Instant::now();
            while !job.finished() {
                assert!(start.elapsed() < Duration::from_secs(60));
                thread::sleep(Duration::from_millis(1));
            }
            job.finish().map(Option::unwrap)
        }
    }

    #[test]
    fn measured_marks_place_an_external_recorder_and_two_cameras_in_sync() {
        let studio = Studio::open();
        let event = talk(1, 24.0);
        let unused = studio.sound("unused", &event, 0.0, 4.0);
        let recorder = studio.sound("recorder", &event, 1.0, 20.0);
        let sound = studio.sound("early", &event, 0.0, 12.0);
        let early = studio.camera("early camera", sound, rate(24_000, 1_001));
        let sound = studio.sound("late", &event, 3.52, 11.0);
        let late = studio.camera("late camera", sound, rate(25, 1));
        let pool = [&unused, &late, &recorder, &early];

        let marks = studio.matched(&pool, &[3, 1, 2]).unwrap();

        assert_eq!(marks.len(), 4);
        assert_eq!(marks[0], -1);
        let mut doc = crate::ingest::project();
        doc.media_pool = (1..)
            .zip(pool)
            .map(|(id, asset)| MediaAsset {
                id: AssetId(id),
                ..asset.clone()
            })
            .collect();
        let mut timeline = Timeline::new(BundleWriteAdmission::new_document(), Arc::new(doc));
        let sources: Vec<_> = (1..4).map(|i| (i, TimeCode(marks[i]))).collect();
        timeline.append_cameras(&sources, 1, 2).unwrap();
        let members = &timeline.document().catalog.sync_groups[0].members;
        let offsets: Vec<_> = members.iter().map(|m| (m.asset.0, m.offset.0)).collect();
        println!("marks {marks:?}, offsets {offsets:?}");
        for ((asset, offset), (expected_asset, seconds)) in
            offsets.into_iter().zip([(2, 2.52), (3, 0.0), (4, -1.0)])
        {
            assert_eq!(asset, expected_asset);
            let error = offset as f64 - seconds * 30.0;
            assert!(error.abs() <= 1.0, "asset {asset}: {error} frames");
        }
    }

    #[test]
    fn nothing_is_synced_when_the_sound_cannot_place_every_recording() {
        let studio = Studio::open();
        let event = talk(2, 22.0);
        let recorder = studio.sound("recorder", &event, 0.0, 20.0);
        let first = studio.sound("first", &event, 0.0, 8.0);
        let second = studio.sound("second", &event, 11.0, 8.0);
        let silent = studio.sound("silent", &vec![0.0; 8 * RATE as usize], 0.0, 8.0);
        let stranger = studio.sound("stranger", &talk(3, 9.0), 0.0, 8.0);
        let mute = MediaAsset {
            kind: MediaKind::Video,
            name: "mute.mp4".into(),
            ..first.clone()
        };
        let pool = [&recorder, &first, &second, &silent, &stranger, &mute];

        for (selected, refusal) in [
            (&[0, 1, 3][..], "silent.wav: No clear match in the sound."),
            (&[0, 4][..], "stranger.wav: No clear match in the sound."),
            (&[0, 1, 2][..], "No common sync frame"),
            (&[0, 5][..], "mute.mp4: This recording has no sound."),
            (&[0, 6][..], "Missing source"),
            (&[0, 0][..], "Select at least 2 sources"),
        ] {
            assert_eq!(studio.matched(&pool, selected).unwrap_err(), refusal);
        }

        let job = studio.begin(&pool, &[0, 1]).unwrap();
        job.cancel();
        assert_eq!(job.finish(), Ok(None));
        let job = studio.begin(&pool, &[0, 3]).unwrap();
        while !job.finished() {
            thread::yield_now();
        }
        job.cancel();
        assert_eq!(job.finish(), Ok(None));
    }

    #[test]
    fn clocks_that_run_apart_are_not_accepted_as_one_offset() {
        let asset = MediaAsset {
            name: "Side".into(),
            ..crate::cut::tests::linked().media_pool.remove(0)
        };
        let offset = SoundOffset {
            offset_microseconds: -40_000,
            confidence_basis_points: 9_000,
            overlap_milliseconds: 60_000,
            drift_microseconds: 90_000,
        };
        assert_eq!(start(&asset, SoundMatch::Matched(offset)), Ok(-40_000));
        assert_eq!(
            start(&asset, SoundMatch::Drifts(offset)).unwrap_err(),
            "Side: The clocks run apart."
        );
    }

    #[test]
    fn marks_stay_inside_each_source_and_agree_within_one_frame_of_the_slowest_clock() {
        let take = |start, fps, frames| Take { start, fps, frames };
        let spread = |takes: &[Take], sync: Rational| {
            let marks = common_marks(takes, sync).unwrap();
            let frame = 1_000_000.0 * f64::from(sync.denominator()) / f64::from(sync.numerator());
            let starts = takes.iter().zip(marks).map(|(take, mark)| {
                assert!((0..take.frames).contains(&mark));
                let counted = map_frames(TimeCode(mark), take.fps, sync).unwrap();
                take.start as f64 / frame + counted.0 as f64
            });
            let (least, most) = starts.fold((f64::MAX, f64::MIN), |(least, most), at| {
                (least.min(at), most.max(at))
            });
            most - least
        };
        let three = [0, 10_000, 20_000].map(|start| take(start, rate(30, 1), 300));
        assert!(spread(&three, rate(60, 1)) <= 2.0);
        let takes = [
            take(0, rate(30, 1), 600),
            take(2_512_000, rate(24_000, 1_001), 240),
            take(4_207_000, rate(25, 1), 300),
            take(-1_300_000, rate(60_000, 1_001), 900),
        ];
        for sync in [rate(24_000, 1_001), rate(25, 1), rate(30, 1), rate(60, 1)] {
            assert!(spread(&takes, sync) <= 1.0, "{sync:?}");
        }
        let takes = [
            take(0, rate(30, 1), 600),
            take(2_522_000, rate(24_000, 1_001), 240),
            take(1_467_000, rate(25, 1), 300),
        ];
        assert!(spread(&takes, rate(60, 1)) < 0.5);
        assert_eq!(
            common_marks(
                &[take(0, rate(30, 1), 90), take(3_000_000, rate(30, 1), 90)],
                rate(30, 1)
            ),
            None
        );
    }
}
