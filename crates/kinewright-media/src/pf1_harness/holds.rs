//! PF1-H diagnostics. Only the worker writes during playback, using its
//! existing paint and sample instants under the counters lock.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::{PlayMetrics, Session, Trace};

pub(super) const LIMIT_MS: f64 = 100.0;

#[derive(Debug)]
pub(super) struct ConsumerHold {
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) frame: Option<i64>,
    pub(super) next: Option<i64>,
}

pub(crate) struct EngineHolds {
    events: Vec<Observation>,
    truncated: bool,
}

struct Observation {
    shown: (Instant, i64),
    end: Instant,
    end_by: &'static str,
}

impl EngineHolds {
    fn new() -> Self {
        // A 240 s talk has at most 2,400 disjoint holds above 100 ms.
        Self {
            events: Vec::with_capacity(4096),
            truncated: false,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
        self.truncated = false;
    }

    pub(crate) fn observe(&mut self, shown: (Instant, i64), end: Instant, end_by: &'static str) {
        if end.saturating_duration_since(shown.0).as_secs_f64() * 1e3 <= LIMIT_MS {
            return;
        }
        // A delayed ack can carry a paint older than the last sample.
        // Keep the endpoint that contributed to the engine's maximum.
        if let Some(last) = self.events.last_mut()
            && last.shown == shown
        {
            if end >= last.end {
                last.end = end;
                last.end_by = end_by;
            }
        } else if self.events.len() == self.events.capacity() {
            self.truncated = true;
        } else {
            self.events.push(Observation { shown, end, end_by });
        }
    }
}

pub(super) struct Anchor {
    utc: SystemTime,
    before: Instant,
}

fn event(trace: &Trace, start: f64, end: f64, frame: Option<i64>, end_by: &str) -> Value {
    let samples = &trace.samples;
    let polls =
        &samples[samples.partition_point(|s| s.0 < start)..samples.partition_point(|s| s.0 <= end)];
    json!({
        "start_ms": start, "end_ms": end, "frame": frame, "end_by": end_by,
        "polls": polls.len(), "first_position": polls.first().map(|s| s.1),
        "last_position": polls.last().map(|s| s.1)
    })
}

impl Trace {
    pub(super) fn start(session: &Session) -> (Instant, Self) {
        let mut trace = Self::default();
        if std::env::var_os("PF1_HOLD_TRACE").is_some() {
            let holds = EngineHolds::new();
            session.engine.s4_lane().counters().holds = Some(holds);
            trace.anchor = Some(Anchor {
                before: Instant::now(),
                utc: SystemTime::now(),
            });
        }
        (Instant::now(), trace)
    }

