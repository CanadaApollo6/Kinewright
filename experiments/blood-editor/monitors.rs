use std::time::{Duration, Instant};

use kinewright_core::{
    Analysis, Document, MediaAsset, SyncGroupId, ThumbnailFrame, TimeCode, VisualAssetResult,
    VisualRequestKind, angles_at,
};

pub(crate) const CAMERA_COUNT: usize = 9;
const WIDTH: u32 = 240;
const OUTSTANDING: usize = 2;
const PAUSED_ATTEMPTS: u32 = 3;
const PLAYING_INTERVAL: Duration = Duration::from_millis(166);
const RETRY: Duration = Duration::from_millis(250);
const LOST: Duration = Duration::from_secs(5);
const REMEMBERED: usize = 32;

#[derive(Default)]
pub(crate) struct Monitors {
    next: u64,
    playing: bool,
    group: Option<SyncGroupId>,
    slots: [Slot; CAMERA_COUNT],
    pending: Vec<Pending>,
    refused: Option<Instant>,
}

#[derive(Default)]
struct Slot {
    camera: Option<MediaAsset>,
    at: TimeCode,
    frame: Option<ThumbnailFrame>,
    asked: Option<Instant>,
    failures: u32,
}

struct Pending {
    token: u64,
    slot: Option<usize>,
    at: TimeCode,
    sent: Instant,
    lost: bool,
}

impl Slot {
    fn exact(&self) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| frame.key.source_at == self.at)
    }

    fn due(&self, playing: bool, now: Instant) -> bool {
        if !playing && self.failures >= PAUSED_ATTEMPTS {
            return false;
        }
        let backoff = match self.failures {
            0 => Duration::ZERO,
            failures => RETRY * (1 << (failures - 1).min(4)),
        };
        let interval = if playing {
            backoff.max(PLAYING_INTERVAL)
        } else {
            backoff
        };
        self.asked
            .is_none_or(|asked| now.duration_since(asked) >= interval)
    }

    fn show(&mut self, frame: &ThumbnailFrame, playing: bool) {
        self.failures = 0;
        let newer = self
            .frame
            .as_ref()
            .is_none_or(|shown| shown.request_generation < frame.request_generation);
        if newer && (playing || frame.key.source_at == self.at) {
            self.frame = Some(frame.clone());
        }
    }

    fn fail(&mut self, playing: bool) {
        self.failures = self.failures.saturating_add(1);
        if (!playing || self.failures >= PAUSED_ATTEMPTS) && !self.exact() {
            self.frame = None;
        }
    }
}

impl Monitors {
    pub(crate) fn reset(&mut self) {
        self.group = None;
        self.slots = Default::default();
        for pending in &mut self.pending {
            pending.slot = None;
        }
    }

    pub(crate) fn receive(&mut self, result: &VisualAssetResult) {
        let (token, path, key) = match result {
            VisualAssetResult::Thumbnail(frame) => {
                (frame.request_generation, &frame.path, frame.key)
            }
            VisualAssetResult::Failed {
                request: VisualRequestKind::Thumbnail(key),
                request_generation,
                path,
                ..
            } => (*request_generation, path, *key),
            _ => return,
        };
        let Some(index) = self.pending.iter().position(|p| p.token == token) else {
            return;
        };
        let pending = &self.pending[index];
        if key.source_at != pending.at || key.max_width != WIDTH {
            return;
        }
        if let Some(number) = pending.slot {
            let slot = &mut self.slots[number];
            if slot
                .camera
                .as_ref()
                .is_none_or(|camera| camera.id != key.asset || &camera.path != path)
            {
                return;
            }
            match result {
                VisualAssetResult::Thumbnail(frame) => slot.show(frame, self.playing),
                VisualAssetResult::Failed { message, .. } => {
                    eprintln!("Camera preview unavailable: {message}");
                    slot.fail(self.playing);
                }
                VisualAssetResult::Waveform(_) => (),
            }
        }
        self.pending.remove(index);
    }

