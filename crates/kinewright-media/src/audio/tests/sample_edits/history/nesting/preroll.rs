use super::*;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const RATE: u32 = 96_000;

fn filtered_shot(frames: i64) -> (GeneratedMedia, Document) {
    let (media, mut doc) = stereo_shot(RATE, false, TimeCode(frames));
    for depth in 1..=COMPOSITE_DEPTH_MAX {
        if depth > 1 {
            wrap_audio(&mut doc, depth as u64);
        }
        doc.composites.last_mut().unwrap().audio_mix.master.effects = filtered_limiter();
    }
    doc.validate().unwrap();
    assert_eq!(doc.duration, TimeCode(frames));
    (media, doc)
}

fn reference(frames: usize) -> Vec<f32> {
    let mut picture = [0.25, -0.125].repeat(frames);
    let mut expected = [0.375, 0.125].repeat(frames - 1);
    expected.extend([0.25, -0.125]);
    for _ in 0..COMPOSITE_DEPTH_MAX {
        eq_reference(
            RATE,
            frames - 1,
            &filtered_limiter(),
            &mut expected,
            &mut picture,
        );
    }
    expected
}

#[derive(Debug, Default)]
struct Replay {
    anchors: BTreeMap<u64, usize>,
    input_frames: u64,
    media_frames: u64,
}

impl Replay {
    fn count(&mut self, mixer: &AudioMixer) {
        self.input_frames += mixer.cursor_sample - mixer.decode_from;
        for source in &mixer.sources {
            match &source.feed {
                SoundFeed::Shot { mixer, .. } => self.count(mixer),
                SoundFeed::Media { .. } if feed_opened(source) => {
                    *self.anchors.entry(mixer.decode_from).or_default() += 1;
                    self.media_frames += source.next_project_sample - source.project_sample_start;
                }
                SoundFeed::Media { .. } => {}
            }
        }
    }
}

fn play(doc: &Document, from: TimeCode, expected: &[f32]) -> Work {
    let now = Instant::now();
    let mut mixer = AudioMixer::open(doc, from, RATE, 2, None).unwrap();
    let open = now.elapsed();
    let mut before = Work::default();
    before.count(&mixer);
    assert_eq!(before.opened_feeds, 0);
    eprintln!("planned {} {} {before:?}", doc.duration.0, from.0);
    let start = Instant::now();
    let mut actual = Vec::with_capacity(expected.len());
    let mut worst = Duration::ZERO;
    while let Some(chunk) = {
        let t = Instant::now();
        let chunk = mixer.next_chunk().unwrap();
        worst = worst.max(t.elapsed());
        chunk
    } {
        actual.extend(chunk);
    }
    let render = start.elapsed();
    let mut work = Work::default();
    work.count(&mixer);
    let mut hist = Replay::default();
    hist.count(&mixer);
    eprintln!(
        "frames={} from={} open_us={} render_us={} worst_us={} samples={} {work:?} {hist:?}",
        doc.duration.0,
        from.0,
        open.as_micros(),
        render.as_micros(),
        worst.as_micros(),
        actual.len() / 2
    );
    let last = &actual[actual.len() - 4..];
    eprintln!("first={:?} last={last:?}", &actual[..2]);
    check_pcm(&actual, expected);
    assert!(hist.anchors.len() <= COMPOSITE_DEPTH_MAX + 1, "{hist:?}");
    let limit = if doc.duration == TimeCode(61) {
        9_000_000
    } else {
        37_000_000
    };
    assert!(hist.input_frames <= limit, "{hist:?}");
    work
}

fn assert_nested_filtered_limiters(frames: i64) {
    let (_media, doc) = filtered_shot(frames);
    let end = usize::try_from(frame_to_samples(doc.duration, RATE, doc.fps)).unwrap();
    assert_eq!(
        end as u64,
        2 * frame_to_samples(doc.duration, 48_000, doc.fps) + 1
    );
    let expected = reference(end);
    for from in [TimeCode::ZERO, TimeCode(frames - 1)] {
        let first = usize::try_from(frame_to_samples(from, RATE, doc.fps)).unwrap();
        let work = play(&doc, from, &expected[2 * first..]);
        assert!(
            work.opened_feeds <= 2 * (COMPOSITE_DEPTH_MAX + 1),
            "{frames} {from:?} {work:?}"
        );
    }
}

#[test]
fn nested_filtered_limiters_with_distinct_preroll() {
    assert_nested_filtered_limiters(61);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn long_nested_filtered_limiters() {
    assert_nested_filtered_limiters(601);
}