    pub(super) fn report_holds(
        &self,
        route: &str,
        session: &Session,
        start: Instant,
        metrics: &PlayMetrics,
    ) {
        let Some(anchor) = &self.anchor else { return };
        let lane = session.engine.s4_lane();
        let (holds, maximum) = {
            let mut counters = lane.counters();
            (counters.holds.take().unwrap(), counters.stats.max_held_ms)
        };
        let offset = |t: Instant| t.duration_since(start).as_secs_f64() * 1e3;
        let engine: Vec<_> = holds
            .events
            .iter()
            .map(|e| {
                let (since, frame) = e.shown;
                event(
                    self,
                    offset(since),
                    offset(e.end),
                    (frame >= 0).then_some(frame),
                    e.end_by,
                )
            })
            .collect();
        let consumer: Vec<_> = metrics
            .holds
            .iter()
            .map(|hold| {
                let end_by = if hold.next.is_some() {
                    "receipt"
                } else {
                    "boundary"
                };
                event(self, hold.start, hold.end, hold.frame, end_by)
            })
            .collect();
        let record = json!({
            "route": route, "valid": metrics.valid,
            "start_utc_s": anchor.utc.duration_since(UNIX_EPOCH).unwrap().as_secs_f64(),
            "anchor_span_ms": (start - anchor.before).as_secs_f64() * 1e3,
            "end_ms": self.end, "consumer": consumer, "engine": engine,
            "held_max_ms": metrics.held_max, "engine_held_max_ms": maximum,
            "engine_truncated": holds.truncated
        });
        println!("PF1_HOLDS {record}");
    }
}

#[test]
fn consumer_holds_span_missing_polls_and_window_edges() {
    let trace = Trace {
        samples: vec![(0.0, 0), (100.0, 1), (405.0, 5)],
        arrivals: vec![
            (105.0, 0, 1),
            (145.0, 0, 1),
            (160.0, 3, 2),
            (255.0, 3, 3),
            (355.0, 4, 4),
            (520.0, 6, 6),
        ],
        end: Some(510.0),
        anchor: Some(Anchor {
            utc: UNIX_EPOCH,
            before: Instant::now(),
        }),
    };
    let metrics = trace.metrics(6, 85.0);
    let intervals: Vec<_> = metrics
        .holds
        .iter()
        .map(|h| (h.start, h.end, h.frame, h.next))
        .collect();
    assert_eq!(
        intervals,
        [
            (0.0, 105.0, None, Some(0)),
            (105.0, 255.0, Some(0), Some(3)),
            (355.0, 510.0, Some(4), None)
        ]
    );
    let skipped = event(&trace, 105.0, 255.0, Some(0), "receipt");
    assert_eq!(skipped["polls"], 0);
    assert!(skipped["first_position"].is_null());
    let off = Trace {
        anchor: None,
        ..trace
    }
    .metrics(6, 85.0);
    assert!(off.holds.is_empty());
    assert!((off.held_max - metrics.held_max).abs() < f64::EPSILON);
    assert!((metrics.held_max - 155.0).abs() < f64::EPSILON);
}

#[test]
fn engine_holds_use_ack_paints_and_coalesce_open_samples() {
    use crate::stats::{Ack, Counters};
    let start = Instant::now();
    let time = |ms| start + Duration::from_millis(ms);
    let mut counters = Counters::default();
    counters.holds = Some(EngineHolds::new());
    counters.begin(start, 0, 33.0, 30, 1);
    counters.sample(time(150), Some(4));
    counters.sample(time(170), Some(5));
    counters.clear([0; 4]);
    counters.begin(time(200), 0, 33.0, 30, 2);
    let ack = |ms, at| Ack {
        epoch: 2,
        at,
        painted: time(ms),
        expired: false,
    };
    counters.receive(ack(205, 0));
    counters.sample(time(305), Some(3));
    counters.sample(time(330), Some(4));
    counters.receive(ack(347, 4));
    counters.sample(time(350), Some(4));
    counters.receive(ack(380, 4));
    counters.sample(time(460), Some(7));
    counters.end(time(520), Some(9));
    counters.receive(ack(495, 8));
    counters.sample(time(540), None);
    let events = counters.holds.unwrap().events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].shown, (time(205), 0));
    assert_eq!(events[0].end, time(347));
    assert_eq!(events[0].end_by, "paint");
    assert_eq!(events[1].shown, (time(347), 4));
    assert_eq!(events[1].end, time(520));
    assert_eq!(events[1].end_by, "sample");
    assert!((counters.stats.max_held_ms - 173.0).abs() < 1e-6);
}

#[test]
fn engine_holds_flag_overflow_without_growing_the_buffer() {
    let mut holds = EngineHolds {
        events: Vec::with_capacity(1),
        truncated: false,
    };
    let start = Instant::now();
    let later = start + Duration::from_millis(100);
    holds.observe((start, 0), later, "sample");
    assert!(holds.events.is_empty());
    holds.observe((start, 0), later + Duration::from_millis(1), "paint");
    holds.observe((later, 1), later + Duration::from_secs(1), "sample");
    assert!(holds.truncated);
    assert_eq!(holds.events.len(), 1);
    assert_eq!(holds.events[0].shown, (start, 0));
    holds.clear();
    assert!(!holds.truncated && holds.events.is_empty());
}