    pub(crate) fn update(
        &mut self,
        media: &dyn Analysis,
        doc: &Document,
        at: TimeCode,
        playing: bool,
    ) {
        self.step(
            doc,
            at,
            playing,
            Instant::now(),
            |camera, at, width, token| media.request_thumbnail(camera, at, width, token),
        );
    }

    pub(crate) fn frame(&self, slot: usize) -> Option<&ThumbnailFrame> {
        self.slots.get(slot)?.frame.as_ref()
    }

    fn step(
        &mut self,
        doc: &Document,
        at: TimeCode,
        playing: bool,
        now: Instant,
        request: impl FnMut(MediaAsset, TimeCode, u32, u64) -> bool,
    ) {
        if self.playing && !playing {
            for slot in &mut self.slots {
                slot.failures = 0;
            }
        }
        self.playing = playing;
        self.follow(doc, at);
        self.expire(now);
        self.send(now, request);
    }

    fn follow(&mut self, doc: &Document, at: TimeCode) {
        let here = angles_at(doc, at);
        let group = here.as_ref().map(|here| here.group);
        let regrouped = group != self.group;
        self.group = group;
        for (number, slot) in self.slots.iter_mut().enumerate() {
            let shown = here
                .as_ref()
                .and_then(|here| here.angles.iter().find(|a| a.number == number + 1))
                .and_then(|angle| Some((doc.asset(angle.asset)?, angle.source_at?)));
            let camera = shown.map(|(camera, _)| camera);
            if regrouped || slot.camera.as_ref() != camera {
                *slot = Slot {
                    camera: camera.cloned(),
                    ..Slot::default()
                };
                for pending in &mut self.pending {
                    if pending.slot == Some(number) {
                        pending.slot = None;
                    }
                }
            }
            if let Some((_, source_at)) = shown {
                if !self.playing && slot.at != source_at {
                    slot.failures = 0;
                }
                slot.at = source_at;
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        for pending in &mut self.pending {
            if !pending.lost && now.duration_since(pending.sent) >= LOST {
                pending.lost = true;
                if let Some(number) = pending.slot {
                    self.slots[number].fail(self.playing);
                }
            }
        }
        self.pending.retain(|p| p.slot.is_some() || !p.lost);
        let excess = self.pending.len().saturating_sub(REMEMBERED);
        self.pending.drain(..excess);
    }

    fn send(
        &mut self,
        now: Instant,
        mut request: impl FnMut(MediaAsset, TimeCode, u32, u64) -> bool,
    ) {
        if self
            .refused
            .is_some_and(|at| now.duration_since(at) < RETRY)
        {
            return;
        }
        while self.pending.iter().filter(|p| !p.lost).count() < OUTSTANDING {
            let waiting = |number: usize| {
                self.pending
                    .iter()
                    .any(|p| !p.lost && p.slot == Some(number))
            };
            let Some((number, camera)) = self
                .slots
                .iter()
                .enumerate()
                .filter(|(number, slot)| {
                    !slot.exact() && !waiting(*number) && slot.due(self.playing, now)
                })
                .filter_map(|(number, slot)| Some((number, slot.camera.as_ref()?)))
                .min_by_key(|(number, _)| self.slots[*number].asked)
            else {
                return;
            };
            let camera = camera.clone();
            let at = self.slots[number].at;
            self.next += 1;
            if !request(camera, at, WIDTH, self.next) {
                self.refused = Some(now);
                return;
            }
            self.slots[number].asked = Some(now);
            self.pending.push(Pending {
                token: self.next,
                slot: Some(number),
                at,
                sent: now,
                lost: false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{
        AssetId, Clip, ClipContent, ClipId, MediaCatalog, MediaKind, Rational, RgbaImage,
        SyncGroup, SyncGroupMember, ThumbnailKey, Track, TrackId, TrackKind, WaveformData,
    };
    use std::sync::Arc;

    type Asked = (AssetId, i64, u64);

    fn shoot(cameras: u64) -> Document {
        let fps = Rational::new(30, 1).unwrap();
        let media_pool = (1..=cameras)
            .map(|id| MediaAsset {
                id: AssetId(id),
                path: format!("camera-{id}.mov").into(),
                name: format!("camera {id}"),
                kind: MediaKind::Video,
                fps,
                duration: TimeCode(300),
                resolution: Some((1920, 1080)),
                remote_locator: None,
                source_fingerprint: Default::default(),
                color_description: Default::default(),
                hdr_source_metadata: vec![],
                assumed_from: None,
            })
            .collect();
        let mut clip = Clip::showing(
            ClipId(1),
            ClipContent::Media,
            TimeCode(0)..TimeCode(300),
            TimeCode(0),
        );
        clip.asset = AssetId(1);
        let members = (1..=cameras)
            .map(|id| SyncGroupMember {
                asset: AssetId(id),
                offset: TimeCode::ZERO,
                angle_name: format!("Camera {id}"),
            })
            .collect();
        Document {
            fps,
            duration: TimeCode(300),
            media_pool,
            tracks: vec![Track {
                id: TrackId(1),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![clip],
            }],
            catalog: MediaCatalog {
                sync_groups: vec![SyncGroup {
                    id: SyncGroupId(1),
                    name: "shoot".into(),
                    members,
                }],
                ..Default::default()
            },
            ..Document::default()
        }
    }

    fn step(
        monitors: &mut Monitors,
        doc: &Document,
        at: i64,
        playing: bool,
        now: Instant,
    ) -> Vec<Asked> {
        let mut asked = vec![];
        monitors.step(
            doc,
            TimeCode(at),
            playing,
            now,
            |camera, at, width, token| {
                assert_eq!(width, WIDTH);
                asked.push((camera.id, at.0, token));
                true
            },
        );
        asked
    }

    fn key((asset, at, _): Asked) -> ThumbnailKey {
        ThumbnailKey {
            asset,
            source_at: TimeCode(at),
            max_width: WIDTH,
        }
    }

    fn ready(doc: &Document, asked: Asked) -> VisualAssetResult {
        VisualAssetResult::Thumbnail(ThumbnailFrame {
            key: key(asked),
            request_generation: asked.2,
            path: doc.asset(asked.0).unwrap().path.clone(),
            image: Arc::new(RgbaImage {
                width: 1,
                height: 1,
                pixels: vec![0; 4],
            }),
        })
    }

    fn failed(doc: &Document, asked: Asked) -> VisualAssetResult {
        VisualAssetResult::Failed {
            asset: asked.0,
            request_generation: asked.2,
            path: doc.asset(asked.0).unwrap().path.clone(),
            request: VisualRequestKind::Thumbnail(key(asked)),
            message: "no frame".into(),
        }
    }

    fn answer(monitors: &mut Monitors, doc: &Document, asked: &[Asked]) {
        for &one in asked {
            monitors.receive(&ready(doc, one));
        }
    }

    fn shown(monitors: &Monitors, slot: usize) -> Option<i64> {
        monitors.frame(slot).map(|frame| frame.key.source_at.0)
    }

    fn cameras(asked: &[Asked]) -> Vec<u64> {
        asked.iter().map(|(asset, ..)| asset.0).collect()
    }

    #[test]
    fn playing_takes_turns_with_two_requests_out_at_most_six_times_a_second() {
        let doc = shoot(3);
        let mut m = Monitors::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let first = step(&mut m, &doc, 0, true, after(0));
        assert_eq!(cameras(&first), [1, 2]);
        assert!(step(&mut m, &doc, 1, true, after(10)).is_empty());
        answer(&mut m, &doc, &first);
        let third = step(&mut m, &doc, 2, true, after(20));
        assert_eq!(cameras(&third), [3]);
        answer(&mut m, &doc, &third);
        assert!(step(&mut m, &doc, 4, true, after(150)).is_empty());
        assert_eq!(shown(&m, 0), Some(0));
        let again = step(&mut m, &doc, 5, true, after(170));
        assert_eq!(cameras(&again), [1, 2]);
        assert_eq!(shown(&m, 0), Some(0));
        answer(&mut m, &doc, &again);
        assert_eq!(shown(&m, 0), Some(5));
        assert_eq!(cameras(&step(&mut m, &doc, 6, true, after(200))), [3]);
    }

    #[test]
    fn pausing_keeps_the_last_picture_until_the_exact_one_arrives() {
        let doc = shoot(1);
        let mut m = Monitors::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let first = step(&mut m, &doc, 0, true, after(0));
        answer(&mut m, &doc, &first);
        let behind = step(&mut m, &doc, 6, true, after(200));
        assert!(step(&mut m, &doc, 9, false, after(210)).is_empty());
        answer(&mut m, &doc, &behind);
        assert_eq!(shown(&m, 0), Some(0));
        let exact = step(&mut m, &doc, 9, false, after(220));
        assert_eq!(exact[0].1, 9);
        answer(&mut m, &doc, &exact);
        assert_eq!(shown(&m, 0), Some(9));
        assert!(step(&mut m, &doc, 9, false, after(60_000)).is_empty());
    }

    #[test]
    fn gaps_relinks_regrouping_and_reset_drop_pictures_and_late_results() {
        let mut doc = shoot(2);
        doc.catalog.sync_groups[0].members[1].offset = TimeCode(10);
        let mut m = Monitors::default();
        let now = Instant::now();
        let first = step(&mut m, &doc, 50, false, now);
        assert_eq!((first[0].1, first[1].1), (50, 40));
        answer(&mut m, &doc, &first);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (Some(50), Some(40)));

        let cut = step(&mut m, &doc, 5, false, now);
        assert_eq!(cameras(&cut), [1]);
        assert_eq!(shown(&m, 1), None);
        answer(&mut m, &doc, &cut);

        let before = step(&mut m, &doc, 60, false, now);
        step(&mut m, &doc, 5, false, now);
        assert!(step(&mut m, &doc, 60, false, now).is_empty());
        answer(&mut m, &doc, &before);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (Some(60), None));
        let back = step(&mut m, &doc, 60, false, now);
        answer(&mut m, &doc, &back);
        assert_eq!(shown(&m, 1), Some(50));

        let late = step(&mut m, &doc, 70, false, now);
        let old = doc.clone();
        doc.media_pool[0].path = "moved.mov".into();
        assert!(step(&mut m, &doc, 70, false, now).is_empty());
        assert_eq!(shown(&m, 0), None);
        answer(&mut m, &old, &late);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (None, Some(60)));
        let relinked = step(&mut m, &doc, 70, false, now);
        answer(&mut m, &doc, &relinked);
        assert_eq!(shown(&m, 0), Some(70));

        doc.catalog.sync_groups[0].id = SyncGroupId(2);
        let regrouped = step(&mut m, &doc, 70, false, now);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (None, None));

        m.reset();
        assert!(step(&mut m, &doc, 70, false, now).is_empty());
        answer(&mut m, &doc, &regrouped);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (None, None));
        let fresh = step(&mut m, &doc, 70, false, now);
        assert!(fresh[0].2 > regrouped[1].2);
        answer(&mut m, &doc, &fresh);
        assert_eq!((shown(&m, 0), shown(&m, 1)), (Some(70), Some(60)));

        doc.tracks[0].clips.clear();
        assert!(step(&mut m, &doc, 70, false, now).is_empty());
        assert_eq!((shown(&m, 0), shown(&m, 1)), (None, None));
    }

    #[test]
    fn lost_requests_are_retried_and_a_late_exact_answer_still_counts() {
        let doc = shoot(1);
        let mut m = Monitors::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let first = step(&mut m, &doc, 0, false, after(0));
        assert!(step(&mut m, &doc, 0, false, after(4_999)).is_empty());
        let second = step(&mut m, &doc, 0, false, after(5_000));
        assert!(second[0].2 > first[0].2);
        answer(&mut m, &doc, &first);
        assert_eq!(shown(&m, 0), Some(0));
        answer(&mut m, &doc, &second);
        assert!(step(&mut m, &doc, 0, false, after(20_000)).is_empty());
    }

    #[test]
    fn failures_back_off_and_a_paused_frame_is_given_up_after_three() {
        let doc = shoot(1);
        let mut m = Monitors::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let first = step(&mut m, &doc, 0, false, after(0));
        answer(&mut m, &doc, &first);

        let one = step(&mut m, &doc, 10, false, after(1_000));
        m.receive(&failed(&doc, one[0]));
        assert_eq!(shown(&m, 0), None);
        assert!(step(&mut m, &doc, 10, false, after(1_249)).is_empty());
        let two = step(&mut m, &doc, 10, false, after(1_250));
        m.receive(&failed(&doc, two[0]));
        assert!(step(&mut m, &doc, 10, false, after(1_749)).is_empty());
        let three = step(&mut m, &doc, 10, false, after(1_750));
        m.receive(&failed(&doc, three[0]));
        assert!(step(&mut m, &doc, 10, false, after(3_600_000)).is_empty());
        assert_eq!(step(&mut m, &doc, 11, false, after(3_600_000))[0].1, 11);

        m.reset();
        let mut tries = 0;
        for ms in (0..60_000).step_by(16) {
            for one in step(&mut m, &doc, ms / 33 % 300, true, after(ms as u64)) {
                m.receive(&failed(&doc, one));
                tries += 1;
            }
        }
        assert!((10..=25).contains(&tries), "{tries}");
    }

    #[test]
    fn a_full_queue_waits_and_other_results_are_ignored() {
        let doc = shoot(1);
        let mut m = Monitors::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        m.step(&doc, TimeCode(0), false, after(0), |_, _, _, _| false);
        assert!(step(&mut m, &doc, 0, false, after(249)).is_empty());
        let asked = step(&mut m, &doc, 0, false, after(250));
        let token = asked[0].2;
        m.receive(&VisualAssetResult::Waveform(Arc::new(WaveformData {
            asset: AssetId(1),
            request_generation: token,
            path: doc.media_pool[0].path.clone(),
            content_sha256: String::new(),
            source_fps: doc.fps,
            source_frames: TimeCode(300),
            peaks: vec![],
        })));
        m.receive(&VisualAssetResult::Failed {
            asset: AssetId(1),
            request_generation: token,
            path: doc.media_pool[0].path.clone(),
            request: VisualRequestKind::Waveform,
            message: "no sound".into(),
        });
        m.receive(&ready(&doc, (AssetId(1), 7, token)));
        assert_eq!(shown(&m, 0), None);
        answer(&mut m, &doc, &asked);
        assert_eq!(shown(&m, 0), Some(0));
    }

    #[test]
    fn nine_positions_hold_their_camera_numbers() {
        let mut doc = shoot(11);
        doc.catalog.sync_groups[0].members[2].offset = TimeCode(100);
        let mut m = Monitors::default();
        let now = Instant::now();
        let mut seen = vec![];
        loop {
            let asked = step(&mut m, &doc, 20, false, now);
            if asked.is_empty() {
                break;
            }
            assert!(asked.len() <= OUTSTANDING);
            answer(&mut m, &doc, &asked);
            seen.extend(cameras(&asked));
        }
        assert_eq!(seen, [1, 2, 4, 5, 6, 7, 8, 9]);
        for slot in 0..CAMERA_COUNT {
            assert_eq!(
                m.frame(slot).map(|frame| frame.key.asset.0),
                (slot != 2).then_some(slot as u64 + 1)
            );
        }
        assert!(m.frame(CAMERA_COUNT).is_none());
    }
}
