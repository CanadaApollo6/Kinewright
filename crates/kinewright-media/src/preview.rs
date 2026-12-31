//! PF1 S2a: the preview thread (H-1), its transport jobs (R-3, S-1) and the
//! agent lane (R-4).
//!
//! The media worker keeps `Control` handling, the audio fill and the clock;
//! it posts jobs into the [`Lane`] and never renders. The preview thread owns
//! the one synchronous preview [`FrameRenderer`] and serves every preview
//! render: transport jobs through the slot, agent jobs through a bounded FIFO.
//!
//! Lock order (H-4): the lane lock is a leaf. Nothing that could lock (reply
//! senders, documents, libraries) is dropped under it, and nothing renders,
//! sends or wakes while holding it.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    ops::{Deref, DerefMut},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TrySendError};
use kinewright_core::{
    Document, FrameStamp, FrameTexture, MediaError, PreviewFrame, Rational, RgbaImage, TimeCode,
};

use crate::{
    decode::VideoDecoder,
    derived_cache::CacheStats,
    engine::{SharedClock, monitor_max_width, send_latest},
    frame::{CachedFrame, WorkingFrame},
    lut_store::LutLibrary,
    render::{
        DecodeStrategy, FRAME_CACHE_BYTE_BUDGET, FrameRenderer, FrameSizes, PREFETCH_FRAMES,
        ReaderDemand, RenderScale, SourceSpec, SuppliedFrames, TitleCacheKey, VideoSourceKey,
        document_source_keys,
    },
    sched::{
        Admission, Next, PausedView, PermitBook, Planned, Poll, Posted, Readers, WaitStep,
        WaitView, Weighed, paused_superseded, plan_playback, wait_step,
    },
    stats::{ACK_QUEUE, Ack, Counters},
};

/// R-4: at most this many agent jobs wait; a full queue replies at once.
pub(crate) const AGENT_QUEUE_LIMIT: usize = 8;
/// A playback hold re-reads the clock this often while it waits.
const HOLD_POLL: Duration = Duration::from_millis(1);
/// Revocation has no wakeup, so idle readers and permit waiters poll for it.
const AUTHORITY_POLL: Duration = Duration::from_millis(50);

/// Amendment R43 (RS-1): the longest a new document's first frame (or an
/// agent's cache clear) waits for retired readers to close their files.
/// What neither the stop flag nor the interrupt can end is one libavcodec
/// call and one frame conversion already running, tens of milliseconds for
/// the largest sources; 200 ms covers that with room, keeps an edit that
/// removes a source under the 250 ms bound, and is short enough that a
/// reader blocked in the OS costs a stall, not a hang.
pub(crate) const RETIRE_DEADLINE: Duration = Duration::from_millis(200);

pub(crate) fn worker_stopped() -> MediaError {
    MediaError::Backend("media worker stopped".to_owned())
}

pub(crate) type Wakeup = Arc<dyn Fn() + Send + Sync>;

thread_local! {
    /// H-4: this thread holds `Sched` (a drop guard asserts it does not).
    static HOLDING_SCHED: Cell<bool> = const { Cell::new(false) };
}

/// The `Sched` (lane state) guard; it marks its thread as holding the lock
/// so K-1's drop guard can assert it never releases under it (H-4).
pub(crate) struct Sched<'a>(Option<MutexGuard<'a, LaneState>>);

impl<'a> Sched<'a> {
    fn new(guard: MutexGuard<'a, LaneState>) -> Self {
        HOLDING_SCHED.set(true);
        Self(Some(guard))
    }

    fn take(&mut self) -> MutexGuard<'a, LaneState> {
        HOLDING_SCHED.set(false);
        self.0.take().expect("Sched is held")
    }

    /// Wait on `condvar`, `Sched` released meanwhile.
    pub(crate) fn wait(mut self, condvar: &Condvar) -> Self {
        let waited = condvar.wait(self.take());
        Self::new(waited.unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn wait_timeout(mut self, condvar: &Condvar, timeout: Duration) -> Self {
        let waited = condvar.wait_timeout(self.take(), timeout);
        Self::new(waited.unwrap_or_else(PoisonError::into_inner).0)
    }
}

impl Deref for Sched<'_> {
    type Target = LaneState;

    fn deref(&self) -> &LaneState {
        self.0.as_ref().expect("Sched is held")
    }
}

impl DerefMut for Sched<'_> {
    fn deref_mut(&mut self) -> &mut LaneState {
        self.0.as_mut().expect("Sched is held")
    }
}

impl Drop for Sched<'_> {
    fn drop(&mut self) {
        if self.0.take().is_some() {
            HOLDING_SCHED.set(false);
        }
    }
}

/// K-1's drop guard: bytes of the scheduler's live count, released under
/// `Sched` when the last owner drops, never by a thread holding it (H-4).
pub(crate) struct Hold {
    bytes: usize,
    lane: Weak<Lane>,
}

impl Hold {
    /// Adopt `bytes` already reserved under `Sched`.
    fn adopt(lane: &Arc<Lane>, bytes: usize) -> Self {
        let lane = Arc::downgrade(lane);
        Self { bytes, lane }
    }

    /// Release all but `bytes` (the title rasters still cached).
    fn shrink_to(&mut self, bytes: usize) {
        let excess = self.bytes.saturating_sub(bytes);
        self.bytes -= excess;
        release(&self.lane, excess);
    }
}

fn release(lane: &Weak<Lane>, bytes: usize) {
    debug_assert!(
        !HOLDING_SCHED.get(),
        "H-4: a reservation released under Sched"
    );
    let Some(lane) = lane.upgrade().filter(|_| bytes > 0) else {
        return;
    };
    lane.lock().readers.release(bytes);
    // H-3: a reservation release wakes both.
    lane.notify();
    lane.work.notify_all();
}

impl Drop for Hold {
    fn drop(&mut self) {
        release(&self.lane, self.bytes);
    }
}

/// A reader's frame and its reservation: the bytes stay live while any
/// clone does (ring, handoff, a render's pin).
#[derive(Clone)]
pub(crate) struct Pinned {
    pub(crate) frame: WorkingFrame,
    hold: Arc<Hold>,
}

impl Weighed for Pinned {
    fn bytes(&self) -> usize {
        self.hold.bytes
    }

    fn pinned(&self) -> bool {
        Arc::strong_count(&self.hold) > 1
    }
}

impl CachedFrame for Pinned {
    fn byte_len(&self) -> usize {
        self.frame.byte_len()
    }

    fn shared_buffer_id(&self) -> usize {
        self.frame.shared_buffer_id()
    }
}

/// What a transport job renders: the document and LUT library current at
/// its stamp, bound by the worker when it posts (R-1).
#[derive(Clone)]
pub(crate) struct Scene {
    pub(crate) inputs: Option<Arc<crate::owned_io::PlaybackInputs>>,
    pub(crate) legacy_media: Option<kinewright_core::LegacyMediaGrant>,
    pub(crate) document: Arc<Document>,
    pub(crate) lut: Arc<LutLibrary>,
    /// Bumped by every `set_document`: the preview clears its caches.
    pub(crate) generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobKind {
    /// Exactly `at`, once (S-1).
    Paused(TimeCode),
    /// Clock-following frames from `from` (R-3); stays in the slot.
    Playback { from: TimeCode },
}

#[derive(Clone)]
pub(crate) struct TransportJob {
    pub(crate) kind: JobKind,
    pub(crate) stamp: FrameStamp,
    pub(crate) scene: Scene,
    #[cfg(feature = "blood-smear")]
    pub(crate) preroll: Option<Sender<()>>,
}

pub(crate) enum AgentWork {
    Thumbnail {
        inputs: Option<Arc<crate::owned_io::PlaybackInputs>>,
        legacy_media: Option<kinewright_core::LegacyMediaGrant>,
        document: Arc<Document>,
        lut: Arc<LutLibrary>,
        at: TimeCode,
        max_width: u32,
        reply: Sender<Result<RgbaImage, MediaError>>,
    },
    CacheStats {
        clear: bool,
        reply: Sender<Result<CacheStats, MediaError>>,
    },
    /// Test support: occupy the preview until `release` disconnects.
    #[cfg(any(test, feature = "test-util"))]
    Hold {
        started: Sender<()>,
        release: Receiver<()>,
    },
}

pub(crate) struct AgentJob {
    pub(crate) work: AgentWork,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl AgentJob {
    /// Send `error` as this job's one reply.
    pub(crate) fn reply_error(self, error: MediaError) {
        match self.work {
            AgentWork::Thumbnail { reply, .. } => drop(reply.send(Err(error))),
            AgentWork::CacheStats { reply, .. } => drop(reply.send(Err(error))),
            #[cfg(any(test, feature = "test-util"))]
            AgentWork::Hold { .. } => {}
        }
    }
}

#[derive(Default)]
pub(crate) struct LaneState {
    pub(crate) shutdown: bool,
    /// The transport slot: the newest job replaces a pending one (R-3).
    pub(crate) transport: Option<TransportJob>,
    /// Bumped by every post, so a playback hold sees it was superseded.
    pub(crate) version: u64,
    /// PF1 S2c S-2: the readers' plan is a paused job's.
    pub(crate) paused_plan: bool,
    pub(crate) agent: VecDeque<AgentJob>,
    /// Stamped transport failures, for the worker's R-2 test.
    pub(crate) failures: Vec<(FrameStamp, MediaError)>,
    pub(crate) wakeup: Option<Wakeup>,
    pub(crate) display: Option<(crate::DisplayConfig, Arc<crate::display::Shared>)>,
    /// H-2/H-3 (S2b-1): the readers' plans, states, rings and failures;
    /// K-1 (S2b-3): the scheduler's live bytes.
    pub(crate) readers: Readers<VideoSourceKey, Pinned>,
    /// K-3: synchronous fallback frames by reason: more sources than
    /// readers, a required set over C, and (Amendment R47) a set detained
    /// by detached readers.
    pub(crate) fallbacks: [u64; 3],
}

impl LaneState {
    /// K-3: an empty plan (every unpinned lookahead drops, to drop after
    /// unlock), counted by `reason`: 0 more sources than readers, 1 a
    /// required set over C, 2 (Amendment R47) a set detached readers detain.
    fn fall_back(&mut self, reason: usize, now: Duration) -> Posted<VideoSourceKey, Pinned> {
        self.fallbacks[reason] += 1;
        self.readers.post(Vec::new(), (HashMap::new(), 0), now)
    }
}

/// Amendment R53's witnesses: one reader decode of `at` under plan
/// `version`: the colour conversions, decoded frames and seeks it took.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodeRecord {
    pub(crate) at: i64,
    pub(crate) version: u64,
    pub(crate) converted: u64,
    pub(crate) received: u64,
    pub(crate) seeks: u64,
    /// Amendment R54: the decoded bytes its decoder keeps after it.
    pub(crate) kept: usize,
    /// Amendment R61: the grid times its decoder keeps after it.
    pub(crate) kept_times: usize,
    /// Amendment R63 (F6): the decoded bytes its decoder kept before it.
    pub(crate) held: usize,
}

#[cfg(test)]
impl DecodeRecord {
    /// The decoder's conversions and decoded frames so far, and the
    /// decoded bytes it keeps.
    fn work(decoder: Option<&VideoDecoder>) -> (u64, u64, usize) {
        decoder.map_or((0, 0, 0), |d| {
            (d.probe().converted, d.probe().received, d.kept_bytes())
        })
    }

    fn new(
        (at, version, seeks): (i64, u64, u64),
        before: (u64, u64, usize),
        decoder: Option<&VideoDecoder>,
    ) -> Self {
        let after = Self::work(decoder);
        Self {
            at,
            version,
            converted: after.0 - before.0,
            received: after.1 - before.1,
            seeks,
            kept: decoder.map_or(0, VideoDecoder::kept_bytes),
            kept_times: decoder.map_or(0, |d| d.kept_times().len()),
            held: before.2,
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
type DecodeGate = (i64, Sender<()>, Receiver<()>);

/// The worker/preview hand-off: one leaf lock and the `ready` condvar.
pub(crate) struct Lane {
    state: Mutex<LaneState>,
    ready: Condvar,
    /// H-2: the readers' condvar.
    pub(crate) work: Condvar,
    /// The readers' clock origin (H-2 quiescence).
    epoch: Instant,
    /// I10/I15: an injected advance of the readers' clock.
    #[cfg(test)]
    pub(crate) skew: Mutex<Duration>,
    /// Test support: freeze the reader clock independently of wall time.
    #[cfg(test)]
    reader_clock: Mutex<Option<Duration>>,
    /// Test support: each reader decode first takes one message from this
    /// gate (or proceeds once its sender is gone).
    #[cfg(test)]
    pub(crate) gate: Mutex<Option<Receiver<()>>>,
    /// Test support: a reader decode of exactly this time waits until the
    /// sender is gone.
    #[cfg(test)]
    pub(crate) hold_at: Mutex<Option<(i64, Receiver<()>)>>,
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) decode_hold: Mutex<Option<DecodeGate>>,
    /// Amendment R53's ordering witness: signal the next applied reader
    /// plan's target and transport version, after releasing `Sched`.
    #[cfg(test)]
    plan_posted: Mutex<Option<Sender<(i64, u64)>>>,
    #[cfg(test)]
    pub(crate) d13: Option<Arc<crate::s4_d13::Ledger>>,
    /// K-2: reader decodes that ended `Cancelled`.
    #[cfg(test)]
    pub(crate) cancelled: std::sync::atomic::AtomicUsize,
    /// I10: preview threads an engine started.
    #[cfg(test)]
    pub(crate) previews: std::sync::atomic::AtomicUsize,
    /// Review A F3's barrier: called by a permit waiter each time it wakes,
    /// with `Permits` unlocked.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) woke: Mutex<Option<Arc<dyn Fn(u64) + Send + Sync>>>,
    /// Amendment R41's witness: each reader's open decoder and its source.
    #[cfg(test)]
    decoders: Mutex<HashMap<u64, VideoSourceKey>>,
    /// Amendment R43's witness: reader decoders ever opened.
    #[cfg(test)]
    pub(crate) opens: std::sync::atomic::AtomicUsize,
    /// Amendment R43's witness: the next reader decode of this time panics,
    /// and the reader's id is recorded.
    #[cfg(test)]
    pub(crate) panic_at: Mutex<Option<i64>>,
    #[cfg(test)]
    pub(crate) panicked: Mutex<Vec<u64>>,
    /// Amendment R62's witness: a reader's conversion of this kept time
    /// fails.
    #[cfg(test)]
    pub(crate) fail_conversion: Mutex<Option<i64>>,
    /// Amendment R63's witness (F6): the reader's stop flag is set as it
    /// starts its decode of this time (K-2 stopping it then).
    #[cfg(test)]
    pub(crate) stop_at: Mutex<Option<i64>>,
    /// Amendment R53's witnesses: every reader decode, in order.
    #[cfg(test)]
    pub(crate) decodes: Mutex<Vec<DecodeRecord>>,
    /// Amendment R49's witnesses: a longer drag deadline, so they do not
    /// depend on how fast a render is.
    #[cfg(test)]
    pub(crate) drag_deadline: Mutex<Option<Duration>>,
    /// H-5: the `Permits` monitor, a leaf never taken with `state` (H-4).
    permits: Mutex<PermitBook>,
    permits_cv: Condvar,
    /// R-5's counters: a separate leaf, never taken with `state`.
    counters: Mutex<Counters>,
    /// R35 (re-review 3 D3): paint acks, handed to the worker without a
    /// lock. A full channel drops the newest ack (`acks_overflowed`).
    acks: (Sender<Ack>, Receiver<Ack>),
    acks_overflowed: AtomicU64,
    /// Amendment R37 (start-up): the newest epoch a `play` was issued with,
    /// stored by the caller under `state` (R-3/S-1: a paused job issued
    /// before it is superseded).
    play_issued: AtomicU64,
}

impl Default for Lane {
    fn default() -> Self {
        #[cfg(test)]
        if crate::s4_d13::START.with_borrow(Option::is_some) {
            return Self::with_parallelism(1);
        }
        Self::with_parallelism(thread::available_parallelism().map_or(1, usize::from))
    }
}

impl Lane {
    /// A lane for P = `parallelism`: R readers, a pool of P permits (H-5).
    pub(crate) fn with_parallelism(parallelism: usize) -> Self {
        Self::with_budget(parallelism, FRAME_CACHE_BYTE_BUDGET)
    }

    /// K-1: C = `budget` for the scheduler path (tests shrink it).
    pub(crate) fn with_budget(parallelism: usize, budget: usize) -> Self {
        let state = LaneState {
            readers: Readers::new(parallelism).with_budget(budget),
            ..LaneState::default()
        };
        Self {
            state: Mutex::new(state),
            ready: Condvar::new(),
            work: Condvar::new(),
            epoch: Instant::now(),
            #[cfg(test)]
            skew: Mutex::default(),
            #[cfg(test)]
            reader_clock: Mutex::default(),
            #[cfg(test)]
            drag_deadline: Mutex::default(),
            #[cfg(test)]
            gate: Mutex::default(),
            #[cfg(test)]
            hold_at: Mutex::default(),
            #[cfg(any(test, feature = "test-util"))]
            decode_hold: Mutex::default(),
            #[cfg(test)]
            plan_posted: Mutex::default(),
            #[cfg(test)]
            d13: crate::s4_d13::START.with_borrow(Clone::clone),
            #[cfg(test)]
            cancelled: std::sync::atomic::AtomicUsize::default(),
            #[cfg(test)]
            previews: std::sync::atomic::AtomicUsize::default(),
            #[cfg(test)]
            woke: Mutex::default(),
            #[cfg(test)]
            decoders: Mutex::default(),
            #[cfg(test)]
            opens: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            panic_at: Mutex::default(),
            #[cfg(test)]
            panicked: Mutex::default(),
            #[cfg(test)]
            fail_conversion: Mutex::default(),
            #[cfg(test)]
            stop_at: Mutex::default(),
            #[cfg(test)]
            decodes: Mutex::default(),
            permits: Mutex::new(PermitBook::new(parallelism)),
            permits_cv: Condvar::new(),
            counters: Mutex::default(),
            acks: crossbeam_channel::bounded(ACK_QUEUE),
            acks_overflowed: AtomicU64::new(0),
            play_issued: AtomicU64::new(0),
        }
    }

    /// I10: preview threads an engine started on this lane.
    #[cfg(test)]
    pub(crate) fn previews(&self) -> usize {
        self.previews.load(Ordering::Acquire)
    }

    /// Amendment R41's witness: reader `id` opened (`true`) or closed its
    /// decoder.
    #[cfg(test)]
    fn decoder_open(&self, id: u64, open: bool) {
        if open {
            self.opens.fetch_add(1, Ordering::AcqRel);
        }
        let key = open.then(|| {
            let state = self.lock();
            let slot = state.readers.slots.iter().find(|slot| slot.id == id);
            slot.map(|slot| slot.key.clone())
        });
        // Poison-tolerant: a panicking reader's exit calls this (R43).
        let mut decoders = self.decoders.lock().unwrap_or_else(PoisonError::into_inner);
        match key.flatten() {
            Some(key) => decoders.insert(id, key),
            None => decoders.remove(&id),
        };
    }

    /// Amendment R41's witness: the readers' open decoders on sources
    /// `which` selects.
    #[cfg(test)]
    pub(crate) fn open_decoders(&self, which: impl Fn(&VideoSourceKey) -> bool) -> usize {
        let decoders = self.decoders.lock().expect("decoders");
        decoders.values().filter(|key| which(key)).count()
    }

    fn book(&self) -> MutexGuard<'_, PermitBook> {
        self.permits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// H-5 `PermitWait`: queue for `want` permits and wait at the FIFO; `None`
    /// once the request is cancelled or the lane stops.
    fn acquire(&self, id: u64, want: usize, source: Option<&SourceSpec>) -> Option<usize> {
        let mut book = self.book();
        book.enqueue(id, want);
        let granted = loop {
            if source.is_some_and(|source| source.check_authority().is_err()) {
                book.cancel(id);
                break None;
            }
            match book.poll(id) {
                Poll::Granted(granted) => break Some(granted),
                Poll::Cancelled => break None,
                Poll::Wait => {
                    book = self
                        .permits_cv
                        .wait_timeout(book, AUTHORITY_POLL)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                    #[cfg(test)]
                    {
                        let hook = self.woke.lock().expect("woke").clone();
                        if let Some(hook) = hook {
                            drop(book);
                            hook(id);
                            book = self.book();
                        }
                    }
                }
            }
        };
        drop(book);
        // The next head may be granted from what is left (M58: a waiter
        // that woke before this grant and slept again has no other wake;
        // `a_grant_wakes_the_next_ticket`).
        self.permits_cv.notify_all();
        granted
    }

    /// H-5: a book change (release, exit, cancel), then the waiters look.
    fn permits_change(&self, change: impl FnOnce(&mut PermitBook)) {
        change(&mut self.book());
        self.permits_cv.notify_all();
    }

    /// R-5 permits in use: reader frame threads (≤ P, I11).
    pub(crate) fn permits_in_use(&self) -> usize {
        self.book().in_use()
    }

    pub(crate) fn lock(&self) -> Sched<'_> {
        Sched::new(self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn counters(&self) -> MutexGuard<'_, Counters> {
        self.counters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Playback::ack_presented` (R35): never waits, and takes no lock.
    pub(crate) fn ack(&self, ack: Ack) {
        if let Err(TrySendError::Full(_)) = self.acks.0.try_send(ack) {
            self.acks_overflowed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Acks the full channel dropped since the counters were cleared.
    pub(crate) fn acks_overflowed(&self) -> u64 {
        self.acks_overflowed.load(Ordering::Relaxed)
    }

    /// The worker's counters, with the acks handed over since its last
    /// pass moved in for settlement (R34: the worker alone settles).
    pub(crate) fn settle(&self) -> MutexGuard<'_, Counters> {
        let mut counters = self.counters();
        for ack in self.acks.1.try_iter() {
            counters.receive(ack);
        }
        counters
    }

    /// An explicit `play`: fresh counters, and the acks of the playback
    /// before it discarded.
    pub(crate) fn clear_counters(&self, underruns: [u64; 4]) {
        let mut counters = self.counters();
        for _ in self.acks.1.try_iter() {}
        counters.clear(underruns);
        self.acks_overflowed.store(0, Ordering::Relaxed);
    }

    pub(crate) fn notify(&self) {
        self.ready.notify_all();
    }

    /// Amendment R37 (start-up): a `play` was issued with `epoch`. Stored
    /// under `state`, then `ready` is notified, so a paused `FrameWait`
    /// cannot miss it.
    pub(crate) fn issue_play(&self, epoch: u64) {
        {
            let _state = self.lock();
            self.play_issued.fetch_max(epoch, Ordering::AcqRel);
        }
        self.notify();
    }

    /// Amendment R37 (start-up): a paused job stamped `stamp` was issued
    /// before the newest `play`, which supersedes it (issuance order).
    pub(crate) fn superseded_by_play(&self, stamp: FrameStamp) -> bool {
        self.play_issued.load(Ordering::Acquire) > stamp.epoch
    }

    /// The readers' clock (H-2), advanced by tests (never a sleep).
    pub(crate) fn now(&self) -> Duration {
        #[cfg(test)]
        if let Some(now) = *self.reader_clock.lock().expect("reader clock") {
            return now;
        }
        let now = self.epoch.elapsed();
        #[cfg(test)]
        let now = now + *self.skew.lock().expect("skew");
        now
    }

    /// Amendment R49: how long a paused wait outlives a drag's newer job
    /// (`RETIRE_DEADLINE`; its witnesses may lengthen it).
    #[cfg_attr(
        not(test),
        allow(clippy::unused_self, reason = "the witnesses' override is per lane")
    )]
    fn drag_deadline(&self) -> Duration {
        #[cfg(test)]
        if let Some(deadline) = *self.drag_deadline.lock().expect("drag deadline") {
            return deadline;
        }
        RETIRE_DEADLINE
    }

    /// Replace the transport slot (`None` clears it).
    pub(crate) fn post(&self, job: Option<TransportJob>) {
        let replaced = {
            let mut state = self.lock();
            state.version += 1;
            std::mem::replace(&mut state.transport, job)
        };
        self.notify();
        drop(replaced);
    }

    /// Rebind the pending transport job's library (the table gained
    /// lattices); its stamp and document are unchanged.
    pub(crate) fn rebind(&self, generation: u64, lut: &Arc<LutLibrary>) {
        let replaced = {
            let mut state = self.lock();
            state
                .transport
                .as_mut()
                .filter(|job| job.scene.generation == generation)
                .map(|job| std::mem::replace(&mut job.scene.lut, Arc::clone(lut)))
        };
        drop(replaced);
    }

    /// R-4 push: never waits. A full queue or a stopped lane replies at
    /// once, after unlock; `false` means the job was refused.
    pub(crate) fn try_push(&self, job: AgentJob) -> bool {
        let refusal = {
            let mut state = self.lock();
            if state.shutdown {
                Some(worker_stopped())
            } else if state.agent.len() >= AGENT_QUEUE_LIMIT {
                let full = "preview-thread: agent queue full".to_owned();
                Some(MediaError::Backend(full))
            } else {
                state.agent.push_back(job);
                self.ready.notify_all();
                return true;
            }
        };
        job.reply_error(refusal.unwrap_or_else(worker_stopped));
        false
    }

    /// Queued agent jobs, and how many are cancelled (test support).
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn waiting(&self) -> (usize, usize) {
        let state = self.lock();
        let cancelled = state
            .agent
            .iter()
            .filter(|job| job.cancel.load(Ordering::Acquire))
            .count();
        (state.agent.len(), cancelled)
    }

    pub(crate) fn set_wakeup(&self, wakeup: Wakeup) {
        let replaced = self.lock().wakeup.replace(wakeup);
        drop(replaced);
    }

    pub(crate) fn take_failures(&self) -> Vec<(FrameStamp, MediaError)> {
        std::mem::take(&mut self.lock().failures)
    }

    /// H-6 (1): stop the lane and hand back every queued agent job.
    pub(crate) fn shut_down(&self) -> (Vec<AgentJob>, Option<TransportJob>) {
        let moved = {
            let mut state = self.lock();
            state.shutdown = true;
            let agent = state.agent.drain(..).collect();
            (agent, state.transport.take())
        };
        self.notify();
        self.work.notify_all();
        self.permits_change(|book| book.shutdown = true);
        moved
    }

    /// R-4 cancellation: set the flag under the lock and notify `ready`.
    fn cancel(&self, flag: &AtomicBool) {
        {
            let _state = self.lock();
            flag.store(true, Ordering::Release);
        }
        self.notify();
    }
}

/// R-4: held by a `thumbnail_*` caller; dropping it cancels the job.
pub(crate) struct CancelOnDrop {
    lane: Arc<Lane>,
    flag: Arc<AtomicBool>,
}

impl CancelOnDrop {
    pub(crate) fn new(lane: &Arc<Lane>) -> Self {
        Self {
            lane: Arc::clone(lane),
            flag: Arc::default(),
        }
    }

    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.lane.cancel(&self.flag);
    }
}

pub(crate) enum Work {
    Maintenance,
    Agent(AgentJob),
    Paused(TransportJob, u64),
    Playback(TransportJob, u64),
}

/// Why a scheduled render did not produce a frame.
enum Halt {
    Failed(MediaError),
    /// A newer post or shutdown.
    Superseded,
    /// Playback: the frame's time passed (or an agent job's deadline) with
    /// a required layer missing, so the previous image is held (R-3, R-4).
    Held {
        agent: bool,
    },
}

/// A scheduled render's inputs: the frames, their pins (K-1: live until the
/// render is done) and the job's generated-raster reservation.
type Scheduled = (SuppliedFrames, Vec<Pinned>, Option<Hold>);

/// The job's frames by (source, time), and the pins that keep them live.
fn supplied(
    demand: &ReaderDemand,
    results: Vec<Result<Pinned, MediaError>>,
) -> (SuppliedFrames, Vec<Pinned>) {
    let pins = results.iter().flatten().cloned().collect();
    let frames = (demand.required.iter().cloned())
        .zip(results.into_iter().map(|r| r.map(|pin| pin.frame)))
        .collect();
    (frames, pins)
}

/// A source, its required times and its lookahead.
type Times = (VideoSourceKey, Vec<i64>, Vec<i64>);
type PerSource = Vec<Times>;

/// H-5/K-3: per source its required and lookahead times, each source's
/// frame bytes, and the required set's bytes (distinct frames plus G).
fn demand_plan(demand: &ReaderDemand) -> (PerSource, HashMap<VideoSourceKey, usize>, usize) {
    let per_source = (demand.sources.iter())
        .map(|(key, (_, lookahead))| {
            let required = demand.required.iter().filter(|(k, _)| k == key);
            let times = required.map(|(_, t)| *t).collect();
            (key.clone(), times, lookahead.clone())
        })
        .collect();
    let sizes: HashMap<_, _> = (demand.sources.iter())
        .map(|(key, (spec, _))| (key.clone(), spec.frame_bytes))
        .collect();
    let distinct: HashSet<_> = demand.required.iter().collect();
    let set = (distinct.iter())
        .map(|(key, _)| sizes.get(key).copied().unwrap_or(0))
        .fold(demand.generated, usize::saturating_add);
    (per_source, sizes, set)
}

/// Amendment R54 (K-1): per source, an unconverted window frame's
/// reservation max(f, d) (d: a decoded frame as a refill keeps it).
fn kept_sizes(demand: &ReaderDemand) -> HashMap<VideoSourceKey, usize> {
    (demand.sources.iter())
        .map(|(key, (spec, _))| (key.clone(), spec.frame_bytes.max(spec.decoded_bytes)))
        .collect()
}

/// S-3 [S2c]: a paused job's backward windows (`Readers::backward_job`) for
/// each source with one required time: a refill's times join that
/// source's required times. Amendment R62 [S2c]: the set becomes the
/// scheduler's charge of the job over those windows (`sched::job_bytes`;
/// Amendment R63, F7: a frame a reader keeps at max(f, d), playback too),
/// so K-3 fits what admission charges. Returns the windows to hold (none
/// for playback: its frames at f, one a reader keeps at max(f, d)).
fn backward_windows(
    paused: bool,
    readers: &Readers<VideoSourceKey, Pinned>,
    demand: &ReaderDemand,
    (per_source, sizes, set): (&mut [Times], &HashMap<VideoSourceKey, usize>, &mut usize),
) -> crate::sched::Windows<VideoSourceKey> {
    // Amendment R54 (K-1): a window frame is charged max(f, d), for B too.
    let kept = kept_sizes(demand);
    let kept: HashMap<_, _> = (sizes.iter())
        .map(|(key, f)| (key.clone(), kept.get(key).copied().unwrap_or(*f)))
        .collect();
    if !paused {
        // Amendment R63 [S2c] (K-3, F7): a required frame a reader keeps
        // decoded is charged max(f, d) by the post; K-3 counts it so.
        let held = (&HashMap::new(), &kept);
        *set = readers.job_set(per_source, held, sizes, demand.generated);
        return HashMap::new();
    }
    let steps: Vec<(VideoSourceKey, i64, i64)> = (per_source.iter())
        .filter_map(|(key, required, _)| {
            let (&t, rest) = required.split_first()?;
            let floor = demand.in_points.get(key).copied().unwrap_or(t);
            rest.iter()
                .all(|other| *other == t)
                .then(|| (key.clone(), t, floor))
        })
        .collect();
    let job = (*set, demand.generated);
    let windows;
    (windows, *set) = readers.backward_job(&steps, (sizes, &kept), per_source, job);
    windows
}

/// A transport render's `FrameWait` terms (H-2): its lane version, and for
/// playback the agent deadline (lead + 1 frames, R-4).
struct FrameWait {
    version: u64,
    playback: Option<Instant>,
    /// A paused job's stamp: a `play` issued after it supersedes the wait
    /// (Amendment R37).
    paused: Option<FrameStamp>,
    /// When the job was taken (Amendment R49's deadline).
    since: Instant,
}

impl FrameWait {
    /// H-2: a newer post supersedes the wait. Amendment R49: a paused wait
    /// is also superseded by a `play` issued after it (R37), but not by a
    /// newer paused job of its epoch (a drag) while younger than
    /// `RETIRE_DEADLINE`.
    fn superseded(&self, lane: &Lane, state: &LaneState) -> bool {
        let newer = state.version != self.version;
        let Some(stamp) = self.paused else {
            return newer;
        };
        let drag = (state.transport.as_ref()).is_some_and(|job| {
            matches!(job.kind, JobKind::Paused(_)) && job.stamp.epoch == stamp.epoch
        });
        paused_superseded(PausedView {
            newer,
            played: lane.superseded_by_play(stamp),
            drag,
            young: self.since.elapsed() < lane.drag_deadline(),
        })
    }
}

#[cfg(test)]
thread_local! {
    /// E-2 witness: the next reader spawn on this thread fails.
    pub(crate) static FAIL_READER_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct ReaderThread {
    thread: Option<JoinHandle<()>>,
    work: Option<kinewright_core::LegacyMediaWork>,
}
impl ReaderThread {
    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    fn join(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.work.take();
    }
}
impl Drop for ReaderThread {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.work.take();
    }
}

/// H-1: start reader `id`. E-2: a spawn failure is prefixed `decode-reader:`.
fn spawn_reader(
    lane: &Arc<Lane>,
    (id, spec): (u64, SourceSpec),
    stop: &Arc<AtomicBool>,
) -> Result<ReaderThread, MediaError> {
    #[cfg(test)]
    if FAIL_READER_SPAWN.with(std::cell::Cell::take) {
        return Err(MediaError::Backend(
            "decode-reader: spawn failed: injected".to_owned(),
        ));
    }
    let work = spec.reader_work()?;
    let (lane, stop) = (Arc::clone(lane), Arc::clone(stop));
    let spawned = thread::Builder::new().name(format!("kinewright-decode-{id}"));
    spawned
        .spawn(move || read(&lane, id, &spec, &stop))
        .map(|thread| ReaderThread {
            thread: Some(thread),
            work,
        })
        .map_err(|error| MediaError::Backend(format!("decode-reader: spawn failed: {error}")))
}

/// A reader's loop (H-2): every step is decided under the lock; decoding,
/// opening and closing run outside it, and what `deliver` returns is
/// dropped after unlock (H-4).
// One reader's state machine: each arm is one step decided under the lock.
#[allow(clippy::too_many_lines)]
fn read(lane: &Arc<Lane>, id: u64, spec: &SourceSpec, stop: &Arc<AtomicBool>) {
    // Amendment R43: declared first, so it runs last (after `Sched` is
    // released and the decoder closed), on return and on unwind alike.
    let _exit = Exit { lane, id };
    #[cfg(test)]
    crate::s4_d13::START.with_borrow_mut(|slot| slot.clone_from(&lane.d13));
    let mut decoder: Option<VideoDecoder> = None;
    let mut threads = 0;
    let mut state = lane.lock();
    loop {
        let now = lane.now();
        if let Err(error) = spec.check_authority() {
            state.readers.fail_start(id, &error);
            break;
        }
        let shutdown = state.shutdown;
        match state.readers.next(id, now, shutdown) {
            Next::Retire => {
                #[cfg(test)]
                {
                    drop(state);
                    if let Some(d13) = &lane.d13 {
                        d13.boundary(None);
                    }
                }
                break;
            }
            Next::Wait { until } => {
                #[cfg(test)]
                crate::pf1_clock::waits(id);
                state =
                    state.wait_timeout(&lane.work, until.saturating_sub(now).min(AUTHORITY_POLL));
            }
            // H-5: permits before a decoder exists (X-5), outside `Sched`.
            Next::Open { want } => {
                drop(state);
                // A ticket waits: inactive readers shrink or retire (H-5).
                lane.work.notify_all();
                #[cfg(test)]
                lane.notify(); // a test waiting for `PermitWait`
                let granted = lane.acquire(id, want, Some(spec));
                threads = granted.unwrap_or(0);
                state = lane.lock();
                state.readers.granted(id, granted, lane.now());
                lane.work.notify_all();
                #[cfg(test)]
                lane.notify(); // a test waiting for a grant
            }
            Next::Discard { keep, bytes } => {
                state = discard((lane, state), &mut decoder, (id, keep, bytes));
            }
            Next::Close => {
                drop(state);
                #[cfg(test)]
                if let Some(d13) = &lane.d13 {
                    d13.boundary(None);
                }
                drop(decoder.take());
                #[cfg(test)]
                lane.decoder_open(id, false);
                lane.permits_change(|book| book.release(id));
                state = lane.lock();
                state.readers.closed(id);
                #[cfg(test)]
                lane.notify(); // a test waiting for a reopen
            }
            Next::Decode {
                at,
                version,
                bytes,
                from,
                size,
                discard,
            } => {
                // A stop meant for an earlier lookahead decode (K-2) lapses.
                stop.store(false, Ordering::Release);
                let paused = state.paused_plan;
                let backwards = !paused && state.readers.runs_backwards(id, at);
                // Amendment R63 [S2c] (F2): a refill keeps only these times.
                let refill = from.map(|start| (start, state.readers.retaining(id)));
                drop(state);
                let hold = Hold::adopt(lane, bytes);
                #[cfg(test)]
                lane.before_decode(id, at);
                #[cfg(any(test, feature = "test-util"))]
                {
                    let gate = lane.decode_hold.lock().expect("decode gate").clone();
                    if let Some((_, arrived, release)) = gate.filter(|(time, _, _)| *time == at) {
                        let _ = arrived.try_send(());
                        let _ = release.recv();
                    }
                }
                #[cfg(test)]
                if let Some(d13) = &lane.d13 {
                    d13.boundary(Some(at));
                }
                let seeks = decoder.as_ref().map_or(0, VideoDecoder::seek_count);
                #[cfg(test)]
                let before = DecodeRecord::work(decoder.as_ref());
                #[cfg(test)]
                if let Some(decoder) = decoder.as_mut()
                    && (lane.fail_conversion.lock().expect("fail"))
                        .take_if(|t| *t == at)
                        .is_some()
                {
                    decoder.fail_conversion_at(at);
                }
                #[cfg(test)]
                if (lane.stop_at.lock().expect("stop"))
                    .take_if(|t| *t == at)
                    .is_some()
                {
                    stop.store(true, Ordering::Release);
                }
                #[cfg(test)]
                let traced =
                    crate::pf1_clock::decode_start((id, decoder.as_ref()), at, from, paused);
                let result = match &mut decoder {
                    Some(decoder) => {
                        spec.decode(decoder, at, (paused, backwards), (refill, discard))
                    }
                    None => spec.open(threads, stop).and_then(|opened| {
                        #[cfg(test)]
                        lane.decoder_open(id, true);
                        spec.decode(
                            decoder.insert(opened),
                            at,
                            (paused, backwards),
                            (refill, None),
                        )
                    }),
                };
                #[cfg(test)]
                crate::pf1_clock::decode_end((id, decoder.as_ref()), at, traced);
                // S2c-1: P-seek's `drag_seeks`.
                let seeks = decoder.as_ref().map_or(0, |d| d.seek_count() - seeks);
                if seeks > 0 {
                    lane.counters().stats.reader_seeks += seeks;
                }
                #[cfg(test)]
                (lane.decodes.lock().expect("decodes")).push(DecodeRecord::new(
                    (at, version, seeks),
                    before,
                    decoder.as_ref(),
                ));
                // Stopped: the reader retires, or K-2 stopped its lookahead.
                // Amendment R43 (RS-1): any failure once the flag is set is
                // the stop's (an interrupted open, seek or read).
                if result.is_err() && stop.load(Ordering::Acquire)
                    || matches!(result, Err(MediaError::Cancelled))
                {
                    #[cfg(test)]
                    lane.cancelled.fetch_add(1, Ordering::AcqRel);
                    // Amendment R63 [S2c] (K-1, F6): a stopped result is a
                    // failure too: `stopped` takes the kept window as gone.
                    if let Some(decoder) = decoder.as_mut() {
                        decoder.settle_kept(false);
                    }
                    lane.lock().readers.stopped(id, lane.now());
                    drop(hold);
                    #[cfg(test)]
                    lane.notify(); // a test waiting for the stop
                    state = lane.lock();
                    continue;
                }
                // Amendment R54 [S2c]: a refill's window is clipped to what
                // t's own decode kept.
                if from.is_some() && result.is_ok() {
                    let kept_from = decoder.as_ref().and_then(VideoDecoder::kept_from);
                    let kept = decoder
                        .as_ref()
                        .map(VideoDecoder::kept_times)
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    let refill = (at, version);
                    lane.lock()
                        .readers
                        .refilled_exact(id, refill, kept_from, &kept);
                }
                let result = pinned(result, size, hold);
                // Amendment R62 [S2c] (K-1): on any failure the scheduler
                // takes the reader's kept window as gone (every kept time's
                // charge shrinks to f), so its decoder keeps nothing either.
                if let Some(decoder) = decoder.as_mut() {
                    decoder.settle_kept(result.is_ok());
                }
                deliver(lane, id, (at, version), result);
                state = lane.lock();
            }
        }
    }
}

/// Amendment R59 [S2c]: reader `id`'s discard-only job, outside `Sched`:
/// its decoder drops the kept frames outside `keep` ([low, bound], R61),
/// then their charges (`bytes`) are released, waking admission. Returns
/// `Sched` again.
fn discard<'a>(
    (lane, state): (&'a Arc<Lane>, Sched<'a>),
    decoder: &mut Option<VideoDecoder>,
    (id, keep, bytes): (u64, (i64, i64), usize),
) -> Sched<'a> {
    drop(state);
    #[cfg(test)]
    if let Some(d13) = &lane.d13 {
        d13.boundary(None);
    }
    if let Some(decoder) = decoder {
        decoder.discard_kept_outside(keep);
    }
    #[cfg(test)]
    crate::pf1_clock::discarded(id, keep.1);
    #[cfg(not(test))]
    let _ = id;
    drop(Hold::adopt(lane, bytes));
    lane.lock()
}

/// K-1 (review B F1): f (`size`) is exact; a frame of any other size is a
/// failure `deliver` cleans up, never an undercharge. Amendment R54: a
/// converted window frame's hold keeps f of its max(f, d).
fn pinned(
    result: Result<WorkingFrame, MediaError>,
    size: usize,
    mut hold: Hold,
) -> Result<Pinned, MediaError> {
    let reserved = hold.bytes;
    let frame = result.and_then(|frame| match frame.byte_len() {
        len if len == size && reserved >= size => Ok(frame),
        len => Err(MediaError::Backend(format!(
            "decode-reader: a frame of {len} bytes, {size} expected, {reserved} reserved (K-1)"
        ))),
    })?;
    hold.shrink_to(size);
    let hold = Arc::new(hold);
    Ok(Pinned { frame, hold })
}

#[cfg(test)]
impl Lane {
    pub(crate) fn s4_applied(&self) -> Receiver<(i64, u64)> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        *self.plan_posted.lock().expect("applied") = Some(tx);
        rx
    }
    pub(crate) fn s4_absent(&self, at: i64) -> bool {
        let state = self.lock();
        state
            .readers
            .slots
            .iter()
            .all(|s| !state.readers.ring_times(&s.key).contains(&at))
    }
    pub(crate) fn s4_clean(&self) -> bool {
        let state = self.lock();
        let clean = state.agent.is_empty() && state.readers.slots.is_empty();
        drop(state);
        clean && self.permits.lock().expect("permits").in_use() == 0
    }
    /// Freeze before starting readers, so a live-state assertion has no
    /// wall-clock deadline. Retirement tests advance this clock explicitly.
    pub(crate) fn freeze_reader_clock(&self) {
        *self.reader_clock.lock().expect("reader clock") = Some(Duration::ZERO);
    }

    pub(crate) fn advance_reader_clock(&self, by: Duration) {
        *self
            .reader_clock
            .lock()
            .expect("reader clock")
            .as_mut()
            .expect("reader clock frozen") += by;
        self.work.notify_all();
    }

    /// Test support, before reader `id` decodes `at`: the gate, `hold_at`
    /// and `panic_at`.
    fn before_decode(&self, id: u64, at: i64) {
        let gate = self.gate.lock().expect("gate").clone();
        if let Some(gate) = gate {
            self.notify(); // a test waiting for `Decoding`
            let _ = gate.recv();
        }
        let hold_at = self.hold_at.lock().expect("hold").clone();
        if let Some((_, release)) = hold_at.filter(|(time, _)| *time == at) {
            self.notify(); // a test waiting for `Decoding`
            let _ = release.recv();
        }
        let panics = (self.panic_at.lock().expect("panic")).take_if(|time| *time == at);
        if panics.is_some() {
            self.panicked.lock().expect("panicked").push(id);
            panic!("injected: reader {id} panics decoding {at} (Amendment R43)");
        }
    }
}

/// Amendment R43 (re-review R41 blocker 2): a reader's exit, on return and
/// on unwind, after its decoder closed: its permits return (`forget`, once),
/// its slot goes and the preview wakes. A reader that panicked also fails
/// its required times (E-2), so no job, and no retirement, waits on it.
struct Exit<'a> {
    lane: &'a Lane,
    id: u64,
}

impl Drop for Exit<'_> {
    fn drop(&mut self) {
        let (lane, id) = (self.lane, self.id);
        #[cfg(test)]
        lane.decoder_open(id, false);
        lane.permits_change(|book| book.forget(id));
        let mut state = lane.lock();
        if thread::panicking() {
            let error = MediaError::Backend("decode-reader: the reader panicked".to_owned());
            state.readers.fail_start(id, &error);
        } else {
            state.readers.exited(id);
        }
        drop(state);
        lane.notify();
    }
}

/// A reader's result for `at` (H-3), then the wakes: the preview, and the
/// readers if a dropped failure's time is re-demanded or (Amendment R43)
/// another reader walking its plan waits for it. What `deliver` returns
/// drops after unlock (H-4).
fn deliver(lane: &Lane, id: u64, (at, version): (i64, u64), result: Result<Pinned, MediaError>) {
    let now = lane.now();
    let (delivered, awaited) = {
        let mut state = lane.lock();
        let delivered = state.readers.deliver(id, at, version, result, now);
        (delivered, state.readers.awaited(id, at))
    };
    lane.notify();
    if delivered.1.is_some() || awaited {
        lane.work.notify_all();
    }
    drop(delivered);
}

/// How a playback attempt ended (R-4's "attempt").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attempt {
    Published,
    /// The clock passed `at + 1` frame first, or an agent job's deadline
    /// ended the hold.
    Dropped {
        agent: bool,
    },
    /// A newer post or shutdown replaced the job.
    Superseded,
    /// Nothing left to render (end of programme, or a failed render).
    Parked,
    /// A stepped test's hold is undecided; the next attempt resumes it.
    #[cfg(test)]
    Pending,
}

#[allow(
    clippy::large_enum_variant,
    reason = "The bounded display handoff retains its non-cloneable lease inline"
)]
enum Image {
    Cpu(FrameTexture),
    Gpu(crate::DisplayFrame),
}
struct MonitorFrame {
    image: Image,
    #[cfg(feature = "blood-smear")]
    sources: Vec<(VideoSourceKey, i64)>,
}

struct Rendered {
    scene: Scene,
    at: TimeCode,
    stamp: FrameStamp,
    image: Image,
}

#[cfg(feature = "blood-smear")]
pub(crate) struct PreparedOpening {
    scene: Scene,
    version: u64,
    picture: crate::DisplayFrame,
}

/// A rendered playback frame waiting for its due time.
struct Held {
    version: u64,
    frame: Rendered,
    deadline: Instant,
}

/// The preview thread's state; every method runs on that thread (or on a
/// test thread driving it step by step).
pub(crate) struct Preview {
    lane: Arc<Lane>,
    renderer: FrameRenderer,
    lut: Arc<LutLibrary>,
    generation: Option<u64>,
    clock: Arc<SharedClock>,
    frames_tx: Sender<PreviewFrame>,
    frames_drop_rx: Receiver<PreviewFrame>,
    /// R-3 lead: an EWMA of playback render time.
    render_ewma_ms: f64,
    /// The playback job version the cursor below belongs to.
    playback_version: Option<u64>,
    next_at: i64,
    /// A version whose playback job has nothing more to render.
    parked: Option<u64>,
    held: Option<Held>,
    display: Option<crate::display::DisplayPool>,
    paused_slot_wait: Option<u64>,
    /// R-4 fairness: one agent job after each transport attempt.
    agent_turn: bool,
    /// Re-review 2 D4: the newest playback frame (epoch, frame) published;
    /// an agent job never displaces it.
    published: Option<(u64, i64)>,
    /// H-1: this preview's reader threads by id, joined when it goes
    /// (Amendment R47: within `RETIRE_DEADLINE`).
    readers: Vec<(u64, ReaderThread)>,
    /// H-2/K-2: each reader's stop flag (a packet boundary): set for all
    /// when the preview goes, for one to stop its lookahead decode.
    stops: HashMap<u64, Arc<AtomicBool>>,
    /// Amendment R43 (RS-1): retired readers still alive past a
    /// retirement's deadline, which later retirements do not wait for
    /// again. Only live slots stay (pruned at each retirement).
    detached: Vec<u64>,
    /// K-1: the title rasters this path keeps cached (G).
    titles: Option<Hold>,
    /// R38 D3: the cached rasters `titles` charges. A raster cached by
    /// another path (a thumbnail, K-3's synchronous render) is adopted into
    /// it with its charge, or dropped, before anything else runs.
    charged: HashSet<TitleCacheKey>,
    #[cfg(feature = "blood-smear")]
    upcoming_title: Option<(TimeCode, TitleCacheKey)>,
    /// K-1 (review B F1): each source's measured frame size.
    sizes: FrameSizes,
    #[cfg(test)]
    pub(crate) faults: Arc<crate::engine::Faults>,
}

impl Drop for Preview {
    /// Terminal cleanup joins every reader before releasing the native renderer.
    /// Interactive retirement keeps its separate admission deadline.
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(hook) = self.faults.on_preview_drop.lock().unwrap().take() {
            hook();
        }
        self.held = None;
        let frames = {
            let mut state = self.lane.lock();
            state.readers.retire_all();
            // Under `Sched`, so no reader resets its flag after (K-2).
            for stop in self.stops.values() {
                stop.store(true, Ordering::Release);
            }
            #[cfg(test)]
            crate::decode::interrupt_seam::poke();
            state.readers.clear_rings()
        };
        self.lane.work.notify_all();
        drop(frames);
        self.titles = None;
        for (_, reader) in self.readers.drain(..) {
            reader.join();
        }
    }
}

impl Preview {
    pub(crate) fn new(
        lane: Arc<Lane>,
        renderer: FrameRenderer,
        clock: Arc<SharedClock>,
        frames: (Sender<PreviewFrame>, Receiver<PreviewFrame>),
    ) -> Self {
        let weak = Arc::downgrade(&lane);
        renderer.set_wake(Arc::new(move || {
            if let Some(lane) = weak.upgrade() {
                lane.ready.notify_all();
            }
        }));
        Self {
            lane,
            renderer,
            lut: Arc::new(LutLibrary::default()),
            generation: None,
            clock,
            frames_tx: frames.0,
            frames_drop_rx: frames.1,
            render_ewma_ms: 0.0,
            playback_version: None,
            next_at: 0,
            parked: None,
            held: None,
            display: None,
            paused_slot_wait: None,
            agent_turn: false,
            published: None,
            readers: Vec::new(),
            stops: HashMap::new(),
            detached: Vec::new(),
            titles: None,
            charged: HashSet::new(),
            #[cfg(feature = "blood-smear")]
            upcoming_title: None,
            sizes: FrameSizes::default(),
            #[cfg(test)]
            faults: Arc::default(),
        }
    }

    /// Forget a previous model run's playback cursor (tests reuse one
    /// renderer).
    #[cfg(test)]
    pub(crate) fn reset_cursor(&mut self) {
        (self.playback_version, self.parked, self.held) = (None, None, None);
        (self.next_at, self.agent_turn) = (0, false);
        self.published = None;
    }

    pub(crate) fn run(mut self) {
        while let Some(work) = self.next_work(true) {
            self.execute(work);
        }
    }

    /// R-4 fair selection: one agent job after each transport attempt,
    /// back to back while no transport job is runnable.
    pub(crate) fn execute(&mut self, work: Work) {
        match work {
            Work::Maintenance => {
                self.readers.retain(|(_, reader)| !reader.is_finished());
                self.renderer.maintain();
            }
            Work::Agent(job) => {
                let playing = self.playback_running();
                if playing {
                    self.lane.counters().agent_started(self.published);
                }
                self.run_agent(job, false);
                if playing {
                    self.lane.counters().agent_finished();
                }
                self.agent_turn = false;
            }
            Work::Paused(job, version) => {
                self.run_paused(&job, version);
                self.agent_turn = true;
            }
            Work::Playback(job, version) => {
                self.run_playback(&job, version);
                self.agent_turn = true;
            }
        }
    }

    /// A runnable playback job: an agent job run now displaces its due
    /// frames. Re-review B D3 / 2 D4: the worker charges `dropped_agent`
    /// with the due frames it registers in that playback's epoch while the
    /// job runs, past the newest published frame, until a paint settles
    /// them (`Counters::agent_started`); a seek's jump, and frames before
    /// an explicit `play` cleared the counters, are not.
    fn playback_running(&self) -> bool {
        let state = self.lane.lock();
        let runnable = self.parked != Some(state.version);
        runnable
            && (state.transport.as_ref())
                .is_some_and(|job| matches!(job.kind, JobKind::Playback { .. }))
    }

    fn runnable_transport(&self, state: &LaneState, upload_ready: bool) -> Option<JobKind> {
        if !upload_ready {
            return None;
        }
        let kind = state.transport.as_ref()?.kind;
        let runnable = match kind {
            JobKind::Paused(_) => {
                self.paused_slot_wait != Some(state.version)
                    || self
                        .display
                        .as_ref()
                        .is_none_or(crate::display::DisplayPool::slot_available)
            }
            JobKind::Playback { .. } => self.parked != Some(state.version),
        };
        runnable.then_some(kind)
    }

    /// The next piece of work, waiting for one if `wait`; `None` once the
    /// lane shuts down (or, without `wait`, when there is none).
    pub(crate) fn next_work(&mut self, wait: bool) -> Option<Work> {
        let mut discarded = Vec::new();
        let mut superseded_jobs = Vec::new();
        let mut state = self.lane.lock();
        let work = loop {
            if state.shutdown {
                break None;
            }
            if self
                .display
                .as_ref()
                .is_some_and(crate::display::DisplayPool::terminal)
            {
                drop(state);
                drop(self.display.take());
                state = self.lane.lock();
                continue;
            }
            #[cfg(feature = "blood-smear")]
            if let Some(pool) = &mut self.display
                && let Some(opening) = &pool.opening
                && (state.display.is_some()
                    || self.parked == Some(state.version)
                    || (state.transport.is_none() && state.version != opening.version))
            {
                drop(state);
                pool.opening = None;
                state = self.lane.lock();
                continue;
            }
            while let Some(job) = state.agent.pop_front() {
                if !job.cancel.load(Ordering::Acquire) {
                    state.agent.push_front(job);
                    break;
                }
                discarded.push(job);
            }
            // Amendment R37: a paused job a `play` superseded is dropped
            // untaken (after unlock); the worker posts the playback.
            let superseded = (state.transport.as_ref()).is_some_and(|job| {
                matches!(job.kind, JobKind::Paused(_)) && self.lane.superseded_by_play(job.stamp)
            });
            if superseded {
                superseded_jobs.extend(state.transport.take());
            }
            let upload_ready = self.renderer.upload_available();
            let runnable = self.runnable_transport(&state, upload_ready);
            let agent = state.agent.iter().position(|job| {
                !job.cancel.load(Ordering::Acquire)
                    && (upload_ready || !matches!(job.work, AgentWork::Thumbnail { .. }))
            });
            if let Some(agent) = agent.filter(|_| self.agent_turn || runnable.is_none()) {
                break state.agent.remove(agent).map(Work::Agent);
            }
            match runnable {
                Some(JobKind::Paused(_)) => {
                    self.paused_slot_wait = None;
                    let version = state.version;
                    break state.transport.take().map(|job| Work::Paused(job, version));
                }
                Some(JobKind::Playback { .. }) => {
                    let version = state.version;
                    break state
                        .transport
                        .clone()
                        .map(|job| Work::Playback(job, version));
                }
                // H-1/H-7: nothing queued, so the synchronous renderer's
                // decoders close (after unlock) before the preview parks.
                None if self.renderer.has_sources() => {
                    drop(state);
                    self.renderer.release_sources();
                    state = self.lane.lock();
                    self.lane.ready.notify_all();
                }
                None if !wait => break None,
                None => {
                    let deadline = self.renderer.maintenance_deadline();
                    if !self.readers.is_empty() {
                        let due;
                        (state, due) =
                            Self::prune_readers((&self.lane, &mut self.readers), state, deadline);
                        if due {
                            break Some(Work::Maintenance);
                        }
                        continue;
                    }
                    if let Some(deadline) = deadline {
                        state = state.wait_timeout(
                            &self.lane.ready,
                            deadline.saturating_duration_since(Instant::now()),
                        );
                        break Some(Work::Maintenance);
                    }
                    state = state.wait(&self.lane.ready);
                }
            }
        };
        drop(state);
        // H-4: cancelled jobs' reply senders drop after unlock, unanswered.
        drop((discarded, superseded_jobs));
        work
    }

    /// A revoked reader exits by itself; drop its lease once it has. Returns
    /// whether the renderer's maintenance deadline has passed.
    fn prune_readers<'a>(
        (lane, readers): (&Lane, &mut Vec<(u64, ReaderThread)>),
        state: Sched<'a>,
        deadline: Option<Instant>,
    ) -> (Sched<'a>, bool) {
        let poll = deadline.map_or(AUTHORITY_POLL, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .min(AUTHORITY_POLL)
        });
        let state = state.wait_timeout(&lane.ready, poll);
        readers.retain(|(_, reader)| !reader.is_finished());
        (
            state,
            deadline.is_some_and(|deadline| deadline <= Instant::now()),
        )
    }

    fn bind(&mut self, generation: Option<u64>, lut: &Arc<LutLibrary>) {
        if generation.is_some() && generation != self.generation {
            self.renderer.clear();
            self.titles = None;
            self.charged.clear();
            self.generation = generation;
        }
        if !Arc::ptr_eq(&self.lut, lut) {
            self.lut = Arc::clone(lut);
            self.renderer.set_lut_library(Arc::clone(lut));
        }
    }

    /// Render one monitor frame; `Ok(None)` when a test fault withholds it.
    #[allow(clippy::too_many_lines)]
    fn render_transport(
        &mut self,
        scene: &Scene,
        at: TimeCode,
        wait: &FrameWait,
        keep: Option<&[(VideoSourceKey, i64)]>,
    ) -> Result<Option<MonitorFrame>, Halt> {
        self.renderer.set_inputs(scene.inputs.clone());
        self.renderer.set_legacy_media(scene.legacy_media.clone());
        if scene.inputs.is_none() && !scene.document.media_pool.is_empty() {
            scene
                .legacy_media
                .as_ref()
                .ok_or(Halt::Failed(MediaError::MediaAdmissionRequired))?
                .check()
                .map_err(Halt::Failed)?;
        }
        let document = &*scene.document;
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        #[cfg(test)]
        if self.faults.fail_render.swap(false, Ordering::AcqRel) {
            let error = MediaError::Backend("injected render failure".to_owned());
            return Err(Halt::Failed(error));
        } else if self.faults.fake_render.load(Ordering::Acquire) {
            // The I8 oracle's witness of which document rendered it.
            let duration = u32::try_from(document.duration.0).unwrap_or(u32::MAX);
            let rgba = Arc::new(duration.to_le_bytes().to_vec());
            let (width, height) = (1, 1);
            return Ok(Some(MonitorFrame {
                image: Image::Cpu(FrameTexture {
                    width,
                    height,
                    rgba,
                }),
                #[cfg(feature = "blood-smear")]
                sources: Vec::new(),
            }));
        }
        let configuration = if keep.is_none() {
            self.lane.lock().display.take()
        } else {
            None
        };
        if let Some((config, shared)) = configuration {
            self.display =
                crate::display::DisplayPool::new(self.renderer.display_gpu(), &config, shared)
                    .map_err(|error| eprintln!("{error}"))
                    .ok();
        }
        let horizon = if wait.playback.is_some() {
            PREFETCH_FRAMES
        } else {
            0
        };
        if self.generation != Some(scene.generation) {
            self.forget_sources(document, scale, wait, scene.inputs.is_some())?;
        }
        let demand = crate::render::reader_demand_with_inputs(
            document,
            at,
            resolution,
            scale,
            horizon,
            &mut self.sizes,
            scene.inputs.as_deref(),
            scene.legacy_media.as_ref(),
        );
        let demand = demand.map_err(Halt::Failed)?;
        // Bound first: a new generation's cleared titles are not resident
        // when admission counts them (review B S2).
        self.bind(Some(scene.generation), &scene.lut);
        // Amendment R55 (Rec): a paused job whose frames are all resident.
        #[cfg(test)]
        let posted = {
            let state = self.lane.lock();
            let resident = state.readers.resolve(&demand.required).is_some();
            if wait.playback.is_none() {
                if resident {
                    crate::pf1_clock::add(crate::pf1_clock::PRECONVERTED, 1);
                }
                // Amendment R56 (trace): the job's first required time.
                let first = demand.required.first().map_or(-1, |(_, t)| *t);
                crate::pf1_clock::trace(crate::pf1_clock::Event::Post, first);
            }
            Instant::now()
        };
        let frames = self.schedule(&demand, at, wait, keep)?;
        #[cfg(test)]
        let ready = Instant::now();
        #[cfg(test)]
        if wait.playback.is_none() {
            crate::pf1_clock::trace(crate::pf1_clock::Event::Ready, at.0);
        }
        // R38 D2: an agent job run while the wait was suspended binds its
        // own document's LUT library; composite with this scene's.
        self.bind(Some(scene.generation), &scene.lut);
        self.renderer.maintain();
        if !self.renderer.upload_available() {
            return Err(Halt::Held { agent: false });
        }
        let mut display = self.display.take().filter(|pool| !pool.terminal());
        // The direct display shader encodes a linear Rec.709 surface.
        let sdr = document.color_context.management.working_reference.space
            == kinewright_core::WorkingSpace::Sdr709
            && document.color_context.monitoring
                == kinewright_core::ColorContext::sdr_rec709().monitoring;
        let id = if let Some(pool) = display.as_mut().filter(|_| sdr) {
            let timeout = Duration::from_secs_f64(2.0 * frame_ms(document.fps) / 1000.0);
            let cancelled = || {
                let state = self.lane.lock();
                state.shutdown || state.version != wait.version
            };
            if let Some(id) = pool.acquire(resolution, timeout, cancelled) {
                Some(id)
            } else if pool.terminal() {
                None
            } else {
                self.lane.counters().stats.slot_starved += 1;
                self.display = display;
                return Err(if cancelled() {
                    Halt::Superseded
                } else {
                    Halt::Held { agent: false }
                });
            }
        } else {
            None
        };
        #[cfg(feature = "blood-smear")]
        {
            self.upcoming_title = demand
                .upcoming_title
                .filter(|_| id.is_some() && frames.is_some() && wait.playback.is_some());
        }
        let frame = if let Some((frames, pins, generated)) = frames {
            let frame = if let (Some(pool), Some(id)) = (&mut display, id) {
                self.renderer
                    .render_display(
                        document,
                        at,
                        resolution,
                        (scale, Some(&frames), DecodeStrategy::Seek),
                        #[cfg(feature = "blood-smear")]
                        self.upcoming_title.as_ref().map(|(_, key)| key),
                        pool.slot(id),
                    )
                    .map(|()| Image::Gpu(pool.candidate(id, at, wait.paused.unwrap_or_default())))
            } else {
                self.renderer
                    .render_scheduled(document, at, resolution, scale, &frames)
                    .map(Image::Cpu)
            };
            // Amendment R55 (Rec): a paused job's wait for its frames, and its render.
            #[cfg(test)]
            if wait.playback.is_none() {
                crate::pf1_clock::job(ready - posted, ready.elapsed());
                crate::pf1_clock::trace(crate::pf1_clock::Event::Rendered, at.0);
            }
            drop((frames, pins));
            // K-1: the job's generated bytes join the titles kept,
            // then shrink to the rasters still cached. Each cached
            // raster is one of the job's: charged before, or admitted
            // now (R38 D3).
            let titles = self
                .titles
                .get_or_insert_with(|| Hold::adopt(&self.lane, 0));
            if let Some(mut generated) = generated {
                titles.bytes += std::mem::take(&mut generated.bytes);
            }
            let cached = self.renderer.title_entries();
            debug_assert!(
                cached.iter().map(|(_, bytes)| bytes).sum::<usize>() <= titles.bytes,
                "K-1: a cached raster is uncharged"
            );
            self.charged = cached.into_iter().map(|(key, _)| key).collect();
            titles.shrink_to(self.renderer.title_bytes());
            frame
        } else {
            // More sources than readers: today's synchronous render (K-3).
            let strategy = if wait.playback.is_some() {
                DecodeStrategy::Sequential
            } else {
                DecodeStrategy::Seek
            };
            let frame = if let (Some(pool), Some(id)) = (&mut display, id) {
                self.renderer
                    .render_display(
                        document,
                        at,
                        resolution,
                        (scale, None, strategy),
                        #[cfg(feature = "blood-smear")]
                        None,
                        pool.slot(id),
                    )
                    .map(|()| Image::Gpu(pool.candidate(id, at, wait.paused.unwrap_or_default())))
            } else {
                self.renderer
                    .render_live(document, at, resolution, scale, strategy)
                    .map(Image::Cpu)
            };
            self.settle_titles();
            frame
        };
        if let Some(pool) = &display {
            pool.collect_timing();
        }
        if frame.is_err()
            && let (Some(pool), Some(id)) = (&mut display, id)
        {
            pool.abandon(id);
        }
        if display.is_some() {
            self.display = display;
        }
        let frame = frame.map_err(Halt::Failed)?;
        #[cfg(test)]
        if !self.faults.publish_after_render() {
            return Ok(None);
        }
        Ok(Some(MonitorFrame {
            image: frame,
            #[cfg(feature = "blood-smear")]
            sources: demand.required,
        }))
    }

    #[cfg(test)]
    fn render_monitor(
        &mut self,
        scene: &Scene,
        at: TimeCode,
        wait: &FrameWait,
    ) -> Result<Option<FrameTexture>, Halt> {
        self.render_transport(scene, at, wait, None).map(|image| {
            image.map(|frame| match frame.image {
                Image::Cpu(frame) => frame,
                Image::Gpu(_) => panic!("CPU witness opted into display"),
            })
        })
    }

    /// Amendment R41 (Windows CI run 36528931046; U-1): a new document
    /// forgets the sources it no longer has. Their sizes and travel go, and
    /// their readers retire and are waited for here, on the preview thread
    /// (never the UI's), so each has closed its decoder, and released its
    /// file, before this document's first frame is published. The
    /// synchronous renderer's decoders close in `bind` (a new generation).
    /// Amendment R43 (RS-1): the wait is bounded (`RETIRE_DEADLINE`); a
    /// newer post or shutdown ends it (`Superseded`, the generation left
    /// unbound, so the next render forgets again).
    fn forget_sources(
        &mut self,
        document: &Document,
        scale: RenderScale,
        wait: &FrameWait,
        sealed: bool,
    ) -> Result<(), Halt> {
        let keep = if sealed {
            std::collections::HashSet::new()
        } else {
            document_source_keys(document, scale, None, self.renderer.legacy_grant())
        };
        self.sizes.retain(|key| keep.contains(key));
        let (retired, posted) = {
            let mut state = self.lane.lock();
            let forgot = state.readers.forget(|key| keep.contains(key));
            // Under `Sched`, so no reader resets its flag after (K-2).
            self.stop(&forgot.0);
            forgot
        };
        self.close(&retired, posted, Some(wait))
    }

    /// Amendment R41: after unlock, wake the `retired` readers, cancel
    /// their tickets and drop what they held (`posted`), then wait until
    /// each has closed its decoder and exited. A retired reader leaves at
    /// its next check or packet boundary (its stop flag is set), or, inside
    /// libavformat's IO, at the next read of its file (Amendment R43, RS-1: the
    /// interrupt callback reads the same flag).
    ///
    /// Amendment R43 (RS-1): the wait ends at `RETIRE_DEADLINE`, at
    /// shutdown, or when `wait`'s job is superseded (`Superseded`). Past the
    /// deadline the readers still alive are detached (no later retirement
    /// waits for them), `retire_overruns` counts the wait, and the frame
    /// renders. Amendment R47: a detached reader may still be decoding or
    /// converting, so it keeps its slot, its permits and its bytes until its
    /// own `Exit` (H-5's P stays exact); a job those detain renders by K-3
    /// (`schedule`). It closes its file when its IO returns; on Windows the
    /// file stays locked until then.
    fn close(
        &mut self,
        retired: &[u64],
        posted: Posted<VideoSourceKey, Pinned>,
        wait: Option<&FrameWait>,
    ) -> Result<(), Halt> {
        let spawn = self.posted(posted);
        debug_assert!(spawn.is_empty(), "a retirement starts no reader");
        let deadline = Instant::now() + RETIRE_DEADLINE;
        let lane = Arc::clone(&self.lane);
        let mut state = lane.lock();
        let live =
            |state: &LaneState, id: &u64| state.readers.slots.iter().any(|slot| slot.id == *id);
        self.detached.retain(|id| live(&state, id));
        let detached = &self.detached;
        let waited = |id: &&u64| !detached.contains(id);
        let retired: Vec<u64> = retired.iter().filter(waited).copied().collect();
        loop {
            if !retired.iter().any(|id| live(&state, id)) {
                return Ok(());
            }
            let superseded = wait.is_some_and(|wait| wait.superseded(&lane, &state));
            if state.shutdown || superseded {
                return Err(Halt::Superseded);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let alive = retired.into_iter().filter(|id| live(&state, id));
                self.detached.extend(alive);
                drop(state);
                lane.counters().stats.retire_overruns += 1;
                return Ok(());
            }
            state = state.wait_timeout(&lane.ready, left);
        }
    }

    /// H-2/H-3: post the job's plan, start the readers it needs, admit its
    /// required set (K-2), then `FrameWait` until every required frame has
    /// a result or a current failure. `None`: K-3's synchronous fallback.
    #[allow(clippy::too_many_lines)]
    fn schedule(
        &mut self,
        demand: &ReaderDemand,
        at: TimeCode,
        wait: &FrameWait,
        keep: Option<&[(VideoSourceKey, i64)]>,
    ) -> Result<Option<Scheduled>, Halt> {
        let (mut per_source, sizes, mut set) = demand_plan(demand);
        let lane = Arc::clone(&self.lane);
        let now = lane.now();
        let mut state = lane.lock();
        let played = || {
            wait.paused
                .is_some_and(|stamp| lane.superseded_by_play(stamp))
        };
        if state.shutdown || wait.superseded(&lane, &state) {
            return Err(Halt::Superseded);
        }
        if let Some(still) = keep {
            if !state.agent.is_empty()
                || state.display.is_some()
                || !state
                    .readers
                    .resolve(still)
                    .is_some_and(|frames| frames.iter().all(Result::is_ok))
            {
                return Err(Halt::Superseded);
            }
            for (source, time) in still {
                let Some((_, required, _)) = per_source.iter_mut().find(|(key, ..)| key == source)
                else {
                    return Err(Halt::Superseded);
                };
                required.push(*time);
            }
        }
        let paused = wait.playback.is_none();
        let job = (per_source.as_mut_slice(), &sizes, &mut set);
        let windows = backward_windows(paused && keep.is_none(), &state.readers, demand, job);
        let planned = match self.plan(&state, &per_source, set, &demand.paired_sources) {
            Ok(planned) => planned,
            Err(_) if keep.is_some() => return Err(Halt::Held { agent: false }),
            Err(reason) => {
                let posted = state.fall_back(reason, now);
                drop(state);
                return Ok(self.fell_back(posted, demand, reason));
            }
        };
        let (plan, detached) = ((sizes, demand.generated), &self.detached);
        // The set is admitted under the post's lock, before a reader starts.
        state.paused_plan = paused;
        state.readers.hold(windows, kept_sizes(demand));
        let stopping = |id| {
            self.stops
                .get(&id)
                .is_some_and(|stop| stop.load(Ordering::Acquire))
        };
        let mut posted = Some(
            state
                .readers
                .post_planned(planned, plan, detached, now, stopping),
        );
        // Review B S2: only the rasters not resident are reserved.
        let mut generated = Some(demand.generated_uncharged(&self.charged));
        let mut granted = None;
        loop {
            drop(state);
            self.renderer.maintain();
            state = lane.lock();
            if generated.is_some() || state.readers.unreserved() {
                let unlocked;
                (state, unlocked) = self.admit((&lane, state), &mut generated, &mut granted);
                if unlocked {
                    self.owe_generated(demand, &mut generated, granted.as_ref());
                    continue; // a release while unlocked woke no one
                }
            }
            if let Some(posted) = posted.take() {
                drop(state);
                self.started(posted, demand);
                #[cfg(test)]
                {
                    let planned = lane.plan_posted.lock().expect("plan posted").take();
                    if let Some(planned) = planned {
                        let _ = planned.send((at.0, wait.version));
                    }
                }
                state = lane.lock();
                continue;
            }
            // K-2: nothing renders before its whole set is reserved.
            let resolved =
                (state.readers.resolve(&demand.required)).filter(|_| generated.is_none());
            let upload_ready = self.renderer.upload_available();
            let agent = |job: &AgentJob| {
                !job.cancel.load(Ordering::Acquire)
                    && (upload_ready || !matches!(job.work, AgentWork::Thumbnail { .. }))
            };
            let view = WaitView {
                shutdown: state.shutdown,
                superseded: wait.superseded(&lane, &state),
                resolved: resolved.is_some(),
                playback: wait.playback.is_some(),
                agent_waiting: state.agent.iter().any(agent),
                expired: self.clock.position().0 > at.0,
                agent_due: wait.playback.is_some_and(|due| Instant::now() >= due),
            };
            if keep.is_some() && view.agent_waiting {
                drop(state);
                return Err(Halt::Held { agent: true });
            }
            match wait_step(view) {
                // H-4: `granted` drops after unlock.
                WaitStep::Shutdown | WaitStep::Superseded => {
                    let withdrawn =
                        (!state.shutdown && played()).then(|| self.withdraw(&mut state));
                    drop(state);
                    if let Some(posted) = withdrawn {
                        self.started(posted, demand);
                    }
                    return Err(Halt::Superseded);
                }
                WaitStep::Held { agent } => {
                    drop(state);
                    return Err(Halt::Held { agent });
                }
                WaitStep::Ready => {
                    self.drain_counts(state);
                    let (frames, pins) = supplied(demand, resolved.unwrap_or_default());
                    return Ok(Some((frames, pins, granted)));
                }
                WaitStep::Suspend => {
                    // R-4: a paused wait runs the agent job, demands posted.
                    let position = state.agent.iter().position(agent);
                    let job = position.and_then(|index| state.agent.remove(index));
                    drop(state);
                    if let Some(job) = job {
                        self.run_agent(job, true);
                        self.owe_generated(demand, &mut generated, granted.as_ref());
                    }
                    state = lane.lock();
                }
                WaitStep::Wait if state.readers.waiting() => {
                    let assigned = state.readers.assign(self.lane.now());
                    if assigned.spawn.is_empty() && assigned.cancel.is_empty() && !assigned.retired
                    {
                        state = self.wait_ready(state, wait);
                    } else {
                        drop(state);
                        self.started(assigned, demand);
                        state = lane.lock();
                    }
                }
                WaitStep::Wait => state = self.wait_ready(state, wait),
            }
        }
    }

    /// K-2 / R38 / R41: the plans' refusal, merge, fold and rewind counts, taken
    /// under `Sched`, join the engine's stats after unlock.
    fn drain_counts(&self, mut state: Sched<'_>) {
        let starved = std::mem::take(&mut state.readers.starved);
        let merged = std::mem::take(&mut state.readers.regions_merged);
        let folded = std::mem::take(&mut state.readers.regions_folded);
        let rewinds = std::mem::take(&mut state.readers.merged_rewinds);
        drop(state);
        let mut counters = self.lane.counters();
        counters.stats.lookahead_starved += starved;
        counters.stats.regions_merged += merged;
        counters.stats.regions_folded += folded;
        counters.stats.merged_rewinds += rewinds;
    }

    /// Amendment R37: a paused wait a `play` superseded withdraws its
    /// demand (an empty plan, like K-3's) and stops its decodes, so no reader
    /// seeks to the stale frame. What the plan removed drops after unlock.
    fn withdraw(&self, state: &mut LaneState) -> Posted<VideoSourceKey, Pinned> {
        let posted = (state.readers).post(Vec::new(), (HashMap::new(), 0), self.lane.now());
        self.stop(&state.readers.decoding());
        posted
    }

    /// K-2: admit the job's set (its G once). Draining stops the lookahead
    /// decodes, then drops the evicted frames and title rasters (K-5) after
    /// unlock; `true` if it unlocked.
    fn admit<'a>(
        &mut self,
        (lane, mut state): (&'a Lane, Sched<'a>),
        generated: &mut Option<usize>,
        granted: &mut Option<Hold>,
    ) -> (Sched<'a>, bool) {
        let admission = state.readers.admit(generated.unwrap_or(0));
        // Amendment R59: admission waits, timed.
        #[cfg(test)]
        crate::pf1_clock::admission(matches!(admission, Admission::Wait { .. }));
        match admission {
            Admission::Ready { generated: bytes } => {
                if generated.take().is_some() {
                    match granted {
                        Some(hold) => hold.bytes += bytes,
                        None => *granted = Some(Hold::adopt(&self.lane, bytes)),
                    }
                }
                self.lane.work.notify_all();
                (state, false)
            }
            Admission::Wait { evicted, stop } => {
                self.stop(&stop);
                if evicted.is_empty() && self.titles.is_none() {
                    return (state, false); // wait under this same lock
                }
                drop(state);
                drop(evicted);
                self.renderer.clear_titles();
                self.titles = None;
                self.charged.clear();
                (lane.lock(), true)
            }
        }
    }

    /// R38 D3: after a path that caches generated rasters outside admission
    /// (a thumbnail, K-3's synchronous render), every uncharged raster is
    /// adopted — its bytes charged to `titles` under `Sched`, if they fit in
    /// C beside everything live — or dropped. Charges whose raster the
    /// renderer evicted are released. Afterwards `titles` charges exactly
    /// the rasters cached.
    fn settle_titles(&mut self) {
        let cached = self.renderer.title_entries();
        let present: HashSet<&TitleCacheKey> = cached.iter().map(|(key, _)| key).collect();
        self.charged.retain(|key| present.contains(key));
        let (mut adopted, mut dropped) = (0usize, HashSet::new());
        let mut state = self.lane.lock();
        for (key, bytes) in &cached {
            if self.charged.contains(key) {
                continue;
            }
            if state.readers.adopt(*bytes) {
                adopted += bytes;
                self.charged.insert(key.clone());
            } else {
                dropped.insert(key.clone());
            }
        }
        drop(state);
        // H-4: the dropped rasters and any released charge go after unlock.
        self.renderer.drop_titles(&dropped);
        let charged = (cached.iter())
            .filter(|(key, _)| self.charged.contains(key))
            .map(|(_, bytes)| bytes)
            .sum::<usize>();
        let titles = self
            .titles
            .get_or_insert_with(|| Hold::adopt(&self.lane, 0));
        titles.bytes += adopted;
        titles.shrink_to(charged);
    }

    /// Review B S2: resident rasters that went while unlocked (a drain, a
    /// cache clear) are owed again: G beyond what is admitted is reserved.
    fn owe_generated(
        &self,
        demand: &ReaderDemand,
        generated: &mut Option<usize>,
        granted: Option<&Hold>,
    ) {
        let need = demand.generated_uncharged(&self.charged);
        let admitted = granted.map_or(0, |hold| hold.bytes);
        if need > admitted {
            *generated = Some(need - admitted);
        }
    }

    /// K-5: ask the named readers to stop at their next packet boundary.
    fn stop(&self, readers: &[u64]) {
        for id in readers {
            if let Some(flag) = self.stops.get(id) {
                flag.store(true, Ordering::Release);
            }
        }
        #[cfg(test)]
        crate::decode::interrupt_seam::poke();
    }

    /// The job's regions (H-1/H-5), or K-3's reason (`LaneState::fall_back`):
    /// more sources than readers, a required set over C, or (Amendment R47)
    /// a set that detached readers detain. They can only exit, freeing,
    /// while the job waits, so deciding once, before the post, holds.
    fn plan(
        &mut self,
        state: &LaneState,
        per_source: &[(VideoSourceKey, Vec<i64>, Vec<i64>)],
        set: usize,
        paired_sources: &[VideoSourceKey],
    ) -> Result<Planned<VideoSourceKey>, usize> {
        let slots = &state.readers.slots;
        (self.detached).retain(|id| slots.iter().any(|slot| slot.id == *id));
        match plan_playback(per_source, state.readers.limit(), paired_sources) {
            None => Err(0),
            Some(_) if !state.readers.fits(set) => Err(1),
            Some(planned) if state.readers.detained(&self.detached, &planned, set) => Err(2),
            Some(planned) => Ok(planned),
        }
    }

    /// K-3, after unlock: count the frame (by `reason`) and drop what the
    /// empty plan removed; the synchronous renderer takes it.
    fn fell_back(
        &mut self,
        posted: Posted<VideoSourceKey, Pinned>,
        demand: &ReaderDemand,
        reason: usize,
    ) -> Option<Scheduled> {
        let mut counters = self.lane.counters();
        counters.stats.sync_fallback_frames += 1;
        counters.stats.detained_fallback_frames += u64::from(reason == 2);
        drop(counters);
        self.started(posted, demand);
        None
    }

    /// Amendment R49: a paused wait a drag's newer job leaves running
    /// wakes at its deadline.
    fn wait_ready<'a>(&self, state: Sched<'a>, wait: &FrameWait) -> Sched<'a> {
        let ready = &self.lane.ready;
        if wait.playback.is_some() {
            state.wait_timeout(ready, HOLD_POLL)
        } else if state.version != wait.version {
            let deadline = wait.since + self.lane.drag_deadline();
            state.wait_timeout(ready, deadline.saturating_duration_since(Instant::now()))
        } else if let Some(deadline) = self.renderer.maintenance_deadline() {
            state.wait_timeout(ready, deadline.saturating_duration_since(Instant::now()))
        } else {
            state.wait(ready)
        }
    }

    /// After a post or an assignment, outside the lock: wake the readers
    /// (plans changed, obsolete ones retire), cancel obsolete tickets
    /// (H-5), drop what the plan removed (H-4) and start new readers.
    fn started(&mut self, posted: Posted<VideoSourceKey, Pinned>, demand: &ReaderDemand) {
        let spawn = self.posted(posted);
        self.spawn(spawn, demand);
    }

    /// `started` without a demand to start readers for: the readers the
    /// post would start (none for an empty plan).
    fn posted(&self, posted: Posted<VideoSourceKey, Pinned>) -> Vec<(u64, VideoSourceKey)> {
        let Posted {
            spawn,
            cancel,
            dropped,
            ..
        } = posted;
        self.lane.work.notify_all();
        if !cancel.is_empty() {
            self.lane
                .permits_change(|book| cancel.iter().for_each(|id| book.cancel(*id)));
        }
        drop(dropped);
        spawn
    }

    /// Start readers outside the lock; one that cannot start fails its
    /// required frames in the current plan (E-2).
    fn spawn(&mut self, spawn: Vec<(u64, VideoSourceKey)>, demand: &ReaderDemand) {
        self.readers.retain(|(_, reader)| !reader.is_finished());
        let live: Vec<u64> = self
            .lane
            .lock()
            .readers
            .slots
            .iter()
            .map(|slot| slot.id)
            .collect();
        self.stops.retain(|id, _| live.contains(id));
        for (id, key) in spawn {
            let spec = demand.sources.get(&key).map(|(spec, _)| spec.clone());
            let stop = Arc::<AtomicBool>::default();
            // Amendment R43: known to `Permits` before its thread runs.
            self.lane.book().join(id);
            let started = spec
                .ok_or_else(|| MediaError::Backend("decode-reader: no source".to_owned()))
                .and_then(|spec| spawn_reader(&self.lane, (id, spec), &stop));
            match started {
                Ok(reader) => {
                    self.readers.push((id, reader));
                    self.stops.insert(id, stop);
                }
                Err(error) => {
                    self.lane.permits_change(|book| book.forget(id));
                    self.lane.lock().readers.fail_start(id, &error);
                    self.lane.notify();
                }
            }
        }
    }

    fn publish(&self, frame: Rendered) {
        if let Some(inputs) = &frame.scene.inputs
            && let Err(error) = inputs.check_read_authority()
        {
            self.fail(frame.stamp, error);
            return;
        }
        let _access = match crate::locator::enter_retained(frame.scene.legacy_media.as_ref()) {
            Ok(access) => access,
            Err(error) => {
                self.fail(frame.stamp, error);
                return;
            }
        };
        match frame.image {
            Image::Cpu(texture) => send_latest(
                &self.frames_tx,
                &self.frames_drop_rx,
                PreviewFrame {
                    at: frame.at,
                    stamp: frame.stamp,
                    texture,
                },
            ),
            Image::Gpu(mut image) => {
                image.stamp = frame.stamp;
                self.display
                    .as_ref()
                    .expect("display owns the lease")
                    .publish(image);
            }
        }
        let wakeup = self.lane.lock().wakeup.clone();
        if let Some(wakeup) = wakeup {
            wakeup();
        }
    }

    fn fail(&self, stamp: FrameStamp, error: MediaError) {
        self.lane.lock().failures.push((stamp, error));
    }

    /// S-1: one exact render of the paused target, stamped with its job.
    pub(crate) fn run_paused(&mut self, job: &TransportJob, version: u64) {
        let JobKind::Paused(at) = job.kind else {
            return;
        };
        #[cfg(feature = "blood-smear")]
        if let Some(pool) = &mut self.display {
            pool.opening = None;
        }
        let wait = FrameWait {
            version,
            playback: None,
            paused: Some(job.stamp),
            since: Instant::now(),
        };
        match self.render_transport(&job.scene, at, &wait, None) {
            Ok(Some(frame)) => {
                #[cfg(feature = "blood-smear")]
                let prepare = at == TimeCode::ZERO && matches!(frame.image, Image::Gpu(_));
                self.publish(Rendered {
                    scene: job.scene.clone(),
                    at,
                    stamp: job.stamp,
                    image: frame.image,
                });
                #[cfg(feature = "blood-smear")]
                if prepare {
                    self.prepare_opening(job, version, &frame.sources);
                }
            }
            Err(Halt::Superseded) => self.lane.counters().stats.paused_abandoned += 1,
            Err(Halt::Held { .. }) => {
                let mut state = self.lane.lock();
                if !state.shutdown && state.version == version && state.transport.is_none() {
                    state.transport = Some(job.clone());
                    self.paused_slot_wait = Some(version);
                }
            }
            Ok(None) => {}
            Err(Halt::Failed(error)) => self.fail(job.stamp, error),
        }
    }

    #[cfg(feature = "blood-smear")]
    fn prepare_opening(
        &mut self,
        job: &TransportJob,
        version: u64,
        still: &[(VideoSourceKey, i64)],
    ) {
        if job.scene.document.duration.0 <= 1
            || job.scene.legacy_media.is_none()
            || job.scene.inputs.is_some()
            || self.lane.superseded_by_play(job.stamp)
            || !self.renderer.upload_available()
            || !self
                .display
                .as_ref()
                .is_some_and(|pool| !pool.terminal() && pool.slot_available())
        {
            return;
        }
        {
            let state = self.lane.lock();
            if state.shutdown
                || state.version != version
                || !state.agent.is_empty()
                || state.display.is_some()
            {
                return;
            }
        }
        let wait = FrameWait {
            version,
            playback: None,
            paused: None,
            since: Instant::now(),
        };
        if let Ok(Some(MonitorFrame {
            image: Image::Gpu(mut picture),
            ..
        })) = self.render_transport(&job.scene, TimeCode(1), &wait, Some(still))
            && let Some(pool) = &mut self.display
        {
            {
                let state = self.lane.lock();
                if state.shutdown
                    || state.display.is_some()
                    || state.version > version.saturating_add(1)
                {
                    return;
                }
            }
            picture.stamp = job.stamp;
            pool.opening = Some(PreparedOpening {
                scene: job.scene.clone(),
                version,
                picture,
            });
        }
    }

    #[cfg(feature = "blood-smear")]
    fn take_opening(&mut self, job: &TransportJob, version: u64, at: TimeCode) -> Option<Image> {
        let pool = self.display.as_mut()?;
        let opening = pool.opening.as_ref()?;
        let display_pending = self.lane.lock().display.is_some();
        if job.preroll.is_none()
            || opening.version.checked_add(1) != Some(version)
            || opening.picture.stamp.seq.checked_add(1) != Some(job.stamp.seq)
            || opening.picture.stamp.epoch.checked_add(1) != Some(job.stamp.epoch)
            || opening.scene.generation != job.scene.generation
            || !Arc::ptr_eq(&opening.scene.document, &job.scene.document)
            || !Arc::ptr_eq(&opening.scene.lut, &job.scene.lut)
            || opening.scene.legacy_media != job.scene.legacy_media
            || job.scene.inputs.is_some()
            || pool.terminal()
            || display_pending
            || (at == TimeCode::ZERO && !pool.slot_available())
            || !matches!(at.0, 0 | 1)
        {
            pool.opening = None;
            return None;
        }
        if at == TimeCode::ZERO {
            return None;
        }
        pool.opening
            .take()
            .map(|opening| Image::Gpu(opening.picture))
    }

    #[cfg(feature = "blood-smear")]
    fn prepare_title(&mut self, job: &TransportJob, version: u64, at: TimeCode) {
        let Some((cue, key)) = self.upcoming_title.take() else {
            return;
        };
        if at.0 < 2
            || cue.0 <= at.0 + 1
            || self.render_ewma_ms >= frame_ms(job.scene.document.fps) * 0.75
            || self.clock.position() != at
        {
            return;
        }
        let bytes = if self.charged.contains(&key) {
            0
        } else {
            crate::render::working_bytes(key.1)
        };
        {
            let mut state = self.lane.lock();
            if state.shutdown
                || state.version != version
                || !state.agent.is_empty()
                || state.display.is_some()
                || !state.readers.adopt(bytes)
            {
                return;
            }
        }
        let mut reserved = Hold::adopt(&self.lane, bytes);
        if self.renderer.prepare_title(&key) && bytes != 0 {
            self.charged.insert(key);
            self.titles
                .get_or_insert_with(|| Hold::adopt(&self.lane, 0))
                .bytes += std::mem::take(&mut reserved.bytes);
        }
    }

    /// R-3: one playback attempt. Render at clock + lead, hold until the
    /// clock reaches it (never early), drop it once the clock passes it.
    pub(crate) fn run_playback(&mut self, job: &TransportJob, version: u64) -> Attempt {
        let JobKind::Playback { from } = job.kind else {
            return Attempt::Parked;
        };
        let held = match self.held.take() {
            Some(held) if held.version == version => held,
            _ => match self.render_playback(job, version, from) {
                Ok(held) => held,
                Err(attempt) => return attempt,
            },
        };
        let attempt = self.hold(&held);
        match attempt {
            Attempt::Published => {
                let at = held.frame.at;
                self.published = Some((held.frame.stamp.epoch, at.0));
                self.publish(held.frame);
                #[cfg(feature = "blood-smear")]
                self.prepare_title(job, version, at);
            }
            #[cfg(test)]
            Attempt::Pending => self.held = Some(held),
            _ => {}
        }
        attempt
    }

    fn render_playback(
        &mut self,
        job: &TransportJob,
        version: u64,
        from: TimeCode,
    ) -> Result<Held, Attempt> {
        let document = Arc::clone(&job.scene.document);
        let first = self.playback_version != Some(version);
        if first {
            self.playback_version = Some(version);
            self.next_at = from.0;
        }
        let frame_ms = frame_ms(document.fps);
        let lead = lead_frames(self.render_ewma_ms, frame_ms);
        // Amendment R37: the first target is `from` (the clock's frame if it
        // already passed it), not clock + lead.
        let clock = self.clock.position().0;
        let target = (clock + if first { 0 } else { lead }).max(self.next_at);
        #[cfg(feature = "blood-smear")]
        let target = if job.preroll.is_some() && self.next_at == 1 && clock <= 1 {
            1
        } else {
            target
        };
        if target >= document.duration.0 {
            self.parked = Some(version);
            return Err(Attempt::Parked);
        }
        let started = Instant::now();
        let at = TimeCode(target);
        let frames = u32::try_from(lead + 1).unwrap_or(3);
        let wait = Duration::from_secs_f64(frame_ms * f64::from(frames) / 1e3);
        let terms = FrameWait {
            version,
            playback: Some(started + wait),
            paused: None,
            since: started,
        };
        #[cfg(feature = "blood-smear")]
        let prepared = self.take_opening(job, version, at);
        #[cfg(not(feature = "blood-smear"))]
        let prepared: Option<Image> = None;
        let reused = prepared.is_some();
        let rendered = match prepared {
            Some(image) => Ok(Some(image)),
            None => self
                .render_transport(&job.scene, at, &terms, None)
                .map(|frame| frame.map(|frame| frame.image)),
        };
        #[cfg(feature = "blood-smear")]
        if let Some(done) = &job.preroll
            && (target == 1 || matches!(rendered, Err(Halt::Failed(_) | Halt::Superseded)))
        {
            let _ = done.try_send(());
        }
        let took = started.elapsed().as_secs_f64() * 1_000.0;
        if !reused {
            self.render_ewma_ms = if self.render_ewma_ms == 0.0 {
                took
            } else {
                0.8f64.mul_add(self.render_ewma_ms, 0.2 * took)
            };
        }
        self.next_at = target + 1;
        let texture = match rendered {
            Ok(Some(texture)) => texture,
            Ok(None) => return Err(Attempt::Dropped { agent: false }),
            Err(Halt::Superseded) => return Err(Attempt::Superseded),
            Err(Halt::Held { agent }) => return Err(Attempt::Dropped { agent }),
            Err(Halt::Failed(error)) => {
                #[cfg(feature = "blood-smear")]
                if let Some(pool) = &mut self.display {
                    pool.opening = None;
                }
                self.fail(job.stamp, error);
                self.parked = Some(version);
                return Err(Attempt::Parked);
            }
        };
        let frame = Rendered {
            scene: job.scene.clone(),
            at,
            stamp: job.stamp,
            image: texture,
        };
        let deadline = Instant::now() + wait;
        Ok(Held {
            version,
            frame,
            deadline,
        })
    }

    /// The playback `FrameWait`: publish once `position() ≥ at`; drop once it
    /// passes `at`, or at the deadline when an agent job waits (R-4).
    fn hold(&self, held: &Held) -> Attempt {
        #[cfg(test)]
        if let Some(holding) = (self.faults.on_hold.lock().ok()).and_then(|mut hold| hold.take()) {
            let _ = holding.send(());
        }
        let target = held.frame.at.0;
        let mut state = self.lane.lock();
        loop {
            if state.shutdown || state.version != held.version {
                return Attempt::Superseded;
            }
            let position = self.clock.position().0;
            if position > target {
                return Attempt::Dropped { agent: false };
            }
            if position == target {
                return Attempt::Published;
            }
            if !state.agent.is_empty() && Instant::now() >= held.deadline {
                return Attempt::Dropped { agent: true };
            }
            #[cfg(test)]
            if self.faults.step_hold.load(Ordering::Acquire) {
                return Attempt::Pending;
            }
            state = state.wait_timeout(&self.lane.ready, HOLD_POLL);
        }
    }

    /// R-4: an agent job renders synchronously with `Seek`, outside every
    /// lock; its reply is sent exactly once, unless it was cancelled.
    /// `active`: a paused `FrameWait` suspended for it (review A F1).
    pub(crate) fn run_agent(&mut self, job: AgentJob, active: bool) {
        let AgentJob { work, cancel } = job;
        #[cfg(test)]
        if let Some(hook) = self.faults.on_agent.lock().expect("fault state").take() {
            hook();
        }
        match work {
            AgentWork::Thumbnail {
                inputs,
                legacy_media,
                document,
                lut,
                at,
                max_width,
                reply,
            } => {
                // A paused wait suspended for this job resumes under its own
                // authority: its demand's source keys carry that authority.
                let resumed = self.renderer.authority();
                self.renderer.set_inputs(inputs);
                self.renderer.set_legacy_media(legacy_media);
                self.bind(None, &lut);
                let scale = RenderScale::Proxy { max_width };
                let resolution = scale.output_resolution(document.resolution);
                let result = self
                    .renderer
                    .render_thumbnail(&document, at, resolution, scale)
                    .map(|frame| RgbaImage {
                        width: frame.width,
                        height: frame.height,
                        pixels: Arc::try_unwrap(frame.rgba)
                            .unwrap_or_else(|shared| (*shared).clone()),
                    });
                self.settle_titles();
                self.renderer.restore_authority(resumed);
                #[cfg(test)]
                let result = if self.faults.fail_render.swap(false, Ordering::AcqRel) {
                    Err(MediaError::Backend(
                        "preview-thread: injected agent render failure".to_owned(),
                    ))
                } else {
                    result
                };
                self.reply(&cancel, &reply, result);
            }
            AgentWork::CacheStats { clear, reply } => {
                let (rings, cleared) = {
                    let mut state = self.lane.lock();
                    let rings = state.readers.ring_bytes();
                    let now = self.lane.now();
                    let cleared = clear.then(|| state.readers.clear_cache(active, now));
                    if let Some((retired, _)) = &cleared {
                        // Under `Sched`, so no reader resets its flag (K-2).
                        self.stop(retired);
                        // Amendment R41 (U-1): only the plan's sizes stay.
                        self.sizes.retain(|key| state.readers.planned(key));
                    }
                    (rings, cleared)
                };
                if let Some((retired, posted)) = cleared {
                    // Only shutdown and the deadline end this wait (RS-1).
                    let _ = self.close(&retired, posted, None);
                }
                let mut stats = if clear {
                    #[cfg(feature = "blood-smear")]
                    if let Some(pool) = &mut self.display {
                        pool.opening = None;
                    }
                    self.titles = None;
                    self.charged.clear();
                    self.renderer.clear()
                } else {
                    self.renderer.cache_stats()
                };
                let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
                stats.file_count = stats.file_count.saturating_add(count(rings.0));
                stats.bytes = stats.bytes.saturating_add(count(rings.1));
                self.reply(&cancel, &reply, Ok(stats));
            }
            #[cfg(any(test, feature = "test-util"))]
            AgentWork::Hold { started, release } => {
                let _ = started.send(());
                let _ = release.recv();
            }
        }
    }

    /// H-6 (4): a job still running at shutdown answers "media worker
    /// stopped"; a cancelled one answers nothing.
    fn reply<T>(
        &self,
        cancel: &AtomicBool,
        reply: &Sender<Result<T, MediaError>>,
        result: Result<T, MediaError>,
    ) {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let stopped = self.lane.lock().shutdown;
        let _ = reply.send(if stopped {
            Err(worker_stopped())
        } else {
            result
        });
    }
}

/// One frame's duration in milliseconds.
pub(crate) fn frame_ms(fps: Rational) -> f64 {
    let fps = f64::from(fps.numerator()) / f64::from(fps.denominator().max(1));
    if fps > 0.0 {
        1_000.0 / fps
    } else {
        1_000.0 / 30.0
    }
}

/// R-3: the lead in frames, `ceil(EWMA / frame)`, at least one, at most two.
#[allow(clippy::cast_possible_truncation)]
fn lead_frames(render_ewma_ms: f64, frame_ms: f64) -> i64 {
    ((render_ewma_ms / frame_ms).ceil() as i64).clamp(1, 2)
}

#[cfg(test)]
pub(crate) mod tests {
    use crossbeam_channel::bounded;
    use kinewright_core::Analysis;

    use super::*;
    use crate::render::reader_demand;
    use crate::{
        cc1_fixtures::fallback_gpu, compositor::live_table_frames, engine::FfmpegMediaEngine,
        perf_fixtures::title_card, test_support::TempDirectory,
    };

    mod backwards;

    include!("s3b_maintenance_tests.rs");
    include!("s3b_d14_preview_test.rs");

    /// A preview driven step by step on the test thread (no `run` loop).
    #[test]
    fn s3b_u2_title_eviction_releases_the_cpu_hold_while_gpu_residency_remains() {
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        let document = Arc::new(title_card((64, 64), 4));
        preview.lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode::ZERO),
            stamp(1, 1),
        )));
        let work = preview.next_work(false).expect("paused work");
        preview.execute(work);
        frames
            .recv_timeout(Duration::from_secs(5))
            .expect("actual GPU render published");
        let gpu = preview.renderer.display_gpu();
        let (entries, bytes, weak) = preview.renderer.s3b_residents();
        assert_eq!((entries, bytes), (1, 64 * 64 * 8));
        assert!(weak[0].upgrade().is_some());
        assert_eq!(
            preview.lane.lock().readers.live().0,
            64 * 64 * 8,
            "real title Hold"
        );
        let gpu_bytes = gpu.ledger().live_bytes();
        preview.renderer.clear_titles();
        preview.settle_titles();
        assert_eq!(
            preview.lane.lock().readers.live().0,
            0,
            "real CPU charge returned"
        );
        assert!(
            weak[0].upgrade().is_none(),
            "GPU lookup metadata does not retain CPU pixels"
        );
        assert_eq!(
            preview.renderer.s3b_residents().1,
            bytes,
            "GPU texture still resident"
        );
        assert_eq!(
            gpu.ledger().live_bytes(),
            gpu_bytes,
            "original GPU charge remains exactly"
        );
        drop(preview);
        assert_eq!(gpu.ledger().live_bytes(), 0);
    }

    pub(crate) fn test_preview(clock: Arc<SharedClock>) -> (Preview, Receiver<PreviewFrame>) {
        test_preview_on(Arc::default(), clock)
    }

    pub(crate) fn test_preview_on(
        lane: Arc<Lane>,
        clock: Arc<SharedClock>,
    ) -> (Preview, Receiver<PreviewFrame>) {
        let (frames_tx, frames_rx) = bounded(2);
        let renderer = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        let preview = Preview::new(lane, renderer, clock, (frames_tx, frames_rx.clone()));
        (preview, frames_rx)
    }

    pub(crate) fn job(document: &Arc<Document>, kind: JobKind, stamp: FrameStamp) -> TransportJob {
        let lut = Arc::default();
        let scene = Scene {
            inputs: None,
            legacy_media: Some(crate::locator::fixture_grant()),
            document: Arc::clone(document),
            lut,
            generation: 1,
        };
        TransportJob {
            kind,
            stamp,
            scene,
            #[cfg(feature = "blood-smear")]
            preroll: None,
        }
    }

    type StatsReply = Receiver<Result<CacheStats, MediaError>>;

    fn stats_job() -> (AgentJob, StatsReply, Arc<AtomicBool>) {
        let (reply, response) = bounded(1);
        let cancel = Arc::<AtomicBool>::default();
        let work = AgentWork::CacheStats {
            clear: false,
            reply,
        };
        let job = AgentJob {
            work,
            cancel: Arc::clone(&cancel),
        };
        (job, response, cancel)
    }

    /// A `clear_preview_cache` job (review A F1/S2).
    fn clear_job() -> (AgentJob, StatsReply) {
        let (reply, response) = bounded(1);
        let work = AgentWork::CacheStats { clear: true, reply };
        let cancel = Arc::default();
        (AgentJob { work, cancel }, response)
    }

    /// Exactly one reply was sent and the sender is gone.
    fn one_reply<T>(response: &Receiver<Result<T, MediaError>>) -> Result<T, MediaError> {
        let reply = response.try_recv().expect("one reply");
        assert!(response.try_recv().is_err(), "a second reply");
        reply
    }

    #[test]
    fn s4_agent_failure_is_reply_only() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, frames) = test_preview(Arc::clone(&clock));
        let document = Arc::new(title_card((64, 64), 30));
        clock.set_fps(document.fps);
        preview.lane.post(Some(job(
            &document,
            JobKind::Playback {
                from: TimeCode::ZERO,
            },
            stamp(1, 1),
        )));
        let (reply, response) = bounded(1);
        preview.faults.fail_render.store(true, Ordering::Release);
        preview.run_agent(
            AgentJob {
                work: AgentWork::Thumbnail {
                    inputs: None,
                    legacy_media: kinewright_core::MediaSourceOrigin::new_project().legacy_media(),
                    document,
                    lut: Arc::default(),
                    at: TimeCode::ZERO,
                    max_width: 64,
                    reply,
                },
                cancel: Arc::default(),
            },
            false,
        );
        let error = one_reply(&response).expect_err("one failed agent reply");
        assert!(
            matches!(error, MediaError::Backend(message) if message.starts_with("preview-thread: "))
        );
        assert!(
            preview.lane.lock().failures.is_empty(),
            "no transport failure event"
        );
        let playback = preview.next_work(false).expect("playback continues");
        assert!(matches!(playback, Work::Playback(_, _)));
        preview.execute(playback);
        assert_eq!(
            frames.try_recv().expect("real GPU playback frame").at,
            TimeCode::ZERO
        );
    }

    fn agent_flag(work: Option<Work>) -> Arc<AtomicBool> {
        match work {
            Some(Work::Agent(job)) => job.cancel,
            _ => panic!("expected an agent job"),
        }
    }

    const fn stamp(epoch: u64, seq: u64) -> FrameStamp {
        FrameStamp { epoch, seq }
    }

    /// PF1 G-1/K-6 (review A F1): only the live preview monitor encodes
    /// through the table; agent thumbnails (`thumbnail_at`,
    /// `thumbnail_for_document`, the agent's frame tools) and
    /// `monitor_proof_for_document` keep the f32 encode.
    #[test]
    fn only_the_live_monitor_encodes_through_the_table() {
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        let document = Arc::new(title_card((64, 64), 3));
        let before = live_table_frames();
        for at in [0, 1] {
            preview.run_paused(
                &job(&document, JobKind::Paused(TimeCode(at)), stamp(1, 1)),
                0,
            );
        }
        assert_eq!(frames.try_iter().count(), 2);
        assert_eq!(live_table_frames(), before + 2, "two paused renders");
        let (reply, response) = bounded(1);
        preview.run_agent(
            AgentJob {
                work: AgentWork::Thumbnail {
                    inputs: None,
                    legacy_media: kinewright_core::MediaSourceOrigin::new_project().legacy_media(),
                    document: Arc::clone(&document),
                    lut: Arc::default(),
                    at: TimeCode(1),
                    max_width: 64,
                    reply,
                },
                cancel: Arc::default(),
            },
            false,
        );
        let thumbnail = one_reply(&response).expect("a thumbnail");
        assert_eq!((thumbnail.width, thumbnail.height), (64, 64));
        let temp = TempDirectory::new("pf1-g1-routing");
        let gpu = fallback_gpu().context();
        let engine = FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, temp.root().into())
            .unwrap()
            .into_legacy_fixture();
        let proof = engine.monitor_proof_for_document(document, TimeCode(1));
        assert_eq!(proof.expect("a proof").image.width, 64);
        assert_eq!(live_table_frames(), before + 2, "thumbnail and proof: f32");
    }

    /// S-1/L-6: the paused slot keeps only the newest stamp; one render is in
    /// flight at a time, and the final target is the one rendered.
    #[test]
    fn the_paused_slot_keeps_the_newest_target_and_renders_the_last() {
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        preview.faults.fake_render.store(true, Ordering::Release);
        let lane = Arc::clone(&preview.lane);
        let document = Arc::new(title_card((64, 64), 30));
        for (seq, at) in (1..=5).zip([3, 6, 9, 12, 15]) {
            let at = JobKind::Paused(TimeCode(at));
            lane.post(Some(job(&document, at, stamp(1, seq))));
        }
        let in_flight = preview.next_work(false).expect("the newest job");
        assert!(lane.lock().transport.is_none(), "taken, not copied");
        // A drag posts behind the render in flight; it waits in the slot.
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(20)),
            stamp(1, 6),
        )));
        preview.execute(in_flight);
        let work = preview.next_work(false).expect("the drag's last target");
        preview.execute(work);
        assert!(preview.next_work(false).is_none(), "nothing else renders");
        let shown: Vec<_> = frames.try_iter().map(|f| (f.at.0, f.stamp.seq)).collect();
        assert_eq!(shown, [(15, 5), (20, 6)]);
    }

    /// Amendment R37 (start-up): a paused job issued before a `play` is
    /// superseded by it: dropped untaken, or, once taken, it posts no plan
    /// and publishes nothing; one the `play` did not precede still renders.
    #[test]
    fn a_play_supersedes_the_paused_job_issued_before_it() {
        let (document, _workload) = cut_document();
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        let lane = Arc::clone(&preview.lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(9)),
            stamp(1, 1),
        )));
        lane.issue_play(2);
        assert!(preview.next_work(false).is_none(), "dropped untaken");
        assert!(lane.lock().transport.is_none());
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(9)),
            stamp(2, 3),
        )));
        let taken = preview
            .next_work(false)
            .expect("the play's own resting frame");
        lane.issue_play(3);
        preview.execute(taken);
        assert!(
            frames.try_recv().is_err(),
            "a superseded job publishes nothing"
        );
        let state = lane.lock();
        assert_eq!(state.readers.version(), 0, "and posts no plan");
        assert!(state.readers.slots.is_empty(), "no reader started");
        drop(state);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(9)),
            stamp(3, 4),
        )));
        let work = preview.next_work(false).expect("issued with the play");
        preview.execute(work);
        assert_eq!(frames.try_recv().expect("rendered").at, TimeCode(9));
    }

    /// Amendment R37 (start-up): a `play` issued while a paused job waits
    /// for its readers withdraws that demand and stops the decodes, so no
    /// reader decodes the stale frame.
    #[test]
    fn a_play_withdraws_a_waiting_paused_demand() {
        let (document, _workload) = cut_document();
        let lane = Arc::new(Lane::default());
        let (gate, frames, thread) = gated_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        // Frame 0: source 0 at 0 and 14 (two regions), source 1 at 7.
        wait_until(&lane, |state| state.readers.decoding().len() == 3);
        lane.issue_play(2);
        // The withdrawal notifies only the readers: poll for it.
        let deadline = Instant::now() + Duration::from_secs(60);
        let withdrawn = |state: &LaneState| {
            let slots = &state.readers.slots;
            slots.iter().all(|slot| slot.plan.required.is_empty())
        };
        while !withdrawn(&lane.lock()) {
            assert!(
                Instant::now() < deadline,
                "the play never withdrew the demand"
            );
            thread::yield_now();
        }
        drop(gate);
        wait_until(&lane, |state| state.readers.decoding().is_empty());
        assert_eq!(
            lane.cancelled.load(Ordering::Acquire),
            3,
            "every decode stopped"
        );
        let state = lane.lock();
        assert_eq!(state.readers.ring_bytes(), (0, 0), "no stale frame decoded");
        drop(state);
        assert!(frames.try_recv().is_err(), "nothing published");
        lane.shut_down();
        join_within(thread);
    }

    #[cfg(feature = "blood-smear")]
    fn opening_preview(clock: &Arc<SharedClock>) -> (Preview, crate::DisplaySession) {
        let (preview, _frames) = test_preview(Arc::clone(clock));
        let config = crate::display::tests::config();
        let (session, shared) = crate::display::DisplayPool::session(&config);
        preview.lane.lock().display = Some((config, shared));
        (preview, session)
    }

    #[cfg(feature = "blood-smear")]
    #[test]
    fn playback_prepares_the_next_caption_and_a_seek_renders_edited_text() {
        use crate::compositor::s3b_tests::uploaded_bytes;

        let clock = Arc::new(SharedClock::new());
        let (mut preview, session) = opening_preview(&clock);
        let mut cut = title_card((320, 180), 30);
        let clip = &mut cut.tracks[0].clips[0];
        clip.timeline_start = TimeCode(16);
        clip.source_range.end = TimeCode(14);
        let mut document = Arc::new(cut);
        clock.set_fps(document.fps);
        let gpu = preview.renderer.display_gpu();
        let seek = |preview: &mut Preview, document: &Arc<Document>, seq| {
            let paused = job(document, JobKind::Paused(TimeCode(16)), stamp(seq, seq));
            preview.lane.post(Some(paused));
            let work = preview.next_work(false).unwrap();
            preview.execute(work);
            crate::display::tests::pixels(&gpu, &session.reserve().unwrap())
        };
        let expected = seek(&mut preview, &document, 1);
        preview.renderer.clear();
        preview.settle_titles();
        let play = job(
            &document,
            JobKind::Playback {
                from: TimeCode::ZERO,
            },
            stamp(2, 2),
        );
        preview.lane.post(Some(play));
        let Some(Work::Playback(play, version)) = preview.next_work(false) else {
            panic!()
        };
        assert!(preview.lane.lock().readers.adopt(FRAME_CACHE_BYTE_BUDGET));
        let mut pressure = Hold::adopt(&preview.lane, FRAME_CACHE_BYTE_BUDGET);
        preview.faults.step_hold.store(true, Ordering::Release);
        for i in 0..=16 {
            preview.render_ewma_ms = 1.0;
            let ((), bytes) = uploaded_bytes(|| {
                if i != 0 {
                    assert_eq!(preview.run_playback(&play, version), Attempt::Pending);
                    clock.set_frame(TimeCode(i));
                }
                assert_eq!(preview.run_playback(&play, version), Attempt::Published);
            });
            let picture = session.reserve().unwrap();
            assert_eq!(picture.at, TimeCode(i));
            if i == 5 {
                assert_eq!(preview.renderer.title_bytes(), 0);
                pressure.shrink_to(0);
            }
            if i == 15 {
                assert_eq!(preview.lane.lock().readers.live().0, 320 * 180 * 8);
                let (textures, resident, _) = preview.renderer.s3b_residents();
                assert_eq!((textures, resident), (1, 320 * 180 * 8));
            }
            if i == 16 {
                assert_eq!(crate::display::tests::pixels(&gpu, &picture), expected);
                assert_eq!(bytes, 0, "the cue must not upload its title");
            }
        }
        let clip = &mut Arc::make_mut(&mut document).tracks[0].clips[0];
        let kinewright_core::ClipContent::Title(title) = &mut clip.content else {
            panic!()
        };
        title.text = "Revised".into();
        assert_ne!(seek(&mut preview, &document, 3), expected);
    }

    #[cfg(feature = "blood-smear")]
    #[test]
    fn clearing_or_stopping_preview_releases_the_prepared_picture() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, session) = opening_preview(&clock);
        let document = Arc::new(title_card((64, 64), 10));
        clock.set_fps(document.fps);
        let prepare = |preview: &mut Preview, seq| {
            let paused = job(&document, JobKind::Paused(TimeCode::ZERO), stamp(1, seq));
            preview.lane.post(Some(paused));
            let work = preview.next_work(false).unwrap();
            preview.execute(work);
            drop(session.reserve().unwrap());
            assert!(preview.display.as_ref().unwrap().opening.is_some());
        };

        prepare(&mut preview, 1);
        let (clear, reply) = clear_job();
        preview.execute(Work::Agent(clear));
        one_reply(&reply).unwrap();
        assert!(preview.display.as_ref().unwrap().opening.is_none());

        prepare(&mut preview, 2);
        preview.lane.post(None);
        assert!(preview.next_work(false).is_none());
        assert!(preview.display.as_ref().unwrap().opening.is_none());

        prepare(&mut preview, 3);
        drop(session);
        assert!(preview.next_work(false).is_none());
        assert!(preview.display.is_none());
    }

    #[cfg(feature = "blood-smear")]
    #[test]
    fn changing_the_look_between_playback_frames_invalidates_the_paused_picture() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, session) = opening_preview(&clock);
        let document = Arc::new(title_card((64, 64), 10));
        clock.set_fps(document.fps);
        let mut job = job(&document, JobKind::Paused(TimeCode::ZERO), stamp(1, 2));
        preview.lane.post(Some(job.clone()));
        let work = preview.next_work(false).unwrap();
        preview.execute(work);
        drop(session.reserve().unwrap());
        assert_eq!(session.timings().len(), 2);

        job.kind = JobKind::Playback {
            from: TimeCode::ZERO,
        };
        job.stamp = stamp(2, 3);
        let (ready, _signal) = bounded(1);
        job.preroll = Some(ready);
        let generation = job.scene.generation;
        preview.lane.post(Some(job));
        let work = preview.next_work(false).unwrap();
        preview.execute(work);
        assert_eq!(session.reserve().unwrap().at, TimeCode::ZERO);
        preview.lane.rebind(generation, &Arc::default());
        clock.set_frame(TimeCode(1));
        let work = preview.next_work(false).unwrap();
        preview.execute(work);
        assert_eq!(session.reserve().unwrap().at, TimeCode(1));
        assert_eq!(
            session.timings().len(),
            2,
            "rendered again with the new LUT"
        );
    }

    #[cfg(feature = "blood-smear")]
    #[test]
    fn paused_zero_prepares_only_the_next_plays_first_moving_picture() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, session) = opening_preview(&clock);
        preview.faults.step_hold.store(true, Ordering::Release);
        let source = crate::perf_fixtures::cuts((160, 90), 30, 2, 2, 15);
        let document = Arc::new(source.0.clone());
        clock.set_fps(document.fps);
        let paused = job(&document, JobKind::Paused(TimeCode::ZERO), stamp(1, 2));
        preview.lane.post(Some(paused.clone()));
        let work = preview.next_work(false).unwrap();
        preview.execute(work);
        let still = session.reserve().unwrap();
        assert_eq!((still.at, still.stamp), (TimeCode::ZERO, paused.stamp));
        assert_eq!(session.timings().len(), 2, "both opening pictures rendered");
        assert!(session.reserve().is_none());

        let seeks = preview.lane.counters().stats.reader_seeks;
        let mut play = paused;
        play.kind = JobKind::Playback {
            from: TimeCode::ZERO,
        };
        play.stamp = stamp(2, 3);
        let (ready, signal) = bounded(1);
        play.preroll = Some(ready);
        preview.lane.post(Some(play));
        let Some(Work::Playback(play, version)) = preview.next_work(false) else {
            panic!()
        };
        assert_eq!(preview.run_playback(&play, version), Attempt::Published);
        assert_eq!(
            preview.lane.counters().stats.reader_seeks,
            seeks,
            "Play reused the paused sources"
        );
        let zero = session.reserve().unwrap();
        assert_eq!((zero.at, zero.stamp), (TimeCode::ZERO, play.stamp));
        assert_eq!(session.timings().len(), 1);
        let render_cost = preview.render_ewma_ms;
        assert_eq!(preview.run_playback(&play, version), Attempt::Pending);
        assert_eq!(preview.render_ewma_ms.to_bits(), render_cost.to_bits());
        assert_eq!(signal.try_recv(), Ok(()));
        assert!(session.timings().is_empty());
        assert!(session.reserve().is_none());
        clock.set_frame(TimeCode(1));
        assert_eq!(preview.run_playback(&play, version), Attempt::Published);
        session.defer(zero);
        let first = session.reserve().unwrap();
        assert_eq!((first.at, first.stamp), (TimeCode(1), play.stamp));
        assert_ne!(first.allocation_id, still.allocation_id);
    }

    #[cfg(feature = "blood-smear")]
    #[test]
    fn preroll_prepares_picture_one_but_waits_for_its_clock() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, frames) = test_preview(Arc::clone(&clock));
        preview.faults.fake_render.store(true, Ordering::Release);
        preview.faults.step_hold.store(true, Ordering::Release);
        let document = Arc::new(title_card((64, 64), 10));
        clock.set_fps(document.fps);
        let mut playback = job(
            &document,
            JobKind::Playback {
                from: TimeCode::ZERO,
            },
            stamp(2, 1),
        );
        let (ready, receiver) = bounded(1);
        playback.preroll = Some(ready);
        preview.lane.post(Some(playback));
        let Some(Work::Playback(playback, version)) = preview.next_work(false) else {
            panic!()
        };

        assert_eq!(preview.run_playback(&playback, version), Attempt::Published);
        assert_eq!(frames.try_recv().unwrap().at, TimeCode::ZERO);
        assert!(receiver.is_empty());
        preview.render_ewma_ms = 60.0;
        assert_eq!(preview.run_playback(&playback, version), Attempt::Pending);
        assert_eq!(receiver.try_recv(), Ok(()));
        assert!(frames.is_empty());
        clock.set_frame(TimeCode(1));
        assert_eq!(preview.run_playback(&playback, version), Attempt::Published);
        assert_eq!(frames.try_recv().unwrap().at, TimeCode(1));
        assert!(receiver.is_empty());

        clock.set_frame(TimeCode::ZERO);
        preview.reset_cursor();
        preview.faults.fake_render.store(false, Ordering::Release);
        *preview.faults.unpublished_until.lock().unwrap() =
            Some(Instant::now() + Duration::from_secs(60));
        assert_eq!(
            preview.run_playback(&playback, version),
            Attempt::Dropped { agent: false }
        );
        assert!(receiver.is_empty());
        preview.faults.fake_render.store(true, Ordering::Release);
        preview.render_ewma_ms = 60.0;
        clock.set_frame(TimeCode(5));
        assert_eq!(preview.run_playback(&playback, version), Attempt::Pending);
        assert_eq!(preview.held.as_ref().unwrap().frame.at, TimeCode(7));
    }

    /// Amendment R37 (start-up): playback's first target is its start
    /// frame, not clock + lead; once the clock passed it, the clock's frame.
    #[test]
    fn playback_first_targets_its_start_frame() {
        for (clock_at, from, first) in [(0, 0, 0), (12, 12, 12), (5, 3, 5)] {
            let clock = Arc::new(SharedClock::new());
            let (mut preview, _frames) = test_preview(Arc::clone(&clock));
            preview.faults.fake_render.store(true, Ordering::Release);
            preview.faults.step_hold.store(true, Ordering::Release);
            preview.render_ewma_ms = 60.0; // a lead of two frames
            let lane = Arc::clone(&preview.lane);
            let document = Arc::new(title_card((64, 64), 1_000));
            clock.set_fps(document.fps);
            clock.set_frame(TimeCode(clock_at));
            let playback = JobKind::Playback {
                from: TimeCode(from),
            };
            lane.post(Some(job(&document, playback, stamp(2, 2))));
            let Some(Work::Playback(job, version)) = preview.next_work(false) else {
                panic!("the playback attempt");
            };
            assert_eq!(preview.run_playback(&job, version), Attempt::Published);
            assert_eq!(preview.published, Some((2, first)), "from {from}");
            // Later targets lead the clock again.
            assert_eq!(preview.run_playback(&job, version), Attempt::Pending);
            let held = preview.held.as_ref().expect("held").frame.at.0;
            assert_eq!(held, clock_at + 2, "from {from}");
        }
    }

    /// I13: FIFO, a bound of eight with an immediate prefixed refusal, and
    /// exactly one reply per job.
    #[test]
    fn the_agent_lane_is_fifo_bounded_and_replies_exactly_once() {
        let (mut preview, _frames) = test_preview(Arc::new(SharedClock::new()));
        let lane = Arc::clone(&preview.lane);
        let mut queued = Vec::new();
        for _ in 0..AGENT_QUEUE_LIMIT {
            let (job, response, flag) = stats_job();
            assert!(lane.try_push(job));
            queued.push((response, flag));
        }
        let (job, response, _flag) = stats_job();
        assert!(!lane.try_push(job), "the ninth job was refused");
        let refused = one_reply(&response).expect_err("refused");
        let MediaError::Backend(message) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(message, "preview-thread: agent queue full");
        for (response, flag) in &queued {
            let work = preview.next_work(false);
            let Some(Work::Agent(job)) = work else {
                panic!("expected an agent job");
            };
            assert!(Arc::ptr_eq(&job.cancel, flag), "FIFO order");
            preview.execute(Work::Agent(job));
            assert!(one_reply(response).is_ok());
        }
        assert!(preview.next_work(false).is_none());
    }

    /// I13: a dropped guard cancels under the lock; the job is discarded at
    /// dequeue and its reply sender dropped unanswered.
    #[test]
    fn a_cancelled_agent_job_is_discarded_unanswered() {
        let (mut preview, _frames) = test_preview(Arc::new(SharedClock::new()));
        let lane = Arc::clone(&preview.lane);
        let guard = CancelOnDrop::new(&lane);
        let (reply, cancelled) = bounded::<Result<CacheStats, MediaError>>(1);
        let work = AgentWork::CacheStats { clear: true, reply };
        assert!(lane.try_push(AgentJob {
            work,
            cancel: guard.flag()
        }));
        let (job, kept, flag) = stats_job();
        assert!(lane.try_push(job));
        drop(guard);
        assert!(Arc::ptr_eq(&agent_flag(preview.next_work(false)), &flag));
        assert!(matches!(
            cancelled.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));
        drop(kept);
    }

    /// I13 fairness and bound: one agent job after each transport attempt;
    /// a playback hold ends at its deadline when an agent job waits; with
    /// no transport job, agent jobs run back to back.
    #[test]
    fn agent_jobs_take_turns_with_transport_attempts() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, frames) = test_preview(Arc::clone(&clock));
        preview.faults.fake_render.store(true, Ordering::Release);
        let lane = Arc::clone(&preview.lane);
        let document = Arc::new(title_card((64, 64), 100));
        clock.set_fps(document.fps);
        clock.set_frame(TimeCode(10));
        // R37: the first target is `from`, here one frame ahead of the clock.
        let playback = JobKind::Playback { from: TimeCode(11) };
        lane.post(Some(job(&document, playback, stamp(2, 2))));
        let flags: Vec<_> = (0..4)
            .map(|_| {
                let (job, _response, flag) = stats_job();
                assert!(lane.try_push(job));
                flag
            })
            .collect();
        for flag in &flags[..2] {
            let Some(Work::Playback(job, version)) = preview.next_work(false) else {
                panic!("a transport attempt comes first");
            };
            let attempt = preview.run_playback(&job, version);
            assert_eq!(attempt, Attempt::Dropped { agent: true }, "the deadline");
            preview.agent_turn = true;
            let work = preview.next_work(false);
            assert!(Arc::ptr_eq(&agent_flag(work), flag), "then one agent job");
            preview.agent_turn = false;
        }
        lane.post(None);
        for flag in &flags[2..] {
            assert!(Arc::ptr_eq(&agent_flag(preview.next_work(false)), flag));
        }
        assert!(
            frames.try_recv().is_err(),
            "a dropped frame is never published"
        );
    }

    /// Review B, re-review B D3: the due frames R-5 registers in the
    /// playback's epoch while an agent job renders are counted in
    /// `dropped_agent`, each once; the held frame the next attempt then
    /// finds expired is not counted again. A seek, a pause or a replay
    /// during the job charges only the frames the playback passed before
    /// it (the old count charged the clock's jump: 890 for the seek).
    #[test]
    fn an_agent_job_counts_the_due_frames_it_displaces() {
        type During = fn(&Lane, &SharedClock);
        let cases: [(&str, During, u64); 4] = [
            (
                "advance",
                |lane, clock| {
                    clock.set_frame(TimeCode(16));
                    lane.counters().sample(Instant::now(), Some(16));
                },
                6,
            ),
            (
                "seek",
                |lane, clock| {
                    lane.counters().sample(Instant::now(), Some(12));
                    clock.set_frame(TimeCode(900));
                    lane.counters().begin(Instant::now(), 900, 33.3, 1_000, 3);
                    lane.counters().sample(Instant::now(), Some(905));
                },
                2,
            ),
            (
                "pause",
                |lane, clock| {
                    clock.set_frame(TimeCode(12));
                    lane.counters().end(Instant::now(), Some(12));
                },
                2,
            ),
            (
                "replay",
                |lane, clock| {
                    lane.counters().sample(Instant::now(), Some(12));
                    lane.counters().clear([0; 4]);
                    clock.set_frame(TimeCode(0));
                    lane.counters().begin(Instant::now(), 0, 33.3, 1_000, 3);
                    lane.counters().sample(Instant::now(), Some(5));
                },
                0,
            ),
        ];
        for (case, during, charged) in cases {
            let clock = Arc::new(SharedClock::new());
            let (mut preview, _frames) = test_preview(Arc::clone(&clock));
            preview.faults.fake_render.store(true, Ordering::Release);
            preview.faults.step_hold.store(true, Ordering::Release);
            let lane = Arc::clone(&preview.lane);
            let document = Arc::new(title_card((64, 64), 1_000));
            clock.set_fps(document.fps);
            clock.set_frame(TimeCode(10));
            lane.counters().begin(Instant::now(), 10, 33.3, 1_000, 2);
            // R37: the first target is `from`, here one frame ahead of the clock.
            let playback = JobKind::Playback { from: TimeCode(11) };
            lane.post(Some(job(&document, playback, stamp(2, 2))));
            let Some(Work::Playback(job, version)) = preview.next_work(false) else {
                panic!("the playback attempt");
            };
            assert_eq!(preview.run_playback(&job, version), Attempt::Pending);
            let (agent, _response, _flag) = stats_job();
            assert!(lane.try_push(agent));
            let (moved, clocked) = (Arc::clone(&lane), Arc::clone(&clock));
            let hook = Box::new(move || during(&moved, &clocked));
            *preview.faults.on_agent.lock().unwrap() = Some(hook);
            preview.agent_turn = true;
            let work = preview.next_work(false).expect("the agent job");
            preview.execute(work);
            assert_eq!(lane.counters().stats.dropped_agent, charged, "{case}");
            if case == "advance" {
                let Some(Work::Playback(job, version)) = preview.next_work(false) else {
                    panic!("the next attempt");
                };
                assert_eq!(
                    preview.run_playback(&job, version),
                    Attempt::Dropped { agent: false }
                );
                assert_eq!(lane.counters().stats.dropped_agent, 6, "counted once");
            }
        }
    }

    /// Re-review 2 D4: a frame the preview published before an agent job,
    /// which the worker registers only while the job runs, is not charged
    /// to it; the frames past it are.
    #[test]
    fn an_agent_job_is_not_charged_a_frame_published_before_it() {
        let clock = Arc::new(SharedClock::new());
        let (mut preview, _frames) = test_preview(Arc::clone(&clock));
        preview.faults.fake_render.store(true, Ordering::Release);
        preview.faults.step_hold.store(true, Ordering::Release);
        let lane = Arc::clone(&preview.lane);
        let document = Arc::new(title_card((64, 64), 1_000));
        clock.set_fps(document.fps);
        clock.set_frame(TimeCode(10));
        lane.counters().begin(Instant::now(), 10, 33.3, 1_000, 2);
        // R37: the first target is `from`, here one frame ahead of the clock.
        let playback = JobKind::Playback { from: TimeCode(11) };
        lane.post(Some(job(&document, playback, stamp(2, 2))));
        let Some(Work::Playback(job, version)) = preview.next_work(false) else {
            panic!("the playback attempt");
        };
        assert_eq!(preview.run_playback(&job, version), Attempt::Pending);
        let published = preview.held.as_ref().expect("held").frame.at;
        assert!(published > TimeCode(10), "{published:?}");
        clock.set_frame(published);
        assert_eq!(preview.run_playback(&job, version), Attempt::Published);
        let (agent, _response, _flag) = stats_job();
        assert!(lane.try_push(agent));
        let moved = Arc::clone(&lane);
        let hook = Box::new(move || moved.counters().sample(Instant::now(), Some(14)));
        *preview.faults.on_agent.lock().unwrap() = Some(hook);
        preview.agent_turn = true;
        let work = preview.next_work(false).expect("the agent job");
        preview.execute(work);
        let charged = u64::try_from(14 - published.0).unwrap();
        assert_eq!(lane.counters().stats.dropped_agent, charged);
    }

    /// H-6 on one thread: queued agent jobs are answered "media worker
    /// stopped" exactly once, a job running at shutdown answers the same,
    /// the preview takes no further work and the lane refuses new jobs.
    #[test]
    fn shutdown_answers_every_agent_job_exactly_once() {
        let (mut preview, _frames) = test_preview(Arc::new(SharedClock::new()));
        let lane = Arc::clone(&preview.lane);
        let (running, running_reply, _) = stats_job();
        assert!(lane.try_push(running));
        let running = preview.next_work(false).expect("the running job");
        let queued: Vec<_> = (0..3)
            .map(|_| {
                let (job, response, _) = stats_job();
                assert!(lane.try_push(job));
                response
            })
            .collect();
        let document = Arc::new(title_card((64, 64), 3));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(1)),
            stamp(1, 1),
        )));
        let (moved, transport) = lane.shut_down();
        assert!(transport.is_some());
        for job in moved {
            job.reply_error(worker_stopped());
        }
        for response in &queued {
            assert_eq!(one_reply(response), Err(worker_stopped()));
        }
        assert!(preview.next_work(true).is_none(), "no wait after shutdown");
        preview.execute(running);
        assert_eq!(one_reply(&running_reply), Err(worker_stopped()));
        let (job, response, _) = stats_job();
        assert!(!lane.try_push(job));
        assert_eq!(one_reply(&response), Err(worker_stopped()));
    }

    /// H-6 kill test on real threads: a preview thread parked in a playback
    /// hold on a frozen clock leaves it at shutdown and exits.
    #[test]
    fn the_preview_thread_leaves_a_playback_hold_at_shutdown() {
        let (lane, clock) = (Arc::<Lane>::default(), Arc::new(SharedClock::new()));
        let document = Arc::new(title_card((64, 64), 100));
        clock.set_fps(document.fps);
        let (holding, held) = bounded(1);
        let (done_tx, done) = bounded(1);
        let thread = {
            let (lane, clock) = (Arc::clone(&lane), Arc::clone(&clock));
            std::thread::spawn(move || {
                let (preview, _frames) = test_preview_on(lane, clock);
                preview.faults.fake_render.store(true, Ordering::Release);
                *preview.faults.on_hold.lock().unwrap() = Some(holding);
                preview.run();
                let _ = done_tx.send(());
            })
        };
        let playback = JobKind::Playback { from: TimeCode(0) };
        lane.post(Some(job(&document, playback, stamp(1, 1))));
        held.recv_timeout(Duration::from_secs(10))
            .expect("the hold began");
        drop(lane.shut_down());
        done.recv_timeout(Duration::from_secs(10))
            .expect("the preview left the hold");
        thread.join().unwrap();
    }

    /// A three-track, two-source cut document (sources alternate on top).
    fn cut_document() -> (Arc<Document>, crate::perf_fixtures::Workload) {
        let workload = crate::perf_fixtures::cuts((160, 90), 60, 3, 9, 10);
        (Arc::new(workload.0.clone()), workload)
    }

    /// Wait on `ready` (no sleep) until `what` holds; 60 s is a hang.
    pub(crate) fn wait_until(lane: &Lane, what: impl Fn(&LaneState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut state = lane.lock();
        while !what(&state) {
            let left = deadline.checked_duration_since(Instant::now());
            let left = left.expect("the lane never reached the condition");
            state = state.wait_timeout(&lane.ready, left);
        }
    }

    fn decoding(state: &LaneState) -> bool {
        let slots = &state.readers.slots;
        slots
            .iter()
            .any(|slot| matches!(slot.state, crate::sched::ReaderState::Decoding { .. }))
    }

    /// Every required result of the applied plan has arrived, and no
    /// conversion can append another history record for it.
    fn plan_settled(state: &LaneState) -> bool {
        !decoding(state)
            && state.readers.slots.iter().all(|slot| {
                let required = slot
                    .plan
                    .required
                    .iter()
                    .map(|at| (slot.key.clone(), *at))
                    .collect::<Vec<_>>();
                state.readers.resolve(&required).is_some()
            })
    }

    /// A preview thread on `lane`, its readers gated; returns the gate.
    fn gated_preview(
        lane: &Arc<Lane>,
    ) -> (Sender<()>, Receiver<PreviewFrame>, thread::JoinHandle<()>) {
        let (gate, gated) = bounded(0);
        *lane.gate.lock().expect("gate") = Some(gated);
        let (frames, thread) = threaded_preview(lane);
        (gate, frames, thread)
    }

    /// A preview thread on `lane`.
    fn threaded_preview(lane: &Arc<Lane>) -> (Receiver<PreviewFrame>, thread::JoinHandle<()>) {
        // The renderer is not `Send`: build the preview on its thread.
        let (lane, (handoff, frames)) = (Arc::clone(lane), bounded(1));
        let thread = thread::spawn(move || {
            let (preview, frames) = test_preview_on(lane, Arc::new(SharedClock::new()));
            handoff.send(frames).expect("frames");
            preview.run();
        });
        (frames.recv().expect("the preview started"), thread)
    }

    /// H-6: join within 60 s, or the test fails as a hang.
    fn join_within(thread: thread::JoinHandle<()>) {
        let (done, joined) = bounded(1);
        thread::spawn(move || done.send(thread.join().is_ok()));
        let joined = joined.recv_timeout(Duration::from_secs(60));
        assert_eq!(joined, Ok(true), "the preview did not exit cleanly");
    }

    /// C-5 (S2b-1): frames the readers decode composite to the synchronous
    /// renderer's bytes: consecutive (continuation), a jump and the cuts.
    #[test]
    fn scheduled_frames_match_the_synchronous_renderer() {
        let (document, _workload) = cut_document();
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        let mut reference = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        for at in [0, 1, 2, 25, 9, 10, 29, 3] {
            let job = job(&document, JobKind::Paused(TimeCode(at)), stamp(1, 1));
            preview.run_paused(&job, 0);
            assert!(preview.lane.take_failures().is_empty(), "frame {at}");
            let shown = frames.try_recv().expect("published");
            let expected = reference.render_live(
                &document,
                TimeCode(at),
                resolution,
                scale,
                DecodeStrategy::Seek,
            );
            assert_eq!(
                shown.texture.rgba,
                expected.expect("reference").rgba,
                "frame {at}"
            );
        }
        assert!(
            !preview.lane.lock().readers.slots.is_empty(),
            "readers decoded them"
        );
        let synchronous = preview.renderer.cache_stats();
        assert_eq!(
            synchronous.file_count, 0,
            "the synchronous renderer decoded nothing"
        );
    }

    /// S-3 [S2c] (C-5): a backward drag's frames, refills and hits alike,
    /// composite to a fresh seek's bytes. Only a step to a frame not
    /// resident seeks (a refill of B = 16, from the clip's in-point at
    /// most). Once the window is converted, a step inside it in either
    /// direction decodes nothing.
    #[test]
    fn a_backward_drag_matches_fresh_seeks_and_refills_once_per_window() {
        check_backward_drag(false);
    }

    /// R57: if 5 is posted before 6 converts, 6 leaves the pass even though
    /// it is inside the held [0, 12] bounds. Reversing to 6 then seeks.
    #[test]
    fn a_backward_drag_reseeks_a_discarded_unconverted_frame() {
        check_backward_drag(true);
    }

    fn check_backward_drag(delay_window: bool) {
        // One track: testsrc2 0..30 (in-point 0), smptebars 30..60 (in 7).
        let workload = crate::perf_fixtures::cuts((160, 90), 60, 1, 2, 30);
        let document = Arc::new(workload.0.clone());
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        preview.lane.freeze_reader_clock();
        let mut reference = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let mut seeked = Vec::new();
        let mut release_window = None;
        let path = [40, 39, 38, 35, 31, 30, 29, 28, 20, 14, 13, 12, 5, 6];
        for (seq, at) in (1..).zip(path) {
            if delay_window && at == 12 {
                // Keep 6 unconverted until 5's plan discards it. Holding
                // 11 also covers R57's exception for a conversion in flight.
                let (release, held) = bounded::<()>(0);
                *preview.lane.hold_at.lock().expect("hold") = Some((11, held));
                release_window = Some(release);
            }
            let release = if at == 5 {
                release_window
                    .take()
                    .map(|release| release_backward_window_at_five(&preview.lane, release))
            } else {
                None
            };
            let before = preview.lane.counters().stats.reader_seeks;
            let job = job(&document, JobKind::Paused(TimeCode(at)), stamp(1, seq));
            preview.run_paused(&job, 0);
            if let Some(release) = release {
                release.join().expect("the delayed conversion was released");
            }
            assert!(preview.lane.take_failures().is_empty(), "frame {at}");
            let shown = frames.try_recv().expect("published");
            let expected = reference.render_live(
                &document,
                TimeCode(at),
                resolution,
                scale,
                DecodeStrategy::Seek,
            );
            assert_eq!(
                shown.texture.rgba,
                expected.expect("reference").rgba,
                "frame {at}"
            );
            if preview.lane.counters().stats.reader_seeks > before {
                seeked.push(at);
            }
            if !delay_window && at == 12 {
                // R53 publishes 12 before the window finishes. R57 drops
                // unconverted frames above the next target (5), so the
                // later forward hit at 6 requires a fully resident window.
                wait_until(&preview.lane, plan_settled);
                let state = preview.lane.lock();
                let slot = state
                    .readers
                    .slots
                    .iter()
                    .find(|slot| slot.plan.required.contains(&12))
                    .expect("12's reader");
                let resident = state.readers.ring_times(&slot.key);
                assert!((0..=12).all(|t| resident.contains(&t)), "{resident:?}");
            }
        }
        // 40 opens; 39 refills smptebars [7, 16]; 29 opens testsrc2; 28
        // refills [13, 28]; 12 refills [0, 12].
        let expected = if delay_window {
            // R57 discarded 6 before it could convert.
            &[40, 39, 29, 28, 12, 6][..]
        } else {
            &[40, 39, 29, 28, 12][..]
        };
        assert_eq!(seeked, expected);
    }

    /// Hold 11 until 5's plan has discarded 6, without waiting on wall time.
    fn release_backward_window_at_five(lane: &Arc<Lane>, release: Sender<()>) -> JoinHandle<()> {
        wait_until(lane, |state| decoding_at(state, 11));
        let id = {
            let state = lane.lock();
            let slot = state
                .readers
                .slots
                .iter()
                .find(|slot| slot.plan.required.contains(&12))
                .expect("12's reader");
            assert_eq!(slot.plan.window, Some((0, 12)));
            assert!(state.readers.retaining(slot.id).contains(&6));
            assert!(!state.readers.ring_times(&slot.key).contains(&6));
            slot.id
        };
        let (planned, applied) = bounded(1);
        *lane.plan_posted.lock().expect("plan posted") = Some(planned);
        let lane = Arc::clone(lane);
        thread::spawn(move || {
            assert_eq!(
                applied.recv_timeout(Duration::from_secs(60)),
                Ok((5, 0)),
                "apply 5's plan while 11 is in flight"
            );
            {
                let state = lane.lock();
                let slot = state
                    .readers
                    .slots
                    .iter()
                    .find(|slot| slot.id == id)
                    .expect("the same reader");
                assert_eq!(slot.plan.window, None, "a continuation, not a refill");
                assert_eq!(slot.plan.required.iter().min(), Some(&0));
                assert_eq!(slot.plan.required.iter().max(), Some(&5));
                assert!(!slot.plan.required.contains(&6));
                assert!(!state.readers.retaining(id).contains(&6));
                assert!(!state.readers.ring_times(&slot.key).contains(&6));
            }
            drop(release);
        })
    }

    /// S-3 [S2c]: only a paused job holds a backward window: the same
    /// backward step (25 → 20) refills for a paused job, and changes
    /// nothing for playback.
    #[test]
    fn only_a_paused_job_refills_a_backward_window() {
        let workload = crate::perf_fixtures::cuts((160, 90), 60, 1, 2, 30);
        let document = &workload.0;
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let mut sizes = FrameSizes::default();
        let mut demand = |at| {
            reader_demand(document, TimeCode(at), resolution, scale, 0, &mut sizes)
                .expect("the demand")
        };
        let (later, earlier) = (demand(25), demand(20));
        let mut readers: Readers<VideoSourceKey, Pinned> = Readers::new(4);
        let (per_source, plan_sizes, _) = demand_plan(&later);
        let regions =
            plan_playback(&per_source, readers.limit(), &later.paired_sources).expect("a reader");
        let _posted = readers.post(regions.regions, (plan_sizes, 0), Duration::ZERO);
        for paused in [false, true] {
            let (mut per_source, sizes, mut set) = demand_plan(&earlier);
            let before = (per_source.clone(), set);
            let job = (per_source.as_mut_slice(), &sizes, &mut set);
            let windows = backward_windows(paused, &readers, &earlier, job);
            assert_eq!(windows.is_empty(), !paused, "paused {paused}");
            if !paused {
                assert!((per_source, set) == before, "playback changes nothing");
                continue;
            }
            // The refill's times join the source's required times, after
            // t, and their bytes the set (K-2 charges them).
            assert_eq!(windows.len(), 1, "one window");
            let (key, &(start, t)) = windows.iter().next().expect("one window");
            let times: Vec<i64> = (start..t).collect();
            assert!(!times.is_empty(), "a refill");
            let f = sizes[key];
            assert_eq!(set, before.1 + f * times.len(), "the set");
            let required = per_source.iter().find(|(k, ..)| k == key);
            let required = &required.expect("the source").1;
            assert_eq!(required[..], [&[t][..], &times[..]].concat()[..]);
        }
    }

    /// Amendment R52 [S2c] (C-5): a backward jump beyond B seeks without a
    /// refill, and the next step refills; an agent render between paused
    /// steps (synchronous `Seek`, R-4) neither refills nor moves the
    /// travel, so the step after it still refills.
    #[test]
    fn a_backward_jump_seeks_alone_and_an_agent_render_moves_no_travel() {
        // One track: testsrc2 0..30 (in-point 0), smptebars 30..60 (in 7).
        let workload = crate::perf_fixtures::cuts((160, 90), 60, 1, 2, 30);
        let document = Arc::new(workload.0.clone());
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let mut reference = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        // A step: `Some(at)` a paused job, `None` an agent thumbnail at 35.
        // 59 (source 36) opens; 40 (17) is 19 below, beyond B = 16: it
        // seeks alone; 39 refills [7, 16]; 38 hits. With the agent: 40
        // opens, the thumbnail (12) leaves the travel at 17, 39 refills.
        let cases: [(&[Option<i64>], &[i64]); 2] = [
            (&[Some(59), Some(40), Some(39), Some(38)], &[59, 40, 39]),
            (&[Some(40), None, Some(39), Some(38)], &[40, 39]),
        ];
        for (path, expected) in cases {
            let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
            let mut seeked = Vec::new();
            for (seq, step) in (1..).zip(path) {
                let Some(at) = *step else {
                    let rings = preview.lane.lock().readers.ring_bytes();
                    let (reply, response) = bounded(1);
                    let work = AgentWork::Thumbnail {
                        inputs: None,
                        legacy_media: kinewright_core::MediaSourceOrigin::new_project()
                            .legacy_media(),
                        document: Arc::clone(&document),
                        lut: Arc::default(),
                        at: TimeCode(35),
                        max_width: 64,
                        reply,
                    };
                    let cancel = Arc::default();
                    preview.run_agent(AgentJob { work, cancel }, false);
                    let thumbnail = response.recv_timeout(Duration::from_secs(60));
                    assert!(thumbnail.expect("the thumbnail ran").is_ok());
                    assert_eq!(preview.lane.lock().readers.ring_bytes(), rings);
                    continue;
                };
                let before = preview.lane.counters().stats.reader_seeks;
                let job = job(&document, JobKind::Paused(TimeCode(at)), stamp(1, seq));
                preview.run_paused(&job, 0);
                assert!(preview.lane.take_failures().is_empty(), "frame {at}");
                let shown = frames.try_recv().expect("published");
                let expected = reference.render_live(
                    &document,
                    TimeCode(at),
                    resolution,
                    scale,
                    DecodeStrategy::Seek,
                );
                assert_eq!(
                    shown.texture.rgba,
                    expected.expect("reference").rgba,
                    "frame {at}"
                );
                if preview.lane.counters().stats.reader_seeks > before {
                    seeked.push(at);
                }
            }
            assert_eq!(seeked, expected, "{path:?}");
        }
    }

    /// Amendment R53's set-up: a threaded preview on one track (testsrc2
    /// 0..30 at in-point 0, so source time is timeline time), paused at 20
    /// (it opens: no window). The next paused step to 19 refills [4, 19)
    /// (B = 16). The workload owns the media files.
    fn r53_preview() -> (
        crate::perf_fixtures::Workload,
        Arc<Document>,
        Arc<Lane>,
        Receiver<PreviewFrame>,
        thread::JoinHandle<()>,
    ) {
        let workload = crate::perf_fixtures::cuts((160, 90), 60, 1, 2, 30);
        let document = Arc::new(workload.0.clone());
        let lane = Arc::new(Lane::default());
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(20)),
            stamp(1, 1),
        )));
        shown_at(&frames, 20);
        wait_until(&lane, |state| !decoding(state));
        lane.decodes.lock().expect("decodes").clear();
        (workload, document, lane, frames, thread)
    }

    /// The first published frame at `at` (60 s is a hang).
    fn shown_at(frames: &Receiver<PreviewFrame>, at: i64) -> PreviewFrame {
        loop {
            let shown = frames.recv_timeout(Duration::from_secs(60));
            let shown = shown.unwrap_or_else(|_| panic!("frame {at} was never published"));
            if shown.at == TimeCode(at) {
                return shown;
            }
        }
    }

    fn decoding_at(state: &LaneState, at: i64) -> bool {
        (state.readers.slots.iter()).any(|slot| {
            matches!(slot.state, crate::sched::ReaderState::Decoding { at: t, .. } if t == at)
        })
    }

    /// The one source's ring times.
    fn ring(lane: &Lane) -> Vec<i64> {
        let state = lane.lock();
        let key = &state.readers.slots.first().expect("a reader").key;
        state.readers.ring_times(key)
    }

    /// Amendment R53 [S2c] (C-5): a refill publishes t before it converts
    /// any frame of its window: while the reader is held before t − 1, t
    /// is shown, the ring holds t alone of the window and the refill's
    /// decode converted one frame. Then the window converts in the same
    /// job, descending from t − 1, one frame per decode, decoding nothing.
    #[test]
    fn a_refill_publishes_t_before_converting_its_window() {
        let (_workload, document, lane, frames, thread) = r53_preview();
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((18, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        let shown = shown_at(&frames, 19);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 19).0[..],
            "C-5 at 19"
        );
        wait_until(&lane, |state| decoding_at(state, 18));
        let window: Vec<i64> = (4..19).collect();
        let resident = ring(&lane);
        assert!(resident.contains(&19), "{resident:?}");
        assert!(!resident.iter().any(|t| window.contains(t)), "{resident:?}");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let [refill] = decodes[..] else {
            panic!("one decode before 19 is shown: {decodes:?}");
        };
        assert_eq!((refill.at, refill.converted), (19, 1), "{refill:?}");
        assert!(
            refill.received >= 16,
            "the refill decoded its window: {refill:?}"
        );
        drop(release);
        wait_until(&lane, |state| {
            let key = &state.readers.slots.first().expect("a reader").key;
            let ring = state.readers.ring_times(key);
            window.iter().all(|t| ring.contains(t)) && !decoding(state)
        });
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let order: Vec<i64> = decodes.iter().map(|d| d.at).collect();
        let descending: Vec<i64> = (4..=19).rev().collect();
        assert_eq!(order, descending, "{decodes:?}");
        for d in &decodes[1..] {
            assert_eq!((d.converted, d.received, d.seeks), (1, 0, 0), "{d:?}");
        }
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R53 [S2c]: a newer job cancels the window's remaining
    /// conversions between frames. The reader is held before 17 (19, 18
    /// done); a forward jump to 25 is posted and its reader plan applied
    /// before 17 is released. Once it shows and the plan is served, no frame
    /// below 17 of the old window was converted, and 17 itself, converted
    /// for the old plan, decoded nothing.
    #[test]
    fn a_newer_job_cancels_the_rest_of_the_window() {
        let (_workload, document, lane, frames, thread) = r53_preview();
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((17, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 17));
        let (planned, applied) = bounded(1);
        *lane.plan_posted.lock().expect("plan posted") = Some(planned);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(25)),
            stamp(1, 3),
        )));
        // `Lane::post` only queues transport work. Keep 17 held until the
        // preview applies 25's reader plan, which cancels the old window.
        assert_eq!(
            applied.recv_timeout(Duration::from_secs(60)),
            Ok((25, 3)),
            "25's reader plan must be applied before releasing 17"
        );
        drop(release);
        let shown = shown_at(&frames, 25);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 25).0[..],
            "C-5 at 25"
        );
        wait_until(&lane, plan_settled);
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let cancelled: Vec<_> = (decodes.iter())
            .filter(|d| (4..17).contains(&d.at))
            .collect();
        assert!(
            cancelled.is_empty(),
            "converted after the newer post: {decodes:?}"
        );
        let order: Vec<i64> = decodes.iter().map(|d| d.at).collect();
        assert_eq!(order[..3], [19, 18, 17], "{decodes:?}");
        assert!(order[3..].iter().all(|t| *t >= 25), "{decodes:?}");
        for d in &decodes[1..3] {
            assert_eq!((d.converted, d.received, d.seeks), (1, 0, 0), "{d:?}");
        }
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R53 [S2c] (C-5): a step into the part of the window not yet
    /// converted waits for its conversion and decodes nothing new. The
    /// reader is held before 17 (19, 18 done); a step to 14 is applied
    /// before 17 is released. It
    /// keeps the window (no refill): 14 is converted from the refill's
    /// decoded frame, with no decoded frame and no seek, and shows the
    /// fresh seek's bytes.
    #[test]
    fn a_step_into_the_unconverted_window_decodes_nothing_new() {
        let (_workload, document, lane, frames, thread) = r53_preview();
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((17, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 17));
        let seeks = lane.counters().stats.reader_seeks;
        let (planned, applied) = bounded(1);
        *lane.plan_posted.lock().expect("plan posted") = Some(planned);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(14)),
            stamp(1, 3),
        )));
        // Keep 17 in flight until the new demand actually reaches the readers.
        assert_eq!(
            applied.recv_timeout(Duration::from_secs(60)),
            Ok((14, 3)),
            "the step's reader plan must be applied before releasing 17"
        );
        drop(release);
        let shown = shown_at(&frames, 14);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 14).0[..],
            "C-5 at 14"
        );
        wait_until(&lane, plan_settled);
        assert_eq!(lane.counters().stats.reader_seeks, seeks, "no seek");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let step = (decodes.iter()).filter(|d| d.at == 14).collect::<Vec<_>>();
        let [step] = step[..] else {
            panic!("14 decoded once: {decodes:?}");
        };
        assert_eq!(
            (step.converted, step.received, step.seeks),
            (1, 0, 0),
            "{step:?}"
        );
        let after = decodes.iter().skip_while(|d| d.at != 17);
        assert!(
            after.clone().all(|d| d.received == 0 && d.seeks == 0),
            "{decodes:?}"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R53 [S2c] (C-5): a step to the window frame whose
    /// conversion is in flight waits for that conversion; it is not
    /// re-decoded. The reader is held before 17 (19, 18 done, 17 handed to
    /// it); a step to 17 is applied before 17 is released. It keeps the
    /// window (no refill): 17 is
    /// converted once, with no decoded frame and no seek, and shows the
    /// fresh seek's bytes.
    #[test]
    fn a_step_to_the_frame_in_conversion_waits_for_it() {
        let (_workload, document, lane, frames, thread) = r53_preview();
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((17, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 17));
        let seeks = lane.counters().stats.reader_seeks;
        let (planned, applied) = bounded(1);
        *lane.plan_posted.lock().expect("plan posted") = Some(planned);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(17)),
            stamp(1, 3),
        )));
        // Keep 17 in flight until the new demand actually reaches the readers.
        assert_eq!(
            applied.recv_timeout(Duration::from_secs(60)),
            Ok((17, 3)),
            "the step's reader plan must be applied before releasing 17"
        );
        drop(release);
        let shown = shown_at(&frames, 17);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 17).0[..],
            "C-5 at 17"
        );
        wait_until(&lane, plan_settled);
        assert_eq!(lane.counters().stats.reader_seeks, seeks, "no seek");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let step = (decodes.iter()).filter(|d| d.at == 17).collect::<Vec<_>>();
        let [step] = step[..] else {
            panic!("17 decoded once: {decodes:?}");
        };
        assert_eq!(
            (step.converted, step.received, step.seeks),
            (1, 0, 0),
            "{step:?}"
        );
        assert!(
            (decodes.iter()).all(|d| d.at == 19 || (d.received, d.seeks) == (0, 0)),
            "{decodes:?}"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R54's one-source set-up: a threaded preview on `workload`
    /// (one clip from in-point 0, so source time is timeline time), paused
    /// at `open` (it opens: no window), its decode records cleared.
    fn r54_preview(
        workload: &crate::perf_fixtures::Workload,
        open: i64,
    ) -> (
        Arc<Document>,
        Arc<Lane>,
        Receiver<PreviewFrame>,
        thread::JoinHandle<()>,
    ) {
        let document = Arc::new(workload.0.clone());
        let lane = Arc::new(Lane::default());
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(open)),
            stamp(1, 1),
        )));
        shown_at(&frames, open);
        wait_until(&lane, |state| !decoding(state));
        lane.decodes.lock().expect("decodes").clear();
        (document, lane, frames, thread)
    }

    /// The grid frame of the last key packet presenting at or before `t`
    /// (30 fps, as the R54 workloads are).
    fn key_at_or_before(path: &std::path::Path, t: i64) -> i64 {
        let mut input = ffmpeg_next::format::input(&path).expect("the source opens");
        let stream = input.streams().best(ffmpeg_next::media::Type::Video);
        let (index, base) = stream.map(|s| (s.index(), s.time_base())).expect("video");
        let grid = |pts: i64| {
            let (num, den) = (i128::from(base.numerator()), i128::from(base.denominator()));
            let twice = i128::from(pts) * num * 30 * 2;
            i64::try_from((twice + den) / (2 * den)).expect("a grid frame")
        };
        (input.packets())
            .filter(|(s, packet)| s.index() == index && packet.is_key())
            .filter_map(|(_, packet)| packet.pts().map(grid))
            .filter(|key| *key <= t)
            .max()
            .expect("a key at or before t")
    }

    /// Amendment R54 (C-5): a refill decodes what a fresh paused seek to t
    /// decodes. On a GOP-10 source the step 25 → 19 (B = 16, start 4)
    /// decodes from 19's key, not from the key at or before 4: as many
    /// frames as a fresh decoder's paused seek to 19, with one seek. Its
    /// window is clipped to [key, 19]: once its conversions are done the
    /// ring holds key…19 and nothing below the key, converted without
    /// decoding; a window frame shows the fresh seek's bytes.
    #[test]
    fn a_refill_decodes_what_a_fresh_seek_decodes() {
        let workload = crate::perf_fixtures::one_source((160, 90), (160, 90), 60, 10);
        let (media, asset) = &workload.1[0];
        let key = key_at_or_before(media.path(), 19);
        assert!(key > 4, "the window must start below 19's key ({key})");
        let fresh = {
            let description = &asset.color_description;
            let assumption = crate::render::d65_assumption(description);
            let max_width = Some(crate::engine::monitor_max_width((160, 90)));
            let opened = VideoDecoder::open_scaled_managed(
                media.path(),
                asset.fps,
                max_width,
                description,
                assumption,
            );
            let mut decoder = opened.expect("opens");
            let mut cache = crate::cache::FrameCache::<WorkingFrame>::new(1);
            (decoder.decode_paused(None, TimeCode(19), &mut cache)).expect("decodes");
            decoder.probe().received
        };
        let (document, lane, frames, thread) = r54_preview(&workload, 25);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        let shown = shown_at(&frames, 19);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 19).0[..],
            "C-5 at 19"
        );
        let source = (lane.lock().readers.slots.first())
            .expect("a reader")
            .key
            .clone();
        let window: Vec<i64> = (key..=19).collect();
        wait_until(&lane, |state| {
            let ring = state.readers.ring_times(&source);
            window.iter().all(|t| ring.contains(t)) && !decoding(state)
        });
        let resident = ring(&lane);
        assert!(resident.iter().all(|t| *t >= key), "{resident:?}");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let refill = decodes.first().expect("the refill");
        assert_eq!(
            (refill.at, refill.received, refill.seeks),
            (19, fresh, 1),
            "{decodes:?}"
        );
        assert!(
            decodes[1..].iter().all(|d| (d.received, d.seeks) == (0, 0)),
            "{decodes:?}"
        );
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(key + 1)),
            stamp(1, 3),
        )));
        let shown = shown_at(&frames, key + 1);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, key + 1).0[..],
            "C-5 at {}",
            key + 1
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R54 (K-1, I12): a kept window is charged. A 320×180 source
    /// shown at a 72-pixel proxy has d > f. While the reader is held before
    /// the refill's first window conversion (20 → 19 keeps 4…18 decoded),
    /// live counts t's frame and at least every byte the decoder keeps, and
    /// it never passed C.
    #[test]
    fn a_kept_window_is_charged_inside_k1() {
        let workload = crate::perf_fixtures::one_source((320, 180), (90, 1600), 60, 60);
        let (document, lane, frames, thread) = r54_preview(&workload, 20);
        let f = {
            let (media, asset) = &workload.1[0];
            let max_width = Some(crate::engine::monitor_max_width(document.resolution));
            let decoder = VideoDecoder::open_scaled(media.path(), asset.fps, max_width);
            let (w, h) = decoder.expect("opens").frame_size();
            usize::try_from(u64::from(w) * u64::from(h) * 8).expect("f")
        };
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((18, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 18));
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let [refill] = decodes[..] else {
            panic!("one decode before the window converts: {decodes:?}");
        };
        assert!(
            refill.kept > 15 * f,
            "the fixture keeps more than f a frame: {} against {f}",
            refill.kept
        );
        let (live, peak) = lane.lock().readers.live();
        assert!(
            live >= refill.kept + f,
            "K-1: {live} live for t's frame ({f}) and {} kept",
            refill.kept
        );
        assert!(peak <= FRAME_CACHE_BYTE_BUDGET, "I12: {peak} over C");
        drop(release);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R61 [S2c] (review A3, K-1, C-5): a VFR source whose frames
    /// each show at two grid frames. The step 20 → 19 (source 13 → 12)
    /// refills [0, 12]: every window time converts (a frame's second time
    /// from the frame itself, its first from a copy); one conversion leaves
    /// the decoder's kept bytes unchanged (its frame still shows at another
    /// window time); once every window time is converted the decoder keeps
    /// nothing, and live is exactly the ring's converted frames. A step to
    /// 15 (source 10, converted second) shows a fresh render's bytes.
    #[test]
    fn a_vfr_window_keeps_nothing_once_converted() {
        let workload = crate::perf_fixtures::one_vfr_source((160, 90), 90);
        let (document, lane, frames, thread) = r54_preview(&workload, 20);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        let required = |state: &LaneState| {
            let slot = state.readers.slots.first().expect("a reader");
            let key = slot.key.clone();
            (slot.plan.required.iter())
                .map(|t| (key.clone(), *t))
                .collect::<Vec<_>>()
        };
        wait_until(&lane, |state| {
            state.readers.resolve(&required(state)).is_some() && !decoding(state)
        });
        let state = lane.lock();
        let window = required(&state);
        let resolved = state.readers.resolve(&window).expect("resolved");
        let failed: Vec<_> = (window.iter().zip(&resolved))
            .filter_map(|((_, t), r)| r.as_ref().err().map(|e| (*t, e.to_string())))
            .collect();
        drop(state);
        assert_eq!(window.len(), 13, "the window [0, 12]: {window:?}");
        assert!(failed.is_empty(), "every window time converts: {failed:?}");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let (refill, conversions) = decodes.split_first().expect("the refill");
        assert_eq!((refill.at, conversions.len()), (12, 12), "{decodes:?}");
        assert!(
            conversions
                .iter()
                .all(|d| (d.converted, d.received, d.seeks) == (1, 0, 0)),
            "{decodes:?}"
        );
        let kept: Vec<usize> = decodes.iter().map(|d| d.kept).collect();
        assert!(
            kept.windows(2)
                .any(|pair| pair[0] == pair[1] && pair[0] > 0),
            "a frame shows at two window times: {kept:?}"
        );
        let last = decodes.last().expect("a conversion");
        assert_eq!(
            (last.kept, last.kept_times),
            (0, 0),
            "nothing kept once converted: {decodes:?}"
        );
        let state = lane.lock();
        let (live, ring) = (state.readers.live().0, state.readers.ring_bytes().1);
        drop(state);
        assert_eq!(live, ring, "K-1: live is the ring's converted frames");
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(15)),
            stamp(1, 3),
        )));
        let shown = shown_at(&frames, 15);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 15).0[..],
            "C-5 at 15"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R63 [S2c] (F6, K-1): item 7's VFR window
    /// (`a_failed_window_conversion_leaves_nothing_kept`), its conversion
    /// of 6 failing while the reader's stop flag is set (K-2 stopping it
    /// then): the read loop's stopped path. The scheduler takes the kept
    /// window as gone (`stopped`) and the reader idles, so the decoder
    /// keeps nothing either: nothing is kept by the scheduler, every
    /// reservation is its charge, and the reader's next decode (for a step
    /// on to 30) starts with its decoder keeping nothing (before the fix it
    /// still kept the window's raw frames below 6, uncharged).
    #[test]
    fn a_stopped_window_conversion_leaves_nothing_kept() {
        let mut workload = crate::perf_fixtures::one_vfr_source((320, 180), 90);
        workload.0.resolution = (90, 1600);
        let (document, lane, frames, thread) = r54_preview(&workload, 20);
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((6, held));
        *lane.fail_conversion.lock().expect("fail") = Some(6);
        *lane.stop_at.lock().expect("stop") = Some(6);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        // Publication follows schedule's return, so the stop cannot race
        // another admission pass that would reserve 6 again.
        wait_until(&lane, |state| decoding_at(state, 6));
        let before = lane.cancelled.load(Ordering::Acquire);
        drop(release);
        wait_until(&lane, |state| {
            lane.cancelled.load(Ordering::Acquire) > before && !decoding(state)
        });
        assert_eq!(lane.cancelled.load(Ordering::Acquire), before + 1);
        assert!(lane.fail_conversion.lock().expect("fail").is_none());
        assert!(lane.stop_at.lock().expect("stop").is_none());
        let decodes = lane.decodes.lock().expect("decodes").clone();
        assert_eq!(
            decodes.last().map(|d| d.at),
            Some(6),
            "the reader stopped converting 6: {decodes:?}"
        );
        let six = decodes
            .iter()
            .filter(|d| d.at == 6 && d.version == 2)
            .collect::<Vec<_>>();
        let [six] = six[..] else {
            panic!("one version-2 conversion at 6: {decodes:?}");
        };
        assert_eq!((six.received, six.seeks), (0, 0), "{six:?}");
        assert!(
            six.held > 0,
            "the stopped conversion held raw frames: {six:?}"
        );
        let state = lane.lock();
        let (reserved, kept) = state.readers.reservations();
        assert_eq!(kept, 0, "the scheduler keeps nothing");
        assert!(
            reserved.iter().all(|(bytes, charge)| bytes == charge),
            "every reservation its charge: {reserved:?}"
        );
        drop(state);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(30)),
            stamp(1, 3),
        )));
        shown_at(&frames, 30);
        wait_until(&lane, |state| !decoding(state));
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let six = decodes.iter().position(|d| d.at == 6).expect("6");
        let next = decodes.get(six + 1).expect("the reader's next decode");
        assert!(
            next.version > decodes[six].version,
            "a decode of the step on: {decodes:?}"
        );
        assert_eq!(
            next.held, 0,
            "K-1: the stopped path left its decoder keeping nothing: {decodes:?}"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R62 [S2c] (re-review R61 P1-3, K-1): the VFR window of
    /// `a_vfr_window_keeps_nothing_once_converted` (each frame showing at
    /// two grid frames), at 320×180 shown at a 72-pixel proxy (d > f, as
    /// `a_kept_window_is_charged_inside_k1`), its conversion of 6 failing after the
    /// converter ran (6 has left its frame's times, as a failed conversion
    /// leaves them). On a failure the scheduler takes the reader's whole
    /// kept window as gone, so the decoder keeps nothing either: held
    /// before 5, nothing is kept by the scheduler and every reservation is
    /// its charge (Amendment R64 item 2, the one charge rule: max(f, d)
    /// while a raw frame is kept, f once dropped; inside the held window
    /// below its t the charge is max(f, d)); 5 is then decoded again (not
    /// converted from a kept frame), and nothing is kept after it.
    #[test]
    fn a_failed_window_conversion_leaves_nothing_kept() {
        let mut workload = crate::perf_fixtures::one_vfr_source((320, 180), 90);
        workload.0.resolution = (90, 1600);
        let (document, lane, frames, thread) = r54_preview(&workload, 20);
        let f = {
            let (media, asset) = &workload.1[0];
            let max_width = Some(crate::engine::monitor_max_width(document.resolution));
            let decoder = VideoDecoder::open_scaled(media.path(), asset.fps, max_width);
            let (w, h) = decoder.expect("opens").frame_size();
            usize::try_from(u64::from(w) * u64::from(h) * 8).expect("f")
        };
        *lane.fail_conversion.lock().expect("fail") = Some(6);
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((5, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 5));
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let refill = decodes.first().expect("the refill");
        assert_eq!(refill.at, 12, "the refill's t: {decodes:?}");
        assert!(
            refill.kept > refill.kept_times * f,
            "d > f ({f}): {decodes:?}"
        );
        assert!(
            decodes.iter().any(|d| d.at == 6),
            "6 was converted: {decodes:?}"
        );
        let state = lane.lock();
        let (reserved, kept) = state.readers.reservations();
        assert_eq!(kept, 0, "the scheduler keeps nothing");
        assert!(
            !reserved.is_empty() && reserved.iter().all(|(bytes, charge)| bytes == charge),
            "every reservation its charge: {reserved:?}"
        );
        assert!(
            reserved.iter().all(|(_, charge)| *charge > f),
            "in the held window below t: max(f, d) > f ({f}): {reserved:?}"
        );
        drop(state);
        drop(release);
        wait_until(&lane, |state| !decoding(state));
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let five = decodes.iter().find(|d| d.at == 5).expect("5 decoded");
        assert!(
            five.received > 0,
            "K-1: 5 decoded again, not kept: {five:?}"
        );
        assert_eq!(
            (five.kept, five.kept_times),
            (0, 0),
            "nothing kept: {five:?}"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R54 (C-5): a step inside the window keeps it converting.
    /// Amendment R57: only below the new t, nearest first. The reader is
    /// held before 17 (19, 18 done; 17 in flight); a step to 14 (a jump of
    /// 5) is posted. 17 finishes and stays held; 14 is converted, then 13
    /// down to 4; 15 and 16, above the new t, are never converted: the
    /// reader drops them at its next decode, and their K-1 charges stay
    /// until it has. No decoded frame and no seek after the refill.
    #[test]
    fn a_step_inside_the_window_keeps_it_converting() {
        let (_workload, document, lane, frames, thread) = r53_preview();
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((17, held));
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(19)),
            stamp(1, 2),
        )));
        shown_at(&frames, 19);
        wait_until(&lane, |state| decoding_at(state, 17));
        let source = (lane.lock().readers.slots.first())
            .expect("a reader")
            .key
            .clone();
        let seeks = lane.counters().stats.reader_seeks;
        let (version, (before, _)) = {
            let state = lane.lock();
            (state.readers.version(), state.readers.live())
        };
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(14)),
            stamp(1, 3),
        )));
        let deadline = Instant::now() + Duration::from_secs(60);
        while lane.lock().readers.version() == version {
            assert!(Instant::now() < deadline, "the step was never posted");
            std::thread::sleep(Duration::from_millis(1));
        }
        let (after, _) = lane.lock().readers.live();
        assert_eq!(after, before, "K-1: 15 and 16 stay charged while kept");
        drop(release);
        let shown = shown_at(&frames, 14);
        assert_eq!(
            shown.texture.rgba[..],
            reference(&document, 14).0[..],
            "C-5 at 14"
        );
        let mut window: Vec<i64> = (4..=14).collect();
        window.extend([17, 18, 19]);
        wait_until(&lane, |state| {
            let ring = state.readers.ring_times(&source);
            window.iter().all(|t| ring.contains(t)) && !decoding(state)
        });
        assert_eq!(lane.counters().stats.reader_seeks, seeks, "no seek");
        let decodes = lane.decodes.lock().expect("decodes").clone();
        let order: Vec<i64> = decodes.iter().map(|d| d.at).collect();
        let mut expected = vec![19, 18, 17, 14];
        expected.extend((4..=13).rev());
        assert_eq!(order, expected, "{decodes:?}");
        for d in &decodes[1..] {
            assert_eq!((d.converted, d.received, d.seeks), (1, 0, 0), "{d:?}");
        }
        let ring = lane.lock().readers.ring_times(&source);
        assert!(!ring.contains(&15) && !ring.contains(&16), "{ring:?}");
        // After 17 the decoder kept 4..=16 (13 frames); after 14, 4..=13.
        let kept = |at: i64| decodes.iter().find(|d| d.at == at).map_or(0, |d| d.kept);
        assert_eq!(kept(14) * 13, kept(17) * 10, "15 and 16 dropped");
        lane.shut_down();
        join_within(thread);
    }

    /// Review B S3's sources: an encoded 30-frame 160×90 H.264 source with
    /// `filter`'s pixels, tagged by `vf` and in `pixel_format`.
    fn c5_source(
        filter: &str,
        vf: &str,
        pixel_format: &str,
        id: u64,
    ) -> (
        crate::test_support::GeneratedMedia,
        kinewright_core::MediaAsset,
    ) {
        let input = format!("{filter}=size=160x90:rate=30");
        let args = [
            "-f",
            "lavfi",
            "-i",
            &input,
            "-frames:v",
            "30",
            "-vf",
            vf,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            pixel_format,
            "-g",
            "30",
        ];
        let media = crate::test_support::GeneratedMedia::ffmpeg("pf1-c5", &args, "mp4");
        let asset = crate::decode::probe_path(media.path(), kinewright_core::AssetId(id));
        (media, asset.expect("the C-5 source probes"))
    }

    /// Review B S3: a 160×90 document whose seven layers all show — three
    /// video sources on three accepted colour branches (Rec.709 limited
    /// 8-bit, full-range 8-bit, limited 10-bit; each under the D65
    /// assumption) and an sRGB-tagged PNG still (`SrgbFull`), a push and a
    /// crossfade, Screen / Multiply / Overlay, opacity and transforms, a
    /// managed `creative_look` and a legacy `cube_lut`, a solid, a title
    /// and an adjustment.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn c5_document(
        directory: &TempDirectory,
    ) -> (
        Arc<Document>,
        Arc<LutLibrary>,
        Vec<crate::test_support::GeneratedMedia>,
    ) {
        use kinewright_core::{
            BlendMode, ClipContent, ColorBitDepth, ColorRange, ColorTransfer, LutAssetId,
            ParamValue, SolidColor, Title, TitlePosition, Track, TrackId, TrackKind,
        };

        use crate::mo2_fixtures::{clip, effect, with_transition};
        let tag = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709";
        let limited = c5_source("testsrc2", &format!("{tag}:range=limited"), "yuv420p", 1);
        let full = c5_source("smptebars", &format!("{tag}:range=full"), "yuv420p", 2);
        let ten = c5_source(
            "gradients",
            &format!("{tag}:range=limited"),
            "yuv420p10le",
            3,
        );
        let still_path = directory.path("srgb.png");
        crate::test_support::run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=80x45:rate=1:duration=1",
                "-frames:v",
                "1",
                "-vf",
                "setparams=color_primaries=bt709:color_trc=iec61966-2-1",
                "-c:v",
                "png",
            ],
            &still_path,
        );
        let still = crate::decode::probe_path(&still_path, kinewright_core::AssetId(4));
        let still = still.expect("the still probes");
        let descriptions = [&limited.1, &full.1, &ten.1, &still].map(|a| &a.color_description);
        assert_eq!(
            descriptions[0].range,
            ColorRange::Limited,
            "{descriptions:?}"
        );
        assert_eq!(descriptions[1].range, ColorRange::Full, "{descriptions:?}");
        assert_eq!(
            descriptions[2].bit_depth,
            ColorBitDepth::Ten,
            "{descriptions:?}"
        );
        assert_eq!(
            descriptions[3].transfer,
            ColorTransfer::Srgb,
            "{descriptions:?}"
        );
        for description in descriptions {
            let assumption = crate::render::d65_assumption(description);
            let profile = kinewright_core::classify_source_with_assumption(description, assumption);
            assert!(
                profile.is_ok(),
                "an accepted branch: {description:?} {profile:?}"
            );
        }

        // A managed LUT asset, and a legacy `.cube` on disk.
        let store = crate::lut_store::LutStore::for_project(&directory.path("c5.kinewright"))
            .expect("the store");
        let cube = |scale: [f64; 3]| {
            let rows = (0..8).map(|corner: u8| {
                let [r, g, b] = [corner & 1, corner >> 1 & 1, corner >> 2 & 1].map(f64::from);
                let rgb = [r * scale[0], g * scale[1] + 0.1, b * scale[2]];
                format!("{:.6} {:.6} {:.6}\n", rgb[0], rgb[1], rgb[2])
            });
            std::iter::once("LUT_3D_SIZE 2\n".to_owned())
                .chain(rows)
                .collect::<String>()
        };
        let look_path = directory.path("look.cube");
        std::fs::write(&look_path, cube([0.7, 0.8, 1.0])).expect("the look");
        let import = store
            .import_lut_asset(&look_path)
            .expect("the look imports");
        let lut_asset = import.into_lut_asset(LutAssetId(1));
        let (library, _) = LutLibrary::build(std::slice::from_ref(&lut_asset), Some(&store));
        assert_eq!(library.len(), 1, "the managed LUT is verified");
        let legacy_path = directory.path("legacy.cube");
        std::fs::write(&legacy_path, cube([1.0, 0.6, 0.8])).expect("the legacy LUT");

        let linear = crate::color_pipeline::LutInputEncoding::Linear.token();
        let look = effect(
            1,
            "creative_look",
            &[
                ("lut_asset_id", 1),
                ("mix_basis_points", 10_000),
                ("input_encoding_token", linear),
            ],
        );
        let mut legacy = effect(2, "cube_lut", &[("intensity_percent", 100)]);
        let legacy_text = ParamValue::Text(legacy_path.to_string_lossy().into_owned());
        legacy.parameters.insert("path".to_owned(), legacy_text);
        let pip = effect(3, "transform", &[("scale_percent", 50), ("x_percent", 25)]);
        let corner = [("scale_percent", 30), ("x_percent", -30), ("y_percent", 25)];
        let span = |mut clip: kinewright_core::Clip, asset, source, len, start| {
            (clip.asset, clip.timeline_start) = (asset, TimeCode(start));
            clip.source_range = TimeCode(source)..TimeCode(source + len);
            clip
        };
        let media = |id, blend, effects| clip(id, ClipContent::Media, blend, effects);
        let base = span(
            media(1, BlendMode::Normal, vec![look]),
            limited.1.id,
            2,
            24,
            0,
        );
        let pushed = span(media(2, BlendMode::Screen, vec![pip]), full.1.id, 0, 20, 4);
        let opacity = effect(4, "opacity", &[("percent", 70)]);
        let multiplied = media(3, BlendMode::Multiply, vec![opacity, legacy]);
        let multiplied = span(multiplied, ten.1.id, 5, 24, 0);
        let freeze = ClipContent::Freeze(kinewright_core::FreezeFrame {
            source_frame: TimeCode::ZERO,
        });
        let pinned = clip(
            4,
            freeze,
            BlendMode::Normal,
            vec![effect(5, "transform", &corner)],
        );
        let pinned = span(pinned, still.id, 0, 24, 0);
        let solid = ClipContent::Solid(SolidColor {
            r: 0xF0,
            g: 0x90,
            b: 0x30,
        });
        let solid = clip(
            5,
            solid,
            BlendMode::Overlay,
            vec![effect(6, "opacity", &[("percent", 50)])],
        );
        let solid = span(solid, kinewright_core::AssetId::default(), 0, 24, 0);
        let title = ClipContent::Title(Title {
            text: "C-5".into(),
            position: TitlePosition::Center,
            ..Title::default()
        });
        let title = span(
            clip(6, title, BlendMode::Normal, Vec::new()),
            kinewright_core::AssetId::default(),
            0,
            22,
            2,
        );
        let saturation = effect(7, "primary_correction", &[("saturation_percent", 40)]);
        let adjustment = clip(
            7,
            ClipContent::Adjustment,
            BlendMode::Normal,
            vec![saturation],
        );
        let adjustment = span(adjustment, kinewright_core::AssetId::default(), 0, 24, 0);
        let clips = [
            base,
            with_transition(pushed, "push_left", 8),
            multiplied,
            pinned,
            solid,
            with_transition(title, "crossfade", 6),
            adjustment,
        ];
        let document = Document {
            resolution: (160, 90),
            duration: TimeCode(24),
            tracks: (1..)
                .zip(clips)
                .map(|(id, clip)| Track {
                    id: TrackId(id),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip],
                })
                .collect(),
            media_pool: vec![limited.1, full.1, ten.1, still],
            lut_assets: vec![lut_asset],
            ..Document::default()
        };
        document.validate().expect("the C-5 document is valid");
        (
            Arc::new(document),
            Arc::new(library),
            vec![limited.0, full.0, ten.0],
        )
    }

    /// Review B S3 / C-5: over visible multilayer frames — every layer
    /// changes the image (removing any one of the seven changes the bytes)
    /// — frames the readers supply composite to the synchronous renderer's
    /// bytes, paused and at playback horizon, inside and after both
    /// transitions and on a jump back; no K-3 fallback, and the preview's
    /// synchronous renderer decodes nothing.
    #[test]
    fn scheduled_multilayer_frames_match_the_synchronous_renderer() {
        let directory = TempDirectory::new("pf1-c5");
        let (document, lut, _media) = c5_document(&directory);
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let mut reference = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        reference.set_lut_library(Arc::clone(&lut));
        let mut synchronous = |document: &Document, at: i64| {
            let strategy = DecodeStrategy::Seek;
            let frame = reference.render_live(document, TimeCode(at), resolution, scale, strategy);
            frame.expect("the reference").rgba.to_vec()
        };
        // Visible: at 8 the push is half way and the crossfade complete.
        let full = synchronous(&document, 8);
        for track in 0..document.tracks.len() {
            let mut without = (*document).clone();
            without.tracks.remove(track);
            assert_ne!(synchronous(&without, 8), full, "track {track} is hidden");
            // Every effect shows too (both LUTs, opacity, transforms, grade).
            for index in 0..document.tracks[track].clips[0].effects.len() {
                let mut without = (*document).clone();
                without.tracks[track].clips[0].effects.remove(index);
                let shown = synchronous(&without, 8);
                assert_ne!(shown, full, "track {track}'s effect {index} is inert");
            }
        }
        // And both transitions, mid-way (5: the push; 4: the crossfade).
        for (track, at) in [(1, 5), (5, 4)] {
            let mut cut = (*document).clone();
            cut.tracks[track].clips[0].transition_in = None;
            let shown = synchronous(&cut, at);
            assert_ne!(
                shown,
                synchronous(&document, at),
                "track {track}'s transition"
            );
        }
        let lane = Arc::new(Lane::with_budget(20, FRAME_CACHE_BYTE_BUDGET));
        let (mut preview, frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        let scene = |at| {
            let mut job = job(&document, JobKind::Paused(TimeCode(at)), stamp(1, 1));
            job.scene.lut = Arc::clone(&lut);
            job
        };
        for at in [0, 4, 5, 8, 12, 23, 3] {
            preview.run_paused(&scene(at), 0);
            assert!(preview.lane.take_failures().is_empty(), "frame {at}");
            let shown = frames.try_recv().expect("published");
            assert_eq!(
                *shown.texture.rgba,
                synchronous(&document, at),
                "paused {at}"
            );
        }
        for at in [6, 7, 9, 10, 16] {
            let job = scene(at);
            let wait = FrameWait {
                version: lane.lock().version,
                playback: Some(Instant::now() + Duration::from_secs(60)),
                paused: None,
                since: Instant::now(),
            };
            let shown = preview.render_monitor(&job.scene, TimeCode(at), &wait);
            let Ok(Some(shown)) = shown else {
                panic!("frame {at} did not render");
            };
            assert_eq!(*shown.rgba, synchronous(&document, at), "playback {at}");
        }
        assert_eq!(lane.lock().fallbacks, [0, 0, 0], "no K-3 fallback");
        assert!(
            !lane.lock().readers.slots.is_empty(),
            "readers decoded them"
        );
        let decoded = preview.renderer.has_sources();
        assert!(!decoded, "the synchronous renderer opened no decoder");
    }

    /// H-2 (S2b-1): an idle reader retires at the injected quiescence
    /// deadline, closing its decoder.
    #[test]
    fn idle_readers_retire_at_the_quiescence_deadline() {
        let (document, _workload) = cut_document();
        let (mut preview, _frames) = test_preview(Arc::new(SharedClock::new()));
        preview.lane.freeze_reader_clock();
        preview.run_paused(
            &job(&document, JobKind::Paused(TimeCode(0)), stamp(1, 1)),
            0,
        );
        let lane = Arc::clone(&preview.lane);
        // R37: source 0's two layers (0 and 14) are two regions.
        assert_eq!(lane.lock().readers.slots.len(), 3, "one reader per region");
        lane.advance_reader_clock(crate::sched::QUIESCENCE);
        wait_until(&lane, |state| state.readers.slots.is_empty());
        let rings = lane.lock().readers.ring_bytes();
        // Source 0 at 0 and 14 (two layers), source 1 at 7.
        assert_eq!(rings.0, 3, "retirement keeps the frames");
    }

    /// R79-0: real wall-clock expiry retires idle readers without a post
    /// or an injected clock advance. The timeout also bounds the mutant.
    #[test]
    #[cfg_attr(
        not(feature = "slow-tests"),
        ignore = "slow tier: cargo test --features slow-tests"
    )]
    fn idle_readers_retire_after_natural_quiescence() {
        let (document, _workload) = cut_document();
        let (mut preview, _frames) = test_preview_on(
            Arc::new(Lane::with_parallelism(3)),
            Arc::new(SharedClock::new()),
        );
        preview.run_paused(
            &job(&document, JobKind::Paused(TimeCode(0)), stamp(1, 1)),
            0,
        );
        let lane = Arc::clone(&preview.lane);
        assert!(lane.reader_clock.lock().expect("reader clock").is_none());
        assert_eq!(*lane.skew.lock().expect("skew"), Duration::ZERO);
        assert_eq!(lane.open_decoders(|_| true), 3, "real decoders opened");
        let deadline = Instant::now() + crate::sched::QUIESCENCE + Duration::from_secs(5);
        let mut state = lane.lock();
        assert_eq!(state.readers.slots.len(), 3, "real readers started");
        while !state.readers.slots.is_empty() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .expect("natural QUIESCENCE expiry did not retire idle readers");
            state = state.wait_timeout(&lane.ready, left);
        }
        drop(state);
        assert_eq!(lane.open_decoders(|_| true), 0, "expiry closed decoders");
        drop(preview);
        assert_eq!(lane.counters().stats.shutdown_detached_readers, 0);
    }

    /// Review A F3 (M58), on the real condvar: at P = 3, A holds every
    /// permit; B then C queue for one each. A exits and notifies; C wakes
    /// first, sees B at the head and sleeps again; only then does B wake and
    /// take one. B's grant must wake C: two permits are free, and nothing
    /// else notifies `Permits`.
    #[test]
    fn a_grant_wakes_the_next_ticket() {
        let lane = Arc::new(Lane::with_parallelism(3));
        lane.permits_change(|book| {
            book.enqueue(0, 3);
            assert_eq!(book.poll(0), Poll::Granted(3));
        });
        let polls = |lane: &Lane, id| lane.book().polls.get(&id).copied().unwrap_or(0);
        let until = |what: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !what() {
                assert!(Instant::now() < deadline, "the barrier was never reached");
                thread::yield_now();
            }
        };
        let weak = Arc::downgrade(&lane);
        let barrier: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |id| {
            // B waits, unlocked, until C has woken and polled again.
            if let Some(lane) = weak.upgrade().filter(|_| id == 1) {
                until(&|| polls(&lane, 2) >= 2);
            }
        });
        *lane.woke.lock().expect("woke") = Some(barrier);
        let acquire = |id| {
            let (lane, (granted, grant)) = (Arc::clone(&lane), bounded(1));
            thread::spawn(move || granted.send(lane.acquire(id, 1, None)));
            grant
        };
        let b = acquire(1);
        until(&|| polls(&lane, 1) >= 1);
        let c = acquire(2);
        until(&|| polls(&lane, 2) >= 1);
        lane.permits_change(|book| book.forget(0));
        assert_eq!(b.recv_timeout(Duration::from_secs(60)), Ok(Some(1)));
        let granted = c.recv_timeout(Duration::from_secs(10));
        lane.permits_change(|book| book.shutdown = true);
        assert_eq!(granted, Ok(Some(1)), "C slept through B's grant (M58)");
        assert!(polls(&lane, 2) >= 3, "C woke first, then at B's grant");
    }

    /// Review A F1 (idle): a cache clear after a paused frame completed
    /// invalidates its demand, so the readers are owed nothing and retire
    /// at the injected quiescence deadline, releasing their permits.
    #[test]
    fn a_cleared_idle_reader_still_retires() {
        let (document, _workload) = cut_document();
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        let paused = job(&document, JobKind::Paused(TimeCode(0)), stamp(1, 1));
        preview.lane.freeze_reader_clock();
        preview.run_paused(&paused, 0);
        assert!(frames.try_recv().is_ok(), "the paused frame");
        let lane = Arc::clone(&preview.lane);
        assert_eq!(lane.lock().readers.slots.len(), 3);
        let (clear, response) = clear_job();
        assert!(lane.try_push(clear));
        let work = preview.next_work(false).expect("the clear");
        preview.execute(work);
        assert!(one_reply(&response).is_ok());
        assert_eq!(lane.lock().readers.ring_bytes(), (0, 0), "cleared");
        lane.advance_reader_clock(crate::sched::QUIESCENCE);
        wait_until(&lane, |state| state.readers.slots.is_empty());
        assert_eq!(lane.permits_in_use(), 0, "no permits kept");
        assert_eq!(lane.lock().readers.live().0, 0, "no bytes kept");
    }

    /// Review A F1 (hang): a paused wait for sources 0 and 1; source 0's
    /// frames arrive and its readers retire; a cache clear suspends the
    /// wait. The active job's frames stay, so once source 1's decode lands
    /// the frame publishes (clearing them left no reader to re-decode it).
    #[test]
    fn a_clear_during_a_paused_wait_keeps_its_frames() {
        let (document, _workload) = cut_document();
        let lane = Arc::new(Lane::default());
        let (release, held) = bounded::<()>(0);
        // Frame 0: source 0 at 0 and 14, source 1 at 7 (held).
        *lane.hold_at.lock().expect("hold") = Some((7, held));
        let (gate, frames, thread) = gated_preview(&lane);
        drop(gate);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        wait_until(&lane, |state| state.readers.ring_bytes().0 == 2);
        *lane.skew.lock().expect("skew") = crate::sched::QUIESCENCE;
        lane.work.notify_all();
        wait_until(&lane, |state| state.readers.slots.len() == 1);
        let (clear, response) = clear_job();
        assert!(lane.try_push(clear));
        let cleared = response.recv_timeout(Duration::from_secs(60));
        assert!(cleared.expect("the clear ran").is_ok());
        assert_eq!(
            lane.lock().readers.ring_bytes().0,
            2,
            "the wait's frames stay"
        );
        drop(release);
        let shown = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(shown.expect("the paused frame").at, TimeCode(0));
        lane.shut_down();
        join_within(thread);
    }

    /// R38 (review B F3): the reader-limit merge is counted end to end. At
    /// P = 2, cut frame 0 needs source 0 at 0 and 14 and source 1 at 7; the
    /// frame renders the synchronous bytes with one merge in the engine's
    /// `regions_merged`, and at P = 3 with none.
    #[test]
    fn a_reader_limit_merge_is_counted() {
        let (document, _workload) = cut_document();
        let expected = reference(&document, 0).0;
        for (parallelism, merges) in [(2, 1), (3, 0)] {
            let lane = Arc::new(Lane::with_parallelism(parallelism));
            let (mut preview, _frames) =
                test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
            let shown = render_paused(&mut preview, &document, 0);
            let Ok(Some(shown)) = shown else {
                panic!("P = {parallelism}: frame 0 did not render");
            };
            assert_eq!(*shown.rgba, expected, "C-5 at P = {parallelism}");
            assert_eq!(lane.lock().fallbacks, [0, 0, 0], "no K-3 fallback");
            let merged = lane.counters().stats.regions_merged;
            assert_eq!(merged, merges, "P = {parallelism}: merges counted");
        }
    }

    /// Amendment R41: fallback regions' merges, folds and rewinds reach the
    /// engine's stats. Played ahead for 8 frames at P = 2, the cut
    /// document's two same-source playheads share a reader, which rewinds as
    /// they advance (at most once per job per fallback region, each counted
    /// once or more); at P = 3 nothing merges and nothing rewinds, though
    /// the cuts' pre-roll folds past H-1's two readers per source.
    #[test]
    fn merged_rewinds_reach_the_engine_stats() {
        let (document, _workload) = cut_document();
        for parallelism in [2, 3] {
            let lane = Arc::new(Lane::with_parallelism(parallelism));
            let (mut preview, _frames) =
                test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
            for at in 0..8 {
                render_ahead(&mut preview, &document, at);
            }
            let stats = lane.counters().stats;
            let (merged, folded) = (stats.regions_merged, stats.regions_folded);
            let rewinds = stats.merged_rewinds;
            let counts =
                format!("P = {parallelism}: {merged} merged, {folded} folded, {rewinds} rewinds");
            assert!(folded > 0, "{counts}: the pre-roll folds are counted");
            if parallelism == 2 {
                assert!(rewinds > 0, "{counts}: rewinds counted");
                assert!(
                    rewinds <= merged + folded,
                    "{counts}: ≤ 1 per fallback region per job"
                );
            } else {
                assert_eq!((merged, rewinds), (0, 0), "{counts}: no merge, no rewind");
            }
        }
    }

    /// R38 D2: two documents whose managed look (the same `LutAssetId`)
    /// resolves to different lattices. A's paused wait suspends for an agent
    /// thumbnail of B, which binds B's library; A's frame is still A's
    /// synchronous render, not B's.
    #[test]
    fn a_suspended_wait_composites_with_its_own_lut() {
        use kinewright_core::LutAssetId;
        let (document, _workload) = cut_document();
        let directory = TempDirectory::new("pf1-r38-d2");
        let store = crate::lut_store::LutStore::for_project(&directory.path("d2.kinewright"))
            .expect("the store");
        let look = |name: &str, scale: [f64; 3]| {
            let rows = (0..8).map(|corner: u8| {
                let [r, g, b] = [corner & 1, corner >> 1 & 1, corner >> 2 & 1].map(f64::from);
                format!(
                    "{:.6} {:.6} {:.6}\n",
                    r * scale[0],
                    g * scale[1],
                    b * scale[2]
                )
            });
            let text: String = std::iter::once("LUT_3D_SIZE 2\n".to_owned())
                .chain(rows)
                .collect();
            let path = directory.path(name);
            std::fs::write(&path, text).expect("the look");
            let import = store.import_lut_asset(&path).expect("the look imports");
            let asset = import.into_lut_asset(LutAssetId(1));
            let (library, _) = LutLibrary::build(std::slice::from_ref(&asset), Some(&store));
            assert_eq!(library.len(), 1, "the managed LUT is verified");
            let mut looked = (*document).clone();
            let linear = crate::color_pipeline::LutInputEncoding::Linear.token();
            let effect = crate::mo2_fixtures::effect(
                1,
                "creative_look",
                &[
                    ("lut_asset_id", 1),
                    ("mix_basis_points", 10_000),
                    ("input_encoding_token", linear),
                ],
            );
            for clip in looked.tracks.iter_mut().flat_map(|track| &mut track.clips) {
                clip.effects.push(effect.clone());
            }
            looked.lut_assets = vec![asset];
            looked.validate().expect("the looked document is valid");
            (Arc::new(looked), Arc::new(library))
        };
        let (a, a_lut) = look("a.cube", [0.6, 0.9, 1.0]);
        let (b, b_lut) = look("b.cube", [1.0, 0.5, 0.7]);
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(a.resolution),
        };
        let resolution = scale.output_resolution(a.resolution);
        let reference = |library: &Arc<LutLibrary>| {
            let mut renderer = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
            renderer.set_lut_library(Arc::clone(library));
            let frame =
                renderer.render_live(&a, TimeCode(0), resolution, scale, DecodeStrategy::Seek);
            frame.expect("the reference").rgba.to_vec()
        };
        let expected = reference(&a_lut);
        assert_ne!(expected, reference(&b_lut), "not vacuous: the looks differ");

        let lane = Arc::new(Lane::default());
        let (release, held) = bounded::<()>(0);
        // Frame 0: source 0 at 0 and 14, source 1 at 7 (held).
        *lane.hold_at.lock().expect("hold") = Some((7, held));
        let (gate, frames, thread) = gated_preview(&lane);
        drop(gate);
        let mut paused = job(&a, JobKind::Paused(TimeCode(0)), stamp(1, 1));
        paused.scene.lut = Arc::clone(&a_lut);
        lane.post(Some(paused));
        wait_until(&lane, |state| state.readers.ring_bytes().0 == 2);
        let (reply, response) = bounded(1);
        let thumbnail = AgentJob {
            work: AgentWork::Thumbnail {
                inputs: None,
                legacy_media: kinewright_core::MediaSourceOrigin::new_project().legacy_media(),
                document: Arc::clone(&b),
                lut: Arc::clone(&b_lut),
                at: TimeCode(0),
                max_width: 64,
                reply,
            },
            cancel: Arc::default(),
        };
        assert!(lane.try_push(thumbnail));
        let thumbnail = response.recv_timeout(Duration::from_secs(60));
        assert!(thumbnail.expect("the thumbnail ran").is_ok());
        assert_eq!(lane.lock().readers.ring_bytes().0, 2, "A is still waiting");
        drop(release);
        let shown = frames.recv_timeout(Duration::from_secs(60));
        let shown = shown.expect("A's paused frame");
        assert_eq!(shown.at, TimeCode(0));
        assert!(
            *shown.texture.rgba == expected,
            "A composited with A's look"
        );
        lane.shut_down();
        join_within(thread);
    }

    /// G13 / I11 (S2b-2): four active sources at P = 20 hold 5 × 4 frame
    /// threads, never more than P; a synchronous decoder (a thumbnail) is
    /// outside the pool and completes while every permit is held.
    #[test]
    fn four_sources_share_the_permit_pool() {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let document = Arc::new(workload.0.clone());
        let lane = Arc::new(Lane::with_parallelism(20));
        let (gate, frames, thread) = gated_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(3)),
            stamp(1, 1),
        )));
        let four = |state: &LaneState| {
            let slots = &state.readers.slots;
            let decoding = slots
                .iter()
                .filter(|slot| matches!(slot.state, crate::sched::ReaderState::Decoding { .. }));
            decoding.count() == 4
        };
        wait_until(&lane, four);
        let threads: Vec<usize> = (lane.lock().readers.slots.iter())
            .map(|slot| slot.threads)
            .collect();
        assert_eq!(threads, [5, 5, 5, 5], "w = ⌊20 / 4⌋");
        assert_eq!(lane.permits_in_use(), 20, "G13: reader threads ≤ P");
        let (_, asset) = &workload.1[0];
        let thumbnail = crate::decode::thumbnail(&asset.path, asset.fps, TimeCode(3), 64);
        assert!(thumbnail.is_ok(), "a synchronous decoder waited on permits");
        drop(gate);
        let shown = frames
            .recv_timeout(Duration::from_secs(60))
            .expect("published");
        assert_eq!(shown.at, TimeCode(3));
        assert!(lane.take_failures().is_empty());
        lane.shut_down();
        join_within(thread);
        assert_eq!(
            lane.permits_in_use(),
            0,
            "the readers released every permit"
        );
    }

    /// H-5 / H-6 (S2b-2): a reader holding 16 of 20 permits while the plan
    /// widens to four sources leaves a newcomer short and others queued;
    /// shutdown wakes the queued readers, which exit while it still decodes.
    #[test]
    fn shutdown_wakes_the_readers_waiting_for_permits() {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let four = Arc::new(workload.0.clone());
        let mut one = workload.0.clone();
        one.tracks.truncate(1);
        let lane = Arc::new(Lane::with_parallelism(20));
        let (gate, _frames, thread) = gated_preview(&lane);
        lane.post(Some(job(
            &Arc::new(one),
            JobKind::Paused(TimeCode(3)),
            stamp(1, 1),
        )));
        wait_until(&lane, decoding);
        assert_eq!(lane.permits_in_use(), 16);
        lane.post(Some(job(&four, JobKind::Paused(TimeCode(3)), stamp(2, 2))));
        let queued = |state: &LaneState| -> Vec<u64> {
            let slots = state.readers.slots.iter();
            let waiting = slots.filter(|slot| slot.state == crate::sched::ReaderState::PermitWait);
            waiting.map(|slot| slot.id).collect()
        };
        // The newcomer's grant is in the book before its slot records it.
        let granted = |state: &LaneState| state.readers.slots.iter().any(|slot| slot.threads == 4);
        wait_until(&lane, |state| queued(state).len() == 2 && granted(state));
        let waiters = queued(&lane.lock());
        assert_eq!(lane.permits_in_use(), 20, "the newcomer is granted 4");
        lane.shut_down();
        // The queued readers exit while the two granted ones still decode
        // (gated): no permit was freed.
        wait_until(&lane, |state| {
            let slots = &state.readers.slots;
            !slots.iter().any(|slot| waiters.contains(&slot.id))
        });
        drop(gate);
        join_within(thread);
        assert!(lane.lock().readers.slots.is_empty());
        assert_eq!(lane.permits_in_use(), 0);
    }

    /// H-5 (S2b-2): on real threads, one source reads on 16 threads; when
    /// the plan widens to two, the wide reader closes (shrink) and the
    /// short newcomer closes (close-before-growth); fresh work reopens both
    /// on 10 + 10. Amendment R47 (CI run 36547988690): the wide reader is
    /// held decoding the widened job's frame, and a reader shrinks only
    /// while inactive, so the newcomer's ticket is granted the 4 free
    /// permits (short) whatever the threads' timing. Unheld, the wide
    /// reader could close before the newcomer polled, granting it all 10
    /// (no close follows); and a newcomer that went inactive before the
    /// wide reader's release grows only at its quiescence timer, where it
    /// may retire, so waiting for two slots could miss the state.
    #[test]
    fn a_widening_plan_rebalances_the_permits() {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let (mut one, mut two) = (workload.0.clone(), workload.0.clone());
        one.tracks.truncate(1);
        two.tracks.truncate(2);
        let (one, two) = (Arc::new(one), Arc::new(two));
        let lane = Arc::new(Lane::with_parallelism(20));
        lane.freeze_reader_clock();
        let (gate, frames, thread) = gated_preview(&lane);
        *lane.gate.lock().expect("gate") = None;
        drop(gate);
        let threads = |lane: &Lane| -> Vec<usize> {
            let mut threads: Vec<usize> = (lane.lock().readers.slots.iter())
                .map(|slot| slot.threads)
                .collect();
            threads.sort_unstable();
            threads
        };
        let show = |document: &Arc<Document>, at: i64, seq: u64| {
            let paused = JobKind::Paused(TimeCode(at));
            lane.post(Some(job(document, paused, stamp(1, seq))));
            let shown = frames.recv_timeout(Duration::from_secs(60));
            assert_eq!(shown.expect("published").at, TimeCode(at));
        };
        show(&one, 3, 1);
        assert_eq!((threads(&lane), lane.permits_in_use()), (vec![16], 16));
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((4, held));
        lane.post(Some(job(&two, JobKind::Paused(TimeCode(4)), stamp(1, 2))));
        wait_until(&lane, |state| {
            let slots = &state.readers.slots;
            slots.len() == 2 && slots.iter().any(|slot| slot.threads == 4)
        });
        assert_eq!(threads(&lane), vec![4, 16], "the newcomer is short");
        drop(release);
        let shown = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(shown.expect("published").at, TimeCode(4));
        // Both close: the wide one to shrink, the short one before growth.
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.threads == 0)
        });
        assert_eq!(lane.permits_in_use(), 0, "both closed and released");
        show(&two, 5, 3);
        assert_eq!((threads(&lane), lane.permits_in_use()), (vec![10, 10], 20));
        assert!(lane.take_failures().is_empty());
        lane.shut_down();
        join_within(thread);
    }

    /// A playback-horizon render of `at` on the test thread (lookahead on).
    fn render_ahead(preview: &mut Preview, document: &Arc<Document>, at: i64) -> FrameTexture {
        let scene = job(document, JobKind::Paused(TimeCode(at)), stamp(1, 1)).scene;
        let wait = FrameWait {
            version: preview.lane.lock().version,
            playback: Some(Instant::now() + Duration::from_secs(60)),
            paused: None,
            since: Instant::now(),
        };
        let rendered = preview.render_monitor(&scene, TimeCode(at), &wait);
        let Ok(Some(frame)) = rendered else {
            panic!("frame {at} did not render");
        };
        frame
    }

    /// The synchronous renderer's bytes for `at` (C-5's reference), and f.
    fn reference(document: &Document, at: i64) -> (Vec<u8>, usize) {
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let demand = reader_demand(
            document,
            TimeCode(at),
            resolution,
            scale,
            0,
            &mut FrameSizes::default(),
        )
        .expect("the demand");
        assert_eq!(demand.generated, 0, "no generated rasters here");
        let f = demand
            .sources
            .values()
            .map(|(spec, _)| spec.frame_bytes)
            .max();
        let mut renderer = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
        let frame = renderer.render_live(
            document,
            TimeCode(at),
            resolution,
            scale,
            DecodeStrategy::Seek,
        );
        (
            frame.expect("reference").rgba.to_vec(),
            f.expect("a source"),
        )
    }

    /// I12 / C-5 (S2b-3): with C a few frames, playback-horizon renders
    /// over cuts keep live bytes ≤ C, render the synchronous bytes, and every
    /// reservation returns when the preview goes.
    #[test]
    fn scheduler_live_bytes_stay_within_c() {
        let (document, _workload) = cut_document();
        let f = reference(&document, 0).1;
        // C − H = 5 f: one required set (3 f) plus about two lookahead.
        let budget = 8 * f;
        let lane = Arc::new(Lane::with_budget(20, budget));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        for at in [0, 1, 2, 3, 8, 9, 10, 11, 25, 26, 4] {
            let shown = render_ahead(&mut preview, &document, at);
            assert_eq!(*shown.rgba, reference(&document, at).0, "C-5: frame {at}");
            let (live, peak) = lane.lock().readers.live();
            assert!(live <= budget && peak <= budget, "I12: {peak} > {budget}");
        }
        assert_eq!(lane.lock().fallbacks, [0, 0, 0], "no K-3 fallback");
        // Not vacuous: lookahead runs past the required set, within C.
        wait_until(&lane, |state| state.readers.live().0 > 3 * f);
        assert!(lane.lock().readers.live().1 <= budget, "I12");
        drop(preview);
        assert_eq!(lane.lock().readers.live().0, 0, "K-1: a reservation leaked");
    }

    /// K-2 / K-5 (S2b-3): a job whose required set does not fit beside the
    /// last job's lookahead drains: the farthest unpinned lookahead goes,
    /// no new lookahead starts, and the set is admitted within C.
    #[test]
    fn admission_drains_lookahead_to_fit_the_required_set() {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let (mut one, mut three) = (workload.0.clone(), workload.0.clone());
        one.tracks.truncate(1);
        three.tracks.truncate(3);
        let (one, three) = (Arc::new(one), Arc::new(three));
        let f = reference(&one, 3).1;
        // C − H = 2.5 f: one lookahead frame fits beside source 0's frame.
        let budget = 7 * f / 2;
        let lane = Arc::new(Lane::with_budget(20, budget));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        render_ahead(&mut preview, &one, 3);
        let key = lane.lock().readers.slots[0].key.clone();
        let times = |state: &LaneState| -> Vec<i64> { state.readers.ring_times(&key) };
        wait_until(&lane, |state| times(state) == [3, 4] && !decoding(state));
        let shown = render_ahead(&mut preview, &three, 3);
        assert_eq!(*shown.rgba, reference(&three, 3).0, "C-5");
        let state = lane.lock();
        assert_eq!(times(&state), [3], "the lookahead was evicted for the set");
        assert!(state.readers.live().1 <= budget, "I12");
        drop(state);
        let starved = lane.counters().stats.lookahead_starved;
        assert!(starved > 0, "lookahead_starved counts the refusals");
    }

    /// K-2 / K-1 (S2b-3): a drain stops the lookahead decode in flight, and
    /// a job whose frame is resolved still waits for its titles' G: once
    /// admitted, live bytes are exactly the ring and the title rasters.
    /// The stop then lapses: the reader decodes the next job's frame
    /// (S2b-4; a watchdog fails a livelock).
    #[test]
    fn a_drain_stops_lookahead_and_holds_the_render_for_its_titles() {
        let (done, finished) = bounded(1);
        thread::spawn(move || {
            drain_then_decode();
            let _ = done.send(());
        });
        let watchdog = finished.recv_timeout(Duration::from_secs(120));
        assert_eq!(watchdog, Ok(()), "the drain run hung or failed");
    }

    fn drain_then_decode() {
        let workload = crate::perf_fixtures::titled((160, 90), 30, 2);
        let mut one = workload.0.clone();
        one.tracks.truncate(1);
        let (one, titled) = (Arc::new(one), Arc::new(workload.0.clone()));
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(titled.resolution),
        };
        let size = scale.output_resolution(titled.resolution);
        let demand = reader_demand(
            &titled,
            TimeCode(3),
            size,
            scale,
            0,
            &mut FrameSizes::default(),
        )
        .expect("the demand");
        let f = (demand.sources.values())
            .map(|(spec, _)| spec.frame_bytes)
            .max();
        let (f, g) = (f.expect("a source"), demand.generated);
        assert!(g > f, "two title rasters outweigh a frame: {g} vs {f}");
        // One lookahead frame fits beside frame 3 (C − H ≥ 2f); with it in
        // flight the titles do not (2f + G > C), without it they do.
        let budget = (3 * f).max(f + g);
        let lane = Arc::new(Lane::with_budget(20, budget));
        let (gate, gated) = bounded(0);
        *lane.gate.lock().expect("gate") = Some(gated);
        let feeder = {
            let lane = Arc::clone(&lane);
            thread::spawn(move || {
                gate.send(()).expect("frame 3 decodes");
                // Draining notifies no one: poll it (60 s is a hang).
                let deadline = Instant::now() + Duration::from_secs(60);
                while !lane.lock().readers.draining() {
                    assert!(Instant::now() < deadline, "the titled job never drained");
                    thread::yield_now();
                }
                drop(gate); // frame 4, stopped, proceeds
            })
        };
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        render_ahead(&mut preview, &one, 3);
        wait_until(&lane, decoding);
        render_ahead(&mut preview, &titled, 3);
        feeder.join().expect("the feeder");
        wait_until(&lane, |state| !decoding(state));
        assert!(
            lane.cancelled.load(Ordering::Acquire) >= 1,
            "K-2: the lookahead stopped"
        );
        let key = lane.lock().readers.slots[0].key.clone();
        let state = lane.lock();
        let ring = state.readers.ring_times(&key).len() * f;
        let (live, peak) = state.readers.live();
        drop(state);
        assert_eq!(
            live,
            ring + preview.renderer.title_bytes(),
            "K-1: G was reserved"
        );
        assert!(peak <= budget, "I12");
        render_ahead(&mut preview, &one, 20);
    }

    /// I15 (S2b-4, H-8): a seeded stress on real threads, 10,000 sequences
    /// over eight (P, C) lanes: P ∈ {1, 2, 3, 20}, C from 2.5 frames to
    /// 224 MiB. A sequence is one to four events (paused, playback and
    /// empty posts over one to four sources and the cut document, an agent
    /// push, a quiescence tick); every eighth ends in a paused post that
    /// must publish. After each: peak live bytes ≤ C (I12), readers ≤ R,
    /// permits ≤ P (I11). Shutdown returns every reservation, permit and reader. A
    /// watchdog fails a hang.
    #[test]
    fn the_scheduler_survives_a_seeded_stress_on_real_threads() {
        let (done, finished) = bounded(1);
        thread::spawn(move || {
            stress(10_000);
            let _ = done.send(());
        });
        let watchdog = finished.recv_timeout(Duration::from_secs(600));
        assert_eq!(watchdog, Ok(()), "the stress run hung or failed");
    }

    fn stress(sequences: u64) {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let mut documents: Vec<Arc<Document>> = (1..=4)
            .map(|tracks| {
                let mut document = workload.0.clone();
                document.tracks.truncate(tracks);
                Arc::new(document)
            })
            .collect();
        let (cut, _cut_media) = cut_document();
        documents.push(cut);
        let f = reference(&documents[0], 0).1;
        let c = FRAME_CACHE_BYTE_BUDGET;
        let lanes = [(1, 5 * f / 2), (2, 4 * f), (3, 8 * f), (20, 5 * f / 2)];
        let lanes = lanes
            .into_iter()
            .chain([(20, 4 * f), (20, 8 * f), (2, c), (20, c)]);
        for (seed, (parallelism, budget)) in (1u64..).zip(lanes) {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut below = |bound: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let bound = u64::try_from(bound).expect("a bound");
                usize::try_from(state % bound).expect("below the bound")
            };
            let lane = Arc::new(Lane::with_budget(parallelism, budget));
            let (gate, frames, thread) = gated_preview(&lane);
            *lane.gate.lock().expect("gate") = None;
            drop(gate);
            let (mut seq, mut clears) = (0, false);
            for sequence in 0..sequences / 8 {
                let mut post = |kind: Option<JobKind>, document: &Arc<Document>| {
                    seq += 1;
                    lane.post(kind.map(|kind| job(document, kind, stamp(seed, seq))));
                    stamp(seed, seq)
                };
                for _ in 0..=below(4) {
                    let document = &documents[below(documents.len())];
                    let at = TimeCode(i64::try_from(below(28)).expect("a time"));
                    match below(6) {
                        0 => post(Some(JobKind::Paused(at)), document),
                        1 | 2 => post(Some(JobKind::Playback { from: at }), document),
                        3 => post(None, document),
                        4 => {
                            // Review A S2: every other agent job clears.
                            clears = !clears;
                            let job = if clears { clear_job().0 } else { stats_job().0 };
                            let _ = lane.try_push(job);
                            continue;
                        }
                        _ => {
                            *lane.skew.lock().expect("skew") += crate::sched::QUIESCENCE;
                            lane.work.notify_all();
                            continue;
                        }
                    };
                }
                if sequence % 8 == 7 {
                    // Liveness: a paused post publishes (H-2/H-3, K-2).
                    let document = &documents[below(documents.len())];
                    let at = TimeCode(i64::try_from(below(28)).expect("a time"));
                    let stamped = post(Some(JobKind::Paused(at)), document);
                    let deadline = Instant::now() + Duration::from_secs(60);
                    while frames.recv_deadline(deadline).map(|shown| shown.stamp) != Ok(stamped) {
                        assert!(
                            Instant::now() < deadline,
                            "seed {seed} {sequence}: no frame"
                        );
                    }
                }
                let (peak, slots) = {
                    let state = lane.lock();
                    (state.readers.live().1, state.readers.slots.len())
                };
                assert!(peak <= budget, "I12: seed {seed}: {peak} > {budget}");
                assert!(slots <= crate::sched::reader_limit(parallelism), "R");
                assert!(lane.permits_in_use() <= parallelism, "I11: permits over P");
            }
            lane.shut_down();
            join_within(thread);
            assert!(lane.lock().readers.slots.is_empty(), "a reader outlived");
            assert_eq!(lane.lock().readers.live().0, 0, "K-1: a reservation leaked");
            assert_eq!(lane.permits_in_use(), 0, "a permit leaked");
        }
    }

    /// H-4 (S2b-3): the drop guard asserts it never releases under `Sched`
    /// (without the assertion it would deadlock: a watchdog fails that).
    #[test]
    #[cfg(debug_assertions)]
    fn a_release_under_sched_panics() {
        let (done, finished) = bounded(1);
        thread::spawn(move || {
            let lane = Arc::new(Lane::default());
            let hold = Hold::adopt(&lane, 1);
            let state = lane.lock();
            let released = std::panic::AssertUnwindSafe(|| drop(hold));
            let panicked = std::panic::catch_unwind(released).is_err();
            drop(state);
            let _ = done.send(panicked);
        });
        let panicked = finished.recv_timeout(Duration::from_secs(10));
        assert_eq!(panicked, Ok(true), "H-4: a release under Sched must panic");
    }

    /// K-1 (S2b-3): the renderer keeps only the rasters of the job it just
    /// rendered, so the titles' reservation shrinks to that job's G.
    #[test]
    fn title_rasters_are_trimmed_to_the_job() {
        let two = crate::perf_fixtures::titled((160, 90), 30, 2);
        let mut one = two.0.clone();
        one.tracks.truncate(2);
        let (one, two) = (Arc::new(one), Arc::new(two.0.clone()));
        let lane = Arc::new(Lane::with_parallelism(20));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        render_ahead(&mut preview, &two, 3);
        let both = preview.renderer.title_bytes();
        render_ahead(&mut preview, &one, 3);
        let kept = preview.renderer.title_bytes();
        assert!(
            0 < kept && kept < both,
            "one raster of two is kept: {kept} of {both}"
        );
    }

    /// A paused render of `at` on the test thread (no lookahead).
    fn render_paused(
        preview: &mut Preview,
        document: &Arc<Document>,
        at: i64,
    ) -> Result<Option<FrameTexture>, Halt> {
        let scene = job(document, JobKind::Paused(TimeCode(at)), stamp(1, 1)).scene;
        let version = preview.lane.lock().version;
        let (playback, paused) = (None, None);
        let wait = FrameWait {
            version,
            playback,
            paused,
            since: Instant::now(),
        };
        preview.render_monitor(&scene, TimeCode(at), &wait)
    }

    /// Review B F1: f is measured from the file, never the asset's optional
    /// resolution. With it missing or wrong, every frame the readers hold
    /// is reserved at exactly its allocation (live bytes = ring bytes, each
    /// frame f) and the frame is the synchronous renderer's.
    #[test]
    fn reservations_measure_frames_not_metadata() {
        let (document, _workload) = cut_document();
        let (expected, f) = reference(&document, 0);
        for resolution in [None, Some((64, 36))] {
            let mut misdescribed = (*document).clone();
            for asset in &mut misdescribed.media_pool {
                asset.resolution = resolution;
            }
            misdescribed.validate().expect("the metadata is optional");
            let misdescribed = Arc::new(misdescribed);
            let lane = Arc::new(Lane::with_budget(20, FRAME_CACHE_BYTE_BUDGET));
            let (mut preview, _frames) =
                test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
            let shown = render_paused(&mut preview, &misdescribed, 0);
            let Ok(Some(shown)) = shown else {
                panic!("{resolution:?}: the frame did not render");
            };
            assert_eq!(*shown.rgba, expected, "C-5 with {resolution:?}");
            let state = lane.lock();
            let (count, bytes) = state.readers.ring_bytes();
            assert!(count > 0, "not vacuous: the readers hold frames");
            assert_eq!(bytes, count * f, "{resolution:?}: each frame is f");
            assert_eq!(state.readers.live().0, bytes, "{resolution:?}: K-1");
            drop(state);
            drop(preview);
            assert_eq!(lane.lock().readers.live().0, 0, "K-1: a reservation leaked");
        }
    }

    /// A paused render of `at` in the scene of `generation` (each
    /// `set_document` is a new generation).
    fn render_generation(
        preview: &mut Preview,
        document: &Arc<Document>,
        at: i64,
        generation: u64,
    ) -> FrameTexture {
        let mut scene = job(document, JobKind::Paused(TimeCode(at)), stamp(1, 1)).scene;
        scene.generation = generation;
        let version = preview.lane.lock().version;
        let (playback, paused) = (None, None);
        let wait = FrameWait {
            version,
            playback,
            paused,
            since: Instant::now(),
        };
        let Ok(Some(frame)) = preview.render_monitor(&scene, TimeCode(at), &wait) else {
            panic!("frame {at} of generation {generation} did not render");
        };
        frame
    }

    /// `document` with only the assets `keep` selects, and their clips.
    fn only(document: &Document, keep: impl Fn(u64) -> bool) -> Arc<Document> {
        let mut only = document.clone();
        only.media_pool.retain(|asset| keep(asset.id.0));
        for track in &mut only.tracks {
            track.clips.retain(|clip| keep(clip.asset.0));
        }
        let ends = (only.tracks.iter().flat_map(|track| &track.clips)).map(|clip| {
            clip.timeline_start.0 + clip.source_range.end.0 - clip.source_range.start.0
        });
        only.duration = TimeCode(ends.max().unwrap_or(0));
        only.validate().expect("a subset is valid");
        Arc::new(only)
    }

    /// Amendment R43 (RS-1) witnesses: `cuts` with source 1 at frame 0 and
    /// source 2 at frame 10, P = `parallelism`, its source-1 file, and a
    /// generation-2 job at frame 10 over the document without source 1.
    fn retirement_fixture(
        parallelism: usize,
    ) -> (
        crate::perf_fixtures::Workload,
        std::path::PathBuf,
        Arc<Lane>,
    ) {
        let workload = crate::perf_fixtures::cuts((160, 90), 30, 1, 2, 10);
        let path = source_path(&workload.0, 1);
        (
            workload,
            path,
            Arc::new(Lane::with_parallelism(parallelism)),
        )
    }

    fn source_path(document: &Document, id: u64) -> std::path::PathBuf {
        let asset = document.media_pool.iter().find(|asset| asset.id.0 == id);
        asset.expect("the source").path.clone()
    }

    fn without_source_one(document: &Arc<Document>, at: i64, generation: u64) -> TransportJob {
        let seq = generation;
        let kind = JobKind::Paused(TimeCode(at));
        let mut job = job(
            &only(document, |asset| asset != 1),
            kind,
            stamp(generation, seq),
        );
        job.scene.generation = generation;
        job
    }

    /// The reader decoding `at` (held there by a test).
    fn reader_at(lane: &Lane, at: i64) -> u64 {
        let state = lane.lock();
        let decoding = |slot: &&crate::sched::Slot<_>| matches!(slot.state, crate::sched::ReaderState::Decoding { at: time, .. } if time == at);
        let slot = state.readers.slots.iter().find(decoding);
        slot.expect("a reader decodes it").id
    }

    fn alive(lane: &Lane, id: u64) -> bool {
        lane.lock().readers.slots.iter().any(|slot| slot.id == id)
    }

    /// Amendment R43 (RS-1, note 1): a reader retired while held before its
    /// first open: the new document's frame renders at the deadline, the
    /// overrun counted, and once released the reader's open sees its flag
    /// and never touches the file (the seam, armed, is never entered).
    #[test]
    fn a_reader_retired_before_its_open_never_opens_the_file() {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) = retirement_fixture(2);
        let document = Arc::new(document);
        arm(&path, Mode::Interruptible);
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((0, held));
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        wait_until(&lane, decoding);
        let id = reader_at(&lane, 0);
        let posted = Instant::now();
        lane.post(Some(without_source_one(&document, 10, 2)));
        let frame = frames.recv_timeout(RETIRE_DEADLINE + Duration::from_secs(30));
        assert_eq!(frame.expect("the frame, at the deadline").at, TimeCode(10));
        assert!(
            posted.elapsed() >= RETIRE_DEADLINE,
            "it waited for the reader"
        );
        assert!(alive(&lane, id), "detached, still held");
        assert_eq!(lane.counters().stats.retire_overruns, 1);
        let cancelled = lane.cancelled.load(Ordering::Acquire);
        drop(release);
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.id != id)
        });
        assert_eq!(lane.cancelled.load(Ordering::Acquire), cancelled + 1);
        assert!(!entered(&path), "a retired reader's open read its file");
        disarm(&path);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R43 (RS-1): a reader held inside its open's IO (the seam)
    /// when its source is removed and the document drops it: its flag
    /// reaches the interrupt callback, which ends the open with
    /// `AVERROR_EXIT`; the reader exits and the new document renders.
    #[test]
    fn an_interrupt_ends_a_retired_readers_open() {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, exits, interrupts, wait_entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) = retirement_fixture(2);
        let document = Arc::new(document);
        arm(&path, Mode::Interruptible);
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        assert!(
            wait_entered(&path, Duration::from_secs(60)),
            "held in its open"
        );
        let id = reader_at(&lane, 0);
        // Amendment R47: the document drops the source; its file is
        // deleted only once the reader exits (Windows keeps an open file).
        lane.post(Some(without_source_one(&document, 10, 2)));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("the new document's frame").at, TimeCode(10));
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.id != id)
        });
        assert!(interrupts(&path) >= 1, "the callback saw the flag");
        assert!(exits(&path) >= 1, "the open failed with AVERROR_EXIT");
        std::fs::remove_file(&path).expect("the reader released its file");
        disarm(&path);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R47 (re-review R43 blocker 1): at P = `parallelism`,
    /// source 1's reader is stuck inside its open's IO (the seam ignores its
    /// flag, as a read blocked in the OS would) when a new document drops
    /// source 1. Its retirement ends at the deadline with the reader
    /// detached, keeping its slot and its permits (the book never exceeds
    /// P), so the frame it detains renders by K-3, counted as detained;
    /// so does the next document's, without a second wait. Once the IO
    /// returns, the interrupt ends the open, the reader exits with its
    /// permits and releases its file, and readers serve the next frame.
    fn stuck_retirement(parallelism: usize) {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, exits, release, wait_entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) =
            retirement_fixture(parallelism);
        let document = Arc::new(document);
        arm(&path, Mode::Stuck);
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        assert!(
            wait_entered(&path, Duration::from_secs(60)),
            "held in its open"
        );
        let id = reader_at(&lane, 0);
        assert_eq!(lane.book().held(id), parallelism, "it holds the pool");
        let posted = Instant::now();
        lane.post(Some(without_source_one(&document, 10, 2)));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("the frame, by K-3").at, TimeCode(10));
        assert!(
            posted.elapsed() >= RETIRE_DEADLINE,
            "it waited for the reader"
        );
        assert!(alive(&lane, id), "detached, still stuck");
        assert_eq!(lane.book().held(id), parallelism, "it keeps its permits");
        assert!(lane.permits_in_use() <= parallelism, "H-5: at most P");
        assert_eq!(lane.lock().readers.slots.len(), 1, "its slot only");
        assert_eq!(lane.lock().fallbacks, [0, 0, 1], "K-3, detained");
        let stats = lane.counters().stats;
        assert_eq!(stats.retire_overruns, 1);
        assert_eq!(stats.detained_fallback_frames, 1);
        assert_eq!(stats.sync_fallback_frames, 1);
        // A later document: not waited for again, and still detained.
        lane.post(Some(without_source_one(&document, 11, 3)));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("the next document's frame").at, TimeCode(11));
        assert_eq!(lane.counters().stats.retire_overruns, 1, "waited once");
        assert_eq!(lane.lock().fallbacks, [0, 0, 2], "K-3, detained");
        assert!(lane.permits_in_use() <= parallelism, "H-5: at most P");
        release(&path);
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.id != id)
        });
        assert!(exits(&path) >= 1, "the open failed with AVERROR_EXIT");
        assert_eq!(lane.book().held(id), 0, "its permits return at its exit");
        std::fs::remove_file(&path).expect("the reader released its file");
        // Readers serve again.
        lane.post(Some(without_source_one(&document, 12, 4)));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("a frame by the readers").at, TimeCode(12));
        assert_eq!(lane.lock().fallbacks, [0, 0, 2], "no K-3");
        disarm(&path);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R47: at P = 1 the detached reader holds the only slot
    /// (and the pool).
    #[test]
    fn at_p1_a_stuck_detached_reader_leaves_its_frames_to_k3() {
        stuck_retirement(1);
    }

    /// Amendment R47: at P = 2 a slot is free, but the detached reader
    /// holds the pool (R43's scenario, whose permits no longer return at
    /// the deadline).
    #[test]
    fn at_p2_a_stuck_detached_reader_leaves_its_frames_to_k3() {
        stuck_retirement(2);
    }

    /// Amendment R47 (re-review R43 blocker 1): at P = 4 and C = 3 f − 1,
    /// source 1's and source 2's readers take two permits each, and source
    /// 1's is stuck in its open's IO with f in flight when a new document
    /// shows source 2 in source 1's place: frame 10 requires two frames of
    /// source 2 (2 f fits in C), but not beside the detached reader's f.
    /// Slots and permits are free; the retained bytes detain the frame,
    /// and it renders by K-3.
    #[test]
    fn a_detached_readers_bytes_leave_its_frames_to_k3() {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, release, wait_entered};
        let crate::perf_fixtures::Workload(document, _media) =
            crate::perf_fixtures::cuts((160, 90), 30, 2, 4, 10);
        let path = source_path(&document, 1);
        let mut swapped = document.clone();
        swapped.media_pool.retain(|asset| asset.id.0 != 1);
        let clips = swapped.tracks.iter_mut().flat_map(|track| &mut track.clips);
        for clip in clips.filter(|clip| clip.asset.0 == 1) {
            clip.asset = kinewright_core::AssetId(2);
        }
        swapped.validate().expect("source 2 in source 1's place");
        let (document, swapped) = (Arc::new(document), Arc::new(swapped));
        let f = reference(&document, 0).1;
        assert_eq!(reference(&swapped, 10).1, f, "one frame size");
        let lane = Arc::new(Lane::with_budget(4, 3 * f - 1));
        arm(&path, Mode::Stuck);
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        assert!(
            wait_entered(&path, Duration::from_secs(60)),
            "held in its open"
        );
        let id = reader_at(&lane, 0);
        assert_eq!(lane.book().held(id), 2, "half the pool");
        let mut next = job(&swapped, JobKind::Paused(TimeCode(10)), stamp(2, 2));
        next.scene.generation = 2;
        lane.post(Some(next));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("the frame, by K-3").at, TimeCode(10));
        assert!(alive(&lane, id), "detached, still stuck");
        let state = lane.lock();
        assert!(
            state.readers.slots.len() < state.readers.limit(),
            "a free slot"
        );
        assert!(state.readers.live().0 >= f, "its f stays charged");
        assert_eq!(state.fallbacks, [0, 0, 1], "K-3, detained");
        drop(state);
        assert!(lane.permits_in_use() <= 4, "H-5: at most P");
        assert_eq!(lane.book().held(id), 2, "it keeps its permits");
        release(&path);
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.id != id)
        });
        std::fs::remove_file(&path).expect("the reader released its file");
        disarm(&path);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R47 (item 5): generation 1's job at frame 0, its source-1
    /// reader stuck in its open, is superseded; generation 2 drops source
    /// 1, and `end` (a newer post, or shutdown) has already come, so the
    /// retirement's wait ends with `Superseded` at once: nothing detached,
    /// no overrun, generation 2 left unbound, the reader still stuck (and
    /// released after).
    fn retirement_escape(end: impl FnOnce(&Lane)) {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, release, wait_entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) = retirement_fixture(2);
        let document = Arc::new(document);
        arm(&path, Mode::Stuck);
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        let supersede = {
            let (lane, path) = (Arc::clone(&lane), path.clone());
            thread::spawn(move || {
                assert!(wait_entered(&path, Duration::from_secs(60)), "held");
                lane.lock().version += 1;
                lane.notify();
            })
        };
        let at_zero = job(&document, JobKind::Paused(TimeCode(0)), stamp(1, 1));
        let wait = |lane: &Lane| FrameWait {
            version: lane.lock().version,
            playback: None,
            paused: None,
            since: Instant::now(),
        };
        let halted = preview.render_monitor(&at_zero.scene, TimeCode(0), &wait(&lane));
        assert!(matches!(halted, Err(Halt::Superseded)), "superseded");
        supersede.join().expect("the supersession");
        let id = reader_at(&lane, 0);
        let waited = wait(&lane);
        end(&lane);
        let removed = without_source_one(&document, 10, 2);
        let halted = preview.render_monitor(&removed.scene, TimeCode(10), &waited);
        assert!(matches!(halted, Err(Halt::Superseded)), "the wait ended");
        assert_eq!(lane.counters().stats.retire_overruns, 0, "no deadline");
        assert!(preview.detached.is_empty(), "nothing detached");
        assert_eq!(preview.generation, Some(1), "generation 2 unbound");
        assert!(alive(&lane, id), "still stuck");
        release(&path);
        wait_until(&lane, |state| {
            state.readers.slots.iter().all(|slot| slot.id != id)
        });
        drop(preview);
        std::fs::remove_file(&path).expect("the reader released its file");
        disarm(&path);
    }

    #[test]
    fn a_newer_post_ends_a_retirements_wait() {
        retirement_escape(|lane| {
            lane.lock().version += 1;
            lane.notify();
        });
    }

    #[test]
    fn shutdown_ends_a_retirements_wait() {
        retirement_escape(|lane| drop(lane.shut_down()));
    }

    /// Terminal shutdown retains and joins a reader even after interactive admission times out.
    #[test]
    fn shutdown_joins_a_reader_stuck_past_the_deadline() {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, exits, release, wait_entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) = retirement_fixture(2);
        let document = Arc::new(document);
        arm(&path, Mode::Stuck);
        let (_frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        assert!(
            wait_entered(&path, Duration::from_secs(60)),
            "held in its open"
        );
        let id = reader_at(&lane, 0);
        drop(lane.shut_down());
        let (closed, closing) = bounded(1);
        let joiner = thread::spawn(move || {
            thread.join().unwrap();
            let _ = closed.send(());
        });
        let returned = closing
            .recv_timeout(RETIRE_DEADLINE + Duration::from_secs(1))
            .is_ok();
        let reader_alive = alive(&lane, id);
        let detached = lane.counters().stats.shutdown_detached_readers;
        let held = lane.book().held(id);
        // Release native IO even when the terminal join has regressed.
        release(&path);
        join_within(joiner);
        assert!(!returned, "native IO remains held until terminal release");
        assert!(reader_alive, "the owner keeps its reader until joined");
        assert_eq!(detached, 0);
        assert_eq!(held, 2, "it keeps its permits");
        wait_until(&lane, |state| state.readers.slots.is_empty());
        assert_eq!(lane.permits_in_use(), 0, "its permits return at its exit");
        assert!(exits(&path) >= 1, "the open failed with AVERROR_EXIT");
        std::fs::remove_file(&path).expect("the reader released its file");
        disarm(&path);
    }

    /// Amendment R43 (re-review R41 blocker 2): a reader that panics in its
    /// decode returns its permits exactly once and leaves no slot; its job
    /// gets the failure instead of waiting, and a new document that removes
    /// its source is not held by it.
    #[test]
    fn a_panicking_reader_releases_its_permits_and_its_slot() {
        let crate::perf_fixtures::Workload(document, _media) =
            crate::perf_fixtures::cuts((160, 90), 30, 1, 2, 10);
        let document = Arc::new(document);
        let lane = Arc::new(Lane::with_parallelism(2));
        *lane.panic_at.lock().expect("panic") = Some(0);
        let (frames, thread) = threaded_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        let panicked = || lane.panicked.lock().expect("panicked").first().copied();
        wait_until(&lane, |state| {
            panicked().is_some_and(|id| state.readers.slots.iter().all(|slot| slot.id != id))
        });
        let id = panicked().expect("a reader panicked");
        let book = lane.book();
        assert_eq!(book.forgets.get(&id), Some(&1), "its permits return once");
        assert_eq!(book.in_use(), 0, "no permit stays held");
        drop(book);
        // Its job gets the failure (E-2) rather than waiting on it.
        let deadline = Instant::now() + Duration::from_secs(60);
        let failures = loop {
            let failures = lane.take_failures();
            if !failures.is_empty() {
                break failures;
            }
            assert!(
                Instant::now() < deadline,
                "the job waited on a panicked reader"
            );
            thread::yield_now();
        };
        let [(failed, MediaError::Backend(message))] = &failures[..] else {
            panic!("one failure: {failures:?}");
        };
        assert_eq!(*failed, stamp(1, 1));
        assert!(message.contains("the reader panicked"), "{message}");
        // A new document without its source: no retirement waits on it.
        let mut removed = job(
            &only(&document, |asset| asset != 1),
            JobKind::Paused(TimeCode(10)),
            stamp(2, 2),
        );
        removed.scene.generation = 2;
        lane.post(Some(removed));
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("the new document's frame").at, TimeCode(10));
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R43 (re-review R41 blocker 4): at P = 2 reader A holds
    /// both permits, held in its decode of 0; B, started for a job at frame
    /// 10, waits for permits. A third job no longer wants B's source: B's
    /// ticket is cancelled and it leaves `PermitWait` while A still holds
    /// the pool. So the preview's cancel reached `Permits`, which knows
    /// each reader from before its thread runs.
    #[test]
    fn an_obsolete_ticket_is_cancelled_while_the_pool_is_held() {
        let crate::perf_fixtures::Workload(document, _media) =
            crate::perf_fixtures::cuts((160, 90), 30, 1, 2, 10);
        let document = Arc::new(document);
        let lane = Arc::new(Lane::with_parallelism(2));
        let (release, held) = bounded::<()>(0);
        *lane.hold_at.lock().expect("hold") = Some((0, held));
        let (frames, thread) = threaded_preview(&lane);
        let paused = |at, seq| job(&document, JobKind::Paused(TimeCode(at)), stamp(1, seq));
        lane.post(Some(paused(0, 1)));
        let decoding_zero = |slot: &crate::sched::Slot<VideoSourceKey>| {
            matches!(
                slot.state,
                crate::sched::ReaderState::Decoding { at: 0, .. }
            )
        };
        wait_until(&lane, |state| state.readers.slots.iter().any(decoding_zero));
        assert_eq!(lane.permits_in_use(), 2, "A holds the pool");
        lane.post(Some(paused(10, 2)));
        let waiting = |slot: &crate::sched::Slot<VideoSourceKey>| {
            slot.state == crate::sched::ReaderState::PermitWait
        };
        wait_until(&lane, |state| state.readers.slots.iter().any(waiting));
        let b = (lane.lock().readers.slots.iter())
            .find(|slot| waiting(slot))
            .map(|slot| slot.id)
            .expect("B waits for permits");
        lane.post(Some(paused(0, 3)));
        wait_until(&lane, |state| {
            (state.readers.slots.iter()).all(|slot| slot.id != b || !waiting(slot))
        });
        assert_eq!(
            lane.permits_in_use(),
            2,
            "cancelled, not granted: A holds the pool"
        );
        drop(release);
        let frame = frames.recv_timeout(Duration::from_secs(60));
        assert_eq!(frame.expect("frame 0").at, TimeCode(0));
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R41 (U-1): the preview's per-source memory (frame sizes,
    /// travel) is bounded and forgets removed sources. N = 24 distinct
    /// sources pass a cap of 3: (1) all in the document, previewed in
    /// turn, each map stays within the cap, the newest remembered; (2) each
    /// imported, previewed and removed in turn (a new document each), the
    /// maps hold the current source only, and no reader or synchronous
    /// decoder of a removed one is open; (3) a cache clear forgets both.
    #[test]
    fn source_memory_is_bounded_and_forgets_removed_sources() {
        use std::collections::BTreeSet;
        const N: u64 = 24;
        const CAP: usize = 3;
        let workload = crate::perf_fixtures::many_sources((160, 90), N, 2);
        let all = Arc::new(workload.0.clone());
        let lane = Arc::new(Lane::with_budget(4, FRAME_CACHE_BYTE_BUDGET));
        lane.lock().readers.remember(CAP);
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        preview.sizes = FrameSizes::with_cap(CAP);
        let ids = |keys: &[VideoSourceKey]| -> BTreeSet<u64> {
            keys.iter().map(|key| key.asset().0).collect()
        };
        let remembered = |preview: &Preview| {
            let sizes: Vec<_> = preview.sizes.keys().cloned().collect();
            let travel = lane.lock().readers.travel_keys();
            (ids(&sizes), ids(&travel))
        };
        for id in 1..=N {
            render_generation(&mut preview, &all, (id.cast_signed() - 1) * 2, 1);
            let (sizes, travel) = remembered(&preview);
            let bounded = sizes.len() <= CAP && travel.len() <= CAP;
            assert!(bounded, "(1) source {id}: {sizes:?} {travel:?}");
            let newest = sizes.contains(&id) && travel.contains(&id);
            assert!(
                newest,
                "(1) source {id} is remembered: {sizes:?} {travel:?}"
            );
        }
        for id in 1..=N {
            let document = only(&all, |asset| asset == id);
            render_generation(&mut preview, &document, (id.cast_signed() - 1) * 2, id + 1);
            let current = BTreeSet::from([id]);
            let removed = |key: &VideoSourceKey| key.asset().0 != id;
            assert_eq!(
                remembered(&preview),
                (current.clone(), current),
                "(2) source {id}: a removed source is remembered"
            );
            assert_eq!(
                lane.open_decoders(removed),
                0,
                "(2) source {id}: a removed source's reader decoder is open"
            );
            let alive = (lane.lock().readers.slots.iter()).any(|slot| removed(&slot.key));
            assert!(
                !alive,
                "(2) source {id}: a removed source's reader is alive"
            );
            let synchronous = preview.renderer.source_keys();
            assert!(!synchronous.iter().any(removed), "(2) source {id}");
        }
        let open = lane.open_decoders(|_| true);
        assert!(open > 0, "not vacuous: the current source's reader is open");
        let (clear, response) = clear_job();
        preview.run_agent(clear, false);
        one_reply(&response).expect("cleared");
        let empty = (BTreeSet::new(), BTreeSet::new());
        assert_eq!(remembered(&preview), empty, "(3) a clear forgets");
        let open = lane.open_decoders(|_| true);
        assert_eq!(open, 0, "(3) a clear closes the readers' decoders");
    }

    /// Review B F1: a decoded frame whose size is not its reservation fails
    /// the job through `deliver` (no assertion, no undercharge), and the
    /// reader's slot, permits and bytes are all released when it goes.
    #[test]
    fn a_frame_larger_than_its_reservation_fails_and_cleans_up() {
        let (document, _workload) = cut_document();
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(document.resolution),
        };
        let resolution = scale.output_resolution(document.resolution);
        let sizes = &mut FrameSizes::default();
        let demand = reader_demand(&document, TimeCode(0), resolution, scale, 0, sizes);
        assert!(demand.is_ok(), "the demand");
        let lane = Arc::new(Lane::with_budget(20, FRAME_CACHE_BYTE_BUDGET));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        // Seed a size one row short: the reservation undercharges.
        preview.sizes = (sizes.iter())
            .map(|(key, ((width, height), d))| (key.clone(), ((*width, height - 1), *d)))
            .collect();
        let failed = render_paused(&mut preview, &document, 0);
        let Err(Halt::Failed(MediaError::Backend(message))) = failed else {
            panic!("the undercharged frame was accepted");
        };
        assert!(message.contains("decode-reader: a frame of"), "{message}");
        drop(preview);
        let state = lane.lock();
        assert!(state.readers.slots.is_empty(), "every reader exited");
        assert_eq!(state.readers.live().0, 0, "K-1: a reservation leaked");
        drop(state);
        assert_eq!(lane.permits_in_use(), 0, "H-5: permits leaked");
    }

    /// R38 D1: a lookahead-only source that cannot be read does not fail the
    /// frame being shown. A valid source plays at frame 0 while an unreadable
    /// source B starts ten frames later, inside the playback horizon; frame 0
    /// renders the synchronous bytes, and B fails only the job that requires
    /// it (frame 10).
    #[test]
    fn an_unreadable_lookahead_source_does_not_fail_the_current_frame() {
        let (document, _workload) = cut_document();
        let directory = TempDirectory::new("pf1-r38-d1");
        let garbage = directory.path("unreadable.mp4");
        std::fs::write(&garbage, b"not a video").expect("the file");
        let mut with_b = (*document).clone();
        let mut asset = with_b.media_pool[0].clone();
        (asset.id, asset.path) = (kinewright_core::AssetId(99), garbage);
        let mut clip = with_b.tracks[0].clips[0].clone();
        clip.id = kinewright_core::ClipId(99);
        (clip.asset, clip.timeline_start) = (asset.id, TimeCode(10));
        clip.source_range = TimeCode(0)..TimeCode(10);
        let mut track = with_b.tracks[0].clone();
        (track.id, track.clips) = (kinewright_core::TrackId(99), vec![clip]);
        with_b.media_pool.push(asset);
        with_b.tracks.push(track);
        with_b.validate().expect("B is valid as a document");
        let with_b = Arc::new(with_b);
        let lane = Arc::new(Lane::with_budget(20, FRAME_CACHE_BYTE_BUDGET));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        // Frame 0's horizon reaches frame 10, where B is the top layer.
        let shown = render_ahead(&mut preview, &with_b, 0);
        assert_eq!(*shown.rgba, reference(&with_b, 0).0, "C-5: frame 0");
        assert!(lane.take_failures().is_empty(), "no reader failed");
        // Not vacuous: B is required at frame 10, and that job fails.
        let failed = render_paused(&mut preview, &with_b, 10);
        assert!(
            matches!(failed, Err(Halt::Failed(_))),
            "frame 10 requires the unreadable source"
        );
    }

    /// Review B S2: a paused frame shown again reserves nothing for its
    /// cached title rasters (the preview's titles already hold them), so at
    /// C = f + G + f/2 it neither drains nor re-rasterizes them. The
    /// renderer's rasterization count is the witness (R38: a drain would
    /// clear the rasters and the second render would make them again).
    #[test]
    fn a_resident_title_is_not_reserved_again() {
        let workload = crate::perf_fixtures::titled((160, 90), 30, 2);
        let titled = Arc::new(workload.0.clone());
        let scale = RenderScale::Proxy {
            max_width: monitor_max_width(titled.resolution),
        };
        let size = scale.output_resolution(titled.resolution);
        let demand = reader_demand(
            &titled,
            TimeCode(3),
            size,
            scale,
            0,
            &mut FrameSizes::default(),
        )
        .expect("the demand");
        let f = (demand.sources.values())
            .map(|(spec, _)| spec.frame_bytes)
            .max();
        let (f, g) = (f.expect("a source"), demand.generated);
        let budget = f + g + f / 2;
        let lane = Arc::new(Lane::with_budget(20, budget));
        let (mut preview, frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        let mut rasterized = Vec::new();
        for seq in 1..=2 {
            let before = preview.renderer.rasterized;
            let paused = job(&titled, JobKind::Paused(TimeCode(3)), stamp(1, seq));
            preview.run_paused(&paused, 0);
            assert!(frames.try_recv().is_ok(), "shown {seq}");
            rasterized.push(preview.renderer.rasterized - before);
        }
        assert_eq!(rasterized, [2, 0], "two rasters made once, then reused");
        assert_eq!(preview.renderer.title_bytes(), g, "both stay cached");
        let (live, peak) = lane.lock().readers.live();
        assert_eq!(live, f + g, "frame 3 and the titles");
        assert!(peak <= budget, "I12");
    }

    /// R38 D3 (the re-review's sequence, scaled): an empty frame, then an
    /// agent thumbnail of a later frame of n solids at the monitor's size
    /// (G = C), then a paused preview of that frame, then a seek to a
    /// video-only frame, then the thumbnail again (only part fits). After
    /// every step the preview's live bytes are exactly what it holds — ring
    /// frames and cached rasters — and stay ≤ C: the thumbnail's rasters are
    /// adopted with their charge while they fit, and dropped when they do
    /// not.
    #[test]
    #[allow(clippy::too_many_lines, reason = "one ledger lifetime witness")]
    fn thumbnail_rasters_are_charged_or_dropped() {
        use kinewright_core::{BlendMode, ClipContent, SolidColor, Track, TrackId, TrackKind};
        let n = 4u8;
        let workload = crate::perf_fixtures::titled((160, 90), 10, 0);
        let mut document = workload.0.clone();
        document.tracks[0].clips[0].timeline_start = TimeCode(10);
        for index in 0..n {
            let color = SolidColor {
                r: 40 * index,
                g: 200,
                b: 90,
            };
            let mut solid = crate::mo2_fixtures::clip(
                100 + u64::from(index),
                ClipContent::Solid(color),
                BlendMode::Normal,
                Vec::new(),
            );
            (solid.timeline_start, solid.source_range) = (TimeCode(5), TimeCode(0)..TimeCode(5));
            document.tracks.push(Track {
                id: TrackId(10 + u64::from(index)),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![solid],
            });
        }
        document.duration = TimeCode(20);
        document.validate().expect("the D3 document is valid");
        let document = Arc::new(document);
        let max_width = monitor_max_width(document.resolution);
        let scale = RenderScale::Proxy { max_width };
        let size = scale.output_resolution(document.resolution);
        let demand = reader_demand(
            &document,
            TimeCode(5),
            size,
            scale,
            0,
            &mut FrameSizes::default(),
        )
        .expect("the demand");
        let budget = demand.generated;
        assert_eq!(
            budget,
            usize::from(n) * size.0 as usize * size.1 as usize * 8
        );
        let lane = Arc::new(Lane::with_budget(20, budget));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        let held = |preview: &Preview, step: &str| {
            let state = lane.lock();
            let ((live, peak), rings) = (state.readers.live(), state.readers.ring_bytes().1);
            drop(state);
            let titles = preview.renderer.title_bytes();
            assert_eq!(
                live,
                rings + titles,
                "{step}: live is what the preview holds"
            );
            assert!(peak <= budget, "{step}: I12 ({peak} > {budget})");
            (rings, titles)
        };
        let thumbnail = |preview: &mut Preview| {
            let (reply, response) = bounded(1);
            let work = AgentWork::Thumbnail {
                inputs: None,
                legacy_media: kinewright_core::MediaSourceOrigin::new_project().legacy_media(),
                document: Arc::clone(&document),
                lut: Arc::default(),
                at: TimeCode(5),
                max_width,
                reply,
            };
            let cancel = Arc::default();
            preview.run_agent(AgentJob { work, cancel }, false);
            assert!(one_reply(&response).is_ok(), "the thumbnail rendered");
        };
        assert!(matches!(
            render_paused(&mut preview, &document, 0),
            Ok(Some(_))
        ));
        assert_eq!(held(&preview, "empty frame"), (0, 0));
        thumbnail(&mut preview);
        assert_eq!(held(&preview, "thumbnail"), (0, budget), "adopted: G = C");
        assert!(matches!(
            render_paused(&mut preview, &document, 5),
            Ok(Some(_))
        ));
        assert_eq!(
            held(&preview, "solids"),
            (0, budget),
            "reused, not reserved again"
        );
        let video = render_paused(&mut preview, &document, 10);
        assert!(matches!(video, Ok(Some(_))), "the video frame rendered");
        let (rings, titles) = held(&preview, "video");
        assert!(rings > 0 && titles == 0, "the seek drained the rasters");
        // Beside the video frame (f = g here) three rasters fit: those are
        // adopted, the fourth is dropped.
        thumbnail(&mut preview);
        let (_, adopted) = held(&preview, "thumbnail over video");
        assert_eq!(rings + adopted, budget, "adopted while they fit");
        assert_eq!(adopted, budget / usize::from(n) * usize::from(n - 1));
        drop(preview);
        assert_eq!(lane.lock().readers.live().0, 0, "K-1: a charge leaked");
    }

    /// K-3 (S2b-3): a required set over C renders synchronously, counted
    /// by reason, with the synchronous renderer's bytes.
    #[test]
    fn a_required_set_over_c_falls_back_to_the_synchronous_renderer() {
        let workload = crate::perf_fixtures::four_sources((160, 90), 30);
        let mut three = workload.0.clone();
        three.tracks.truncate(3);
        let three = Arc::new(three);
        let (expected, f) = reference(&three, 3);
        let lane = Arc::new(Lane::with_budget(20, 5 * f / 2));
        let (mut preview, _frames) =
            test_preview_on(Arc::clone(&lane), Arc::new(SharedClock::new()));
        let shown = render_ahead(&mut preview, &three, 3);
        assert_eq!(*shown.rgba, expected, "C-5");
        assert_eq!(lane.lock().fallbacks, [0, 1, 0], "one budget fallback");
        assert_eq!(lane.counters().stats.sync_fallback_frames, 1);
        assert!(lane.lock().readers.slots.is_empty(), "no reader started");
        assert!(
            preview.renderer.cache_stats().file_count > 0,
            "the synchronous path decoded"
        );
    }

    /// E-2 (S2b-1): a reader that cannot start fails its required frame
    /// with the `decode-reader:` prefix, stamped with the job.
    #[test]
    fn a_reader_spawn_failure_is_prefixed() {
        let (document, _workload) = cut_document();
        let (mut preview, frames) = test_preview(Arc::new(SharedClock::new()));
        FAIL_READER_SPAWN.with(|fail| fail.set(true));
        preview.run_paused(
            &job(&document, JobKind::Paused(TimeCode(0)), stamp(4, 9)),
            0,
        );
        let failures = preview.lane.take_failures();
        let [(stamped, MediaError::Backend(message))] = failures.as_slice() else {
            panic!("{failures:?}");
        };
        assert_eq!(*stamped, stamp(4, 9));
        assert_eq!(message, "decode-reader: spawn failed: injected");
        assert!(frames.try_recv().is_err());
    }

    /// R-4 / H-8 (S2b-1): while a paused `FrameWait` waits on a reader, an
    /// agent push suspends it and is answered; a cancelled one is not run;
    /// the wait then resumes and publishes.
    #[test]
    fn an_agent_push_suspends_a_paused_frame_wait() {
        let (document, _workload) = cut_document();
        let lane = Arc::<Lane>::default();
        let (gate, frames, thread) = gated_preview(&lane);
        lane.post(Some(job(
            &document,
            JobKind::Paused(TimeCode(0)),
            stamp(1, 1),
        )));
        wait_until(&lane, decoding);
        let (cancelled, cancelled_reply, flag) = stats_job();
        flag.store(true, Ordering::Release);
        let (live, response, _) = stats_job();
        assert!(lane.try_push(cancelled) && lane.try_push(live));
        let reply = response.recv_timeout(Duration::from_secs(60));
        assert!(reply.expect("answered during the wait").is_ok());
        assert!(cancelled_reply.try_recv().is_err(), "a cancelled job ran");
        assert!(frames.try_recv().is_err(), "the frame is still waiting");
        drop(gate);
        let shown = frames
            .recv_timeout(Duration::from_secs(60))
            .expect("published");
        assert_eq!((shown.at, shown.stamp), (TimeCode(0), stamp(1, 1)));
        lane.shut_down();
        join_within(thread);
    }

    /// H-6 (S2b-1): shutdown with the preview in `FrameWait` and a reader
    /// decoding, with readers idle, or with a newer job decoding, ends
    /// every reader and then the preview; no agent job is lost.
    #[test]
    fn shutdown_ends_every_reader_in_every_phase() {
        let (document, _workload) = cut_document();
        for phase in 0..4 {
            let lane = Arc::<Lane>::default();
            lane.freeze_reader_clock();
            let (mut gate, frames, thread) = gated_preview(&lane);
            lane.post(Some(job(
                &document,
                JobKind::Paused(TimeCode(0)),
                stamp(1, 1),
            )));
            if phase >= 1 {
                wait_until(&lane, decoding);
            }
            if phase >= 2 {
                // Open the gate: the readers finish and go idle.
                *lane.gate.lock().expect("gate") = None;
                drop(gate);
                frames
                    .recv_timeout(Duration::from_secs(60))
                    .expect("published");
                wait_until(&lane, |state| {
                    state.readers.slots.len() == 3
                        && state.readers.slots.iter().all(|slot| {
                            matches!(slot.state, crate::sched::ReaderState::Idle { .. })
                        })
                });
                assert_eq!(lane.open_decoders(|_| true), 3, "live idle readers");
                let (closed, gated) = bounded(0);
                *lane.gate.lock().expect("gate") = Some(gated);
                gate = closed;
            }
            if phase == 3 {
                lane.post(Some(job(
                    &document,
                    JobKind::Paused(TimeCode(25)),
                    stamp(2, 2),
                )));
                wait_until(&lane, decoding);
            }
            let (agent, response, _) = stats_job();
            let queued = lane.try_push(agent);
            let (moved, _) = lane.shut_down();
            drop(gate);
            for job in moved {
                job.reply_error(worker_stopped());
            }
            join_within(thread);
            assert!(
                lane.lock().readers.slots.is_empty(),
                "phase {phase}: a reader outlived"
            );
            if queued {
                assert!(
                    response.recv_timeout(Duration::from_secs(1)).is_ok(),
                    "phase {phase}"
                );
            }
        }
    }

    /// Amendment R49: wait (polling, bounded by `limit`) until `lane`
    /// counts `n` abandoned paused jobs; when, from `from`.
    fn abandoned(lane: &Lane, n: u64, from: Instant, limit: Duration) -> Option<Duration> {
        while lane.counters().stats.paused_abandoned < n {
            if from.elapsed() > limit {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
        Some(from.elapsed())
    }

    /// Amendment R49 [S2c] witness 1: a scripted 30 Hz drag over the cut
    /// document's two sources, on real decoders. Each job's decodes are held
    /// until the drag's next `request_frame` posts a newer paused job of its
    /// epoch; every taken job still finishes and publishes, in order, none
    /// is abandoned, and the final target is shown.
    #[test]
    fn a_drag_publishes_every_taken_paused_job() {
        let (document, _workload) = cut_document();
        let lane = Arc::<Lane>::default();
        // R49's keep, not the render's speed: no render here may outlive the
        // deadline (a loaded CI render can take longer than 200 ms).
        *lane.drag_deadline.lock().expect("drag deadline") = Some(LONG_DRAG_DEADLINE);
        let (gate, frames, thread) = gated_preview(&lane);
        let started = Instant::now();
        let request = |seq: u32| {
            let at = JobKind::Paused(TimeCode(i64::from(seq) - 1));
            lane.post(Some(job(&document, at, stamp(1, u64::from(seq)))));
        };
        // Open the gate until a frame publishes.
        let next_frame = || loop {
            assert!(started.elapsed() < Duration::from_secs(60), "hung");
            let _ = gate.try_send(());
            if let Ok(frame) = frames.recv_timeout(Duration::from_millis(1)) {
                break frame;
            }
        };
        request(1);
        for seq in 2..=30 {
            wait_until(&lane, decoding); // job seq − 1 waits on a reader
            let tick = started + Duration::from_secs(1) * (seq - 1) / 30;
            thread::sleep(tick.saturating_duration_since(Instant::now()));
            request(seq);
            let shown = next_frame();
            assert_eq!(shown.stamp, stamp(1, u64::from(seq - 1)), "abandoned");
        }
        let last = next_frame();
        assert_eq!((last.at, last.stamp), (TimeCode(29), stamp(1, 30)));
        assert!(lane.take_failures().is_empty());
        assert_eq!(lane.counters().stats.paused_abandoned, 0);
        lane.shut_down();
        drop(gate);
        join_within(thread);
    }

    /// Amendment R49 [S2c] witness 2: the drag's job at 0 waits on a reader
    /// stuck in its open's IO (R43's seam). The drag's next job (10, same
    /// epoch) supersedes it only once it has waited `RETIRE_DEADLINE`; it
    /// is never shown, and once the IO returns the newest target renders.
    #[test]
    fn a_stuck_drag_job_is_superseded_at_the_deadline() {
        use crate::decode::interrupt_seam::{Mode, arm, disarm, release, wait_entered};
        let (crate::perf_fixtures::Workload(document, _media), path, lane) = retirement_fixture(2);
        let document = Arc::new(document);
        arm(&path, Mode::Stuck);
        let (frames, thread) = threaded_preview(&lane);
        let taken = Instant::now();
        let paused = |at| JobKind::Paused(TimeCode(at));
        lane.post(Some(job(&document, paused(0), stamp(1, 1))));
        let entered = wait_entered(&path, Duration::from_secs(60));
        assert!(entered, "held in its open");
        lane.post(Some(job(&document, paused(10), stamp(1, 2))));
        let after = abandoned(&lane, 1, taken, Duration::from_secs(10));
        let after = after.expect("superseded at the deadline");
        assert!(after >= RETIRE_DEADLINE, "superseded at {after:?}");
        release(&path);
        let frame = frames.recv_timeout(Duration::from_secs(60));
        let frame = frame.expect("the newest target");
        assert_eq!((frame.at, frame.stamp), (TimeCode(10), stamp(1, 2)));
        assert!(frames.try_recv().is_err(), "the abandoned job published");
        disarm(&path);
        lane.shut_down();
        join_within(thread);
    }

    /// Amendment R49's witnesses' drag deadline: far beyond any render, so
    /// "kept" and "superseded at once" do not depend on render speed.
    const LONG_DRAG_DEADLINE: Duration = Duration::from_secs(30);

    /// Amendment R49 [S2c] witness 3 (L-6): a seek, a pause, a new document,
    /// a `play` and shutdown each supersede a paused wait at once (within
    /// `AT_ONCE` of the control, the drag deadline being 30 s), and it
    /// publishes nothing.
    #[test]
    fn controls_still_supersede_a_paused_wait_at_once() {
        const AT_ONCE: Duration = Duration::from_secs(5);
        let (document, _workload) = cut_document();
        let mut slow = Vec::new();
        for control in ["seek", "pause", "document", "play", "shutdown"] {
            let lane = Arc::<Lane>::default();
            *lane.drag_deadline.lock().expect("drag deadline") = Some(LONG_DRAG_DEADLINE);
            let (gate, frames, thread) = gated_preview(&lane);
            let paused = |at| JobKind::Paused(TimeCode(at));
            lane.post(Some(job(&document, paused(0), stamp(1, 1))));
            wait_until(&lane, decoding);
            let taken = Instant::now();
            match control {
                "seek" => lane.post(Some(job(&document, paused(5), stamp(2, 2)))),
                "pause" | "document" => {
                    lane.post(None);
                    let mut resting = job(&document, paused(0), stamp(2, 2));
                    resting.scene.generation += u64::from(control == "document");
                    lane.post(Some(resting));
                }
                "play" => {
                    lane.issue_play(2);
                    let from = TimeCode(0);
                    lane.post(Some(job(
                        &document,
                        JobKind::Playback { from },
                        stamp(2, 2),
                    )));
                }
                _ => drop(lane.shut_down()),
            }
            let after = abandoned(&lane, 1, taken, AT_ONCE);
            if after.is_none_or(|after| after >= AT_ONCE) {
                slow.push((control, after));
            }
            lane.shut_down();
            drop(gate);
            join_within(thread);
            let stale = frames.try_iter().any(|frame| frame.stamp == stamp(1, 1));
            assert!(!stale, "{control}: the superseded job published");
        }
        assert!(slow.is_empty(), "superseded late: {slow:?}");
    }
}
