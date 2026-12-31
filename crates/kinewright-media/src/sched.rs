//! PF1 S2b: the scheduler's reader side (H-2, H-3), pure and generic over the
//! source key and the frame so the H-8 model drives it event by event, with
//! no thread and no clock of its own.
//!
//! Every method runs under the `Sched` lock (the preview lane's state). What a
//! method removes (frames, errors) comes back to the caller, which drops it
//! after unlock (H-4).
//!
//! S2b-3 (K-1…K-5): `live` counts every byte the scheduler path owns: the
//! required set reserved at admission, lookahead admitted per decode, the
//! frames those became (their drop guards release them) and generated
//! rasters. Every increase is a check against C here, under the lock, so
//! live ≤ C at all times (I12).

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::Hash,
    time::Duration,
};

use kinewright_core::MediaError;

use crate::cache::{Travel, follow};

/// H-2: an inactive reader retires this long after it went inactive.
pub(crate) const QUIESCENCE: Duration = Duration::from_secs(5);
/// H-1: at most this many readers per source.
const READERS_PER_SOURCE: usize = 2;
/// Amendment R37 (G1/G14 (iv)): a region continues only across real decoder
/// continuation. A reader decodes its required times, then its lookahead,
/// each ascending, and a decoder continues without a seek only at exactly
/// the next frame; so a time more than this after the last one, or a
/// required time after lookahead (the reader would decode it first, then
/// seek back), starts a new region.
const REGION_GAP: i64 = 1;

/// S-3 [S2c]: B's ceiling, the frames a backward window holds at most.
const WINDOW_FRAMES: usize = 16;

/// S-3 [S2c]: per source, a paused job's backward window [start, end].
pub(crate) type Windows<K> = HashMap<K, (i64, i64)>;

/// Amendment R54 (K-1), R62 [S2c] (the one charging rule): a required
/// frame of `key` at `at`, f its source's frame bytes: max(f, d) inside its
/// source's held window below its t (`kept`: max(f, d), d its decoded frame
/// a reader may keep), f otherwise. K-3's fit (the preview's `plan`), the
/// continued window's fit, admission and the reservations all charge it.
pub(crate) fn charge<K: Eq + Hash>(
    (windows, kept): (&Windows<K>, &HashMap<K, usize>),
    f: usize,
    key: &K,
    at: i64,
) -> usize {
    let window = (windows.get(key)).is_some_and(|(start, t)| (start..t).contains(&&at));
    if window {
        f.max(kept.get(key).copied().unwrap_or(0))
    } else {
        f
    }
}

/// Amendment R62 [S2c] (K-3): a job's set H + G: its distinct `required`
/// frames by [`charge`] (f from `sizes`) beside `generated`. Amendment R63
/// [S2c] (F7): a frame a reader keeps decoded (`keeps`) at the charge its
/// reservation holds while kept, max(f, d) (`held`'s second map).
pub(crate) fn job_bytes<'a, K: Eq + Hash + 'a>(
    required: impl IntoIterator<Item = (&'a K, i64)>,
    held: (&Windows<K>, &HashMap<K, usize>),
    sizes: &HashMap<K, usize>,
    generated: usize,
    keeps: impl Fn(&K, i64) -> bool,
) -> usize {
    let distinct: HashSet<(&K, i64)> = required.into_iter().collect();
    let held_charge = |(key, at): (&K, i64)| {
        let charge = charge(held, sizes.get(key).copied().unwrap_or(0), key, at);
        let kept = held.1.get(key).copied().unwrap_or(0);
        if keeps(key, at) {
            charge.max(kept)
        } else {
            charge
        }
    };
    (distinct.into_iter())
        .map(held_charge)
        .fold(generated, usize::saturating_add)
}

/// H-5: R = clamp(P, 1, 8).
pub(crate) fn reader_limit(parallelism: usize) -> usize {
    parallelism.clamp(1, 8)
}

/// H-5: a reader wants w = clamp(⌊P / n⌋, 1, 16) frame threads, n being the
/// readers the current plan needs.
fn want(pool: usize, readers: usize) -> usize {
    (pool / readers.max(1)).clamp(1, 16)
}

/// Amendment R41 (U-1): at most this many sources in a [`SourceMemory`].
pub(crate) const SOURCE_MEMORY: usize = 256;

/// Amendment R41 (U-1): what the preview remembers per source between jobs
/// (a frame size, a travel direction). Its owner prunes a source that
/// leaves the document or the plan; past `cap` sources the least recently
/// used is forgotten, and is measured or followed again if it returns.
#[derive(Clone, Debug)]
pub(crate) struct SourceMemory<K, V> {
    entries: HashMap<K, (V, u64)>,
    tick: u64,
    cap: usize,
}

impl<K, V> Default for SourceMemory<K, V> {
    fn default() -> Self {
        Self::with_cap(SOURCE_MEMORY)
    }
}

impl<K, V> SourceMemory<K, V> {
    pub(crate) fn with_cap(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
            cap: cap.max(1),
        }
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, (value, _))| (key, value))
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, _| keep(key));
    }
}

impl<K: Clone + Eq + Hash, V> SourceMemory<K, V> {
    /// The value, without touching its recency.
    pub(crate) fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(value, _)| value)
    }

    /// The value, now the most recently used.
    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        let (value, used) = self.entries.get_mut(key)?;
        *used = tick;
        Some(value)
    }

    /// `key`'s value (inserted by `make` if absent), now the most recently
    /// used; a new source past `cap` forgets the least recently used one.
    pub(crate) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        self.tick += 1;
        if !self.entries.contains_key(&key) {
            self.make_room();
        }
        let entry = self.entries.entry(key).or_insert_with(|| (make(), 0));
        entry.1 = self.tick;
        &mut entry.0
    }

    /// `key` holds `value`, now the most recently used.
    pub(crate) fn insert(&mut self, key: K, value: V) {
        self.tick += 1;
        if !self.entries.contains_key(&key) {
            self.make_room();
        }
        self.entries.insert(key, (value, self.tick));
    }

    /// Past `cap`, the least recently used source is forgotten.
    fn make_room(&mut self) {
        if self.entries.len() < self.cap {
            return;
        }
        let oldest = (self.entries.iter())
            .min_by_key(|(_, (_, used))| *used)
            .map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            self.entries.remove(&oldest);
        }
    }
}

impl<K: Clone + Eq + Hash, V> FromIterator<(K, V)> for SourceMemory<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut memory = Self::default();
        for (key, value) in iter {
            memory.insert(key, value);
        }
        memory
    }
}

/// Per-source frame state, keyed by source and then by time. A lookup
/// borrows the source key, so probing a frame never clones the key (a
/// `(K, i64)` key needed an owned `K` for every lookup). No source keeps an
/// empty inner map, so `is_empty` is the outer map's.
#[derive(Clone, Debug)]
pub(crate) struct Frames<K, V> {
    by_source: HashMap<K, HashMap<i64, V>>,
}

/// The time sets (`required`, `continuation`, `handoff`).
pub(crate) type FrameSet<K> = Frames<K, ()>;

impl<K, V> Default for Frames<K, V> {
    fn default() -> Self {
        Self {
            by_source: HashMap::new(),
        }
    }
}

impl<K, V> Frames<K, V> {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_source.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.by_source.clear();
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, i64, &V)> {
        (self.by_source.iter())
            .flat_map(|(key, times)| times.iter().map(move |(at, value)| (key, *at, value)))
    }

    #[cfg(test)]
    pub(crate) fn values(&self) -> impl Iterator<Item = &V> {
        self.by_source.values().flat_map(HashMap::values)
    }

    /// Every value; the map is left empty.
    pub(crate) fn drain_values(&mut self) -> impl Iterator<Item = V> + use<K, V> {
        let by_source = std::mem::take(&mut self.by_source);
        by_source.into_values().flat_map(HashMap::into_values)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_source.values().map(HashMap::len).sum()
    }
}

impl<K: Clone + Eq + Hash, V> Frames<K, V> {
    pub(crate) fn contains(&self, key: &K, at: i64) -> bool {
        self.get(key, at).is_some()
    }

    pub(crate) fn get(&self, key: &K, at: i64) -> Option<&V> {
        self.by_source.get(key).and_then(|times| times.get(&at))
    }

    pub(crate) fn get_mut(&mut self, key: &K, at: i64) -> Option<&mut V> {
        self.by_source
            .get_mut(key)
            .and_then(|times| times.get_mut(&at))
    }

    /// `key`'s times, in no order.
    pub(crate) fn times(&self, key: &K) -> impl Iterator<Item = i64> {
        self.by_source
            .get(key)
            .into_iter()
            .flat_map(|times| times.keys().copied())
    }

    /// Insert, cloning `key` only for a source not present yet.
    pub(crate) fn insert(&mut self, key: &K, at: i64, value: V) -> Option<V> {
        if let Some(times) = self.by_source.get_mut(key) {
            return times.insert(at, value);
        }
        self.by_source
            .insert(key.clone(), HashMap::from([(at, value)]));
        None
    }

    /// Insert under an owned `key` (no clone).
    pub(crate) fn insert_owned(&mut self, key: K, at: i64, value: V) -> Option<V> {
        self.by_source.entry(key).or_default().insert(at, value)
    }

    pub(crate) fn remove(&mut self, key: &K, at: i64) -> Option<V> {
        let times = self.by_source.get_mut(key)?;
        let removed = times.remove(&at);
        if times.is_empty() {
            self.by_source.remove(key);
        }
        removed
    }

    /// Remove every frame `gone` selects and return their values.
    pub(crate) fn remove_where(&mut self, mut gone: impl FnMut(&K, i64) -> bool) -> Vec<V> {
        let mut removed = Vec::new();
        for (key, times) in &mut self.by_source {
            removed.extend(
                times
                    .extract_if(|at, _| gone(key, *at))
                    .map(|(_, value)| value),
            );
        }
        self.by_source.retain(|_, times| !times.is_empty());
        removed
    }

    /// Remove every source `keep` rejects and return its values.
    pub(crate) fn remove_sources(&mut self, keep: impl Fn(&K) -> bool) -> Vec<V> {
        (self.by_source.extract_if(|key, _| !keep(key)))
            .flat_map(|(_, times)| times.into_values())
            .collect()
    }

    /// Every frame as an owned `(K, i64)` set, for test assertions.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> HashSet<(K, i64)> {
        self.iter().map(|(key, at, _)| (key.clone(), at)).collect()
    }
}

impl<K: Clone + Eq + Hash> FrameSet<K> {
    /// Add `times` of `key`, cloning `key` only for a source not present yet.
    pub(crate) fn extend_times(&mut self, key: &K, times: impl IntoIterator<Item = i64>) {
        for at in times {
            self.insert(key, at, ());
        }
    }
}

/// Amendment R53 [S2c]: one decoded frame a reader's decoder keeps
/// unconverted after a refill, for the grid `times` it still owes (a VFR
/// frame may show at several). Amendment R61: a time leaves once converted
/// (or discarded); the frame goes with its last time.
#[derive(Clone)]
pub(crate) struct Kept<V> {
    pub(crate) times: BTreeSet<i64>,
    pub(crate) value: V,
}

/// Amendment R53 / R54 / R61 [S2c]: a reader's decoder's kept refill frames
/// (`Slot::retained`'s pixels). Amendment R62 [S2c]: one bookkeeping, the
/// decoder's (`V` its decoded frame) and the seeded accounting model's, so
/// the model runs what the decoder runs.
#[derive(Clone)]
pub(crate) struct KeptFrames<V> {
    frames: Vec<Kept<V>>,
    /// Amendment R63 [S2c] (F2): the first window time the last refill's
    /// decode produced, kept or not (the ring already held it).
    from: Option<i64>,
}

impl<V> Default for KeptFrames<V> {
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            from: None,
        }
    }
}

impl<V> KeptFrames<V> {
    /// Amendment R63 [S2c] (F2): a refill's decode produced window times
    /// from `first` (whether or not it keeps them).
    pub(crate) fn cover(&mut self, first: i64) {
        self.from = Some(self.from.map_or(first, |from| from.min(first)));
    }

    /// Keep `value` for `times` (none: nothing is kept).
    pub(crate) fn push(&mut self, times: BTreeSet<i64>, value: V) {
        if let Some(first) = times.first() {
            self.cover(*first);
            self.frames.push(Kept { times, value });
        }
    }

    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.from = None;
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Amendment R54: the first window time the last refill's decode
    /// produced (`None`: none). Amendment R63 (F2): kept, or left to the
    /// ring that holds it.
    pub(crate) const fn kept_from(&self) -> Option<i64> {
        self.from
    }

    /// The kept frames.
    pub(crate) fn values(&self) -> impl Iterator<Item = &V> {
        self.frames.iter().map(|kept| &kept.value)
    }

    /// Every kept frame with the times it owes.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> impl Iterator<Item = &Kept<V>> {
        self.frames.iter()
    }

    /// The exact grid times the decoder keeps, ascending.
    pub(crate) fn times(&self) -> Vec<i64> {
        let mut times: Vec<i64> = (self.frames.iter())
            .flat_map(|kept| kept.times.iter().copied())
            .collect();
        times.sort_unstable();
        times
    }

    /// Amendment R61: the frame kept for `at`, taken out with `at` gone from
    /// its times. If times remain ([`Kept::times`]), the caller converts a
    /// copy and puts it back ([`Self::put_back`]); otherwise the frame
    /// itself, which releases it.
    pub(crate) fn take(&mut self, at: i64) -> Option<Kept<V>> {
        let index = (self.frames.iter()).position(|kept| kept.times.contains(&at))?;
        let mut kept = self.frames.swap_remove(index);
        kept.times.remove(&at);
        Some(kept)
    }

    /// A taken frame stays kept for the times it still owes.
    pub(crate) fn put_back(&mut self, kept: Kept<V>) {
        if !kept.times.is_empty() {
            self.frames.push(kept);
        }
    }

    /// Amendment R57 / R61: keep only the times in [low, bound].
    pub(crate) fn discard_outside(&mut self, (low, bound): (i64, i64)) {
        self.frames.retain_mut(|kept| {
            kept.times.retain(|at| (low..=bound).contains(at));
            !kept.times.is_empty()
        });
    }

    /// Amendment R62 [S2c] (K-1, the one rule for a failure): a reader's
    /// result came back; if it failed, the scheduler takes every kept time
    /// of the reader as gone (`deliver` and `stopped` shrink their charges
    /// to f), so nothing stays kept.
    pub(crate) fn settle(&mut self, ok: bool) {
        if !ok {
            self.clear();
        }
    }
}

/// H-2's reader states (S2b-2: Idle, `PermitWait`, Decoding, Retiring).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReaderState {
    /// Waiting on `work`, timed to `since` + [`QUIESCENCE`].
    Idle { since: Duration },
    /// Lookahead only, not admissible (K-2); timed like `Idle`.
    BudgetWait { since: Duration },
    /// Queued for permits in `Permits`, holding none and no decoder.
    PermitWait,
    /// Decoding `at` for plan `version`, outside the lock.
    Decoding { at: i64, version: u64 },
    /// Closing its decoder outside all locks, then exiting.
    Retiring,
}

/// One reader's `DecodePlan`: required times, then lookahead.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Plan {
    pub(crate) version: u64,
    pub(crate) required: Vec<i64>,
    pub(crate) lookahead: Vec<i64>,
    /// Amendment R41: a fallback region (see [`Region::merged`]).
    pub(crate) merged: bool,
    /// Amendment R53 [S2c]: a refill's window (start, t): `required` is t
    /// first, then descending to start.
    pub(crate) window: Option<(i64, i64)>,
}

#[derive(Clone, Debug)]
pub(crate) struct Slot<K> {
    pub(crate) id: u64,
    pub(crate) key: K,
    pub(crate) plan: Plan,
    pub(crate) state: ReaderState,
    /// The time its decoder continues from without a seek.
    cursor: Option<i64>,
    /// Amendment R41: its position, the time it last started decoding
    /// (just before it, if that decode stopped), kept across closes and
    /// plans; a decode at or before it is a rewind.
    last: Option<i64>,
    /// Amendment R43: its position within the current plan version (`None`
    /// before its first decode in it); its lookahead stays past it.
    floor: Option<i64>,
    /// A plan version whose lookahead failed: no more lookahead in it.
    lookahead_failed: Option<u64>,
    /// H-5: the permits (frame threads) its decoder holds; 0 when closed.
    pub(crate) threads: usize,
    requested_threads: usize,
    /// Its ticket's cancel was handed out (once per `PermitWait`).
    cancelled: bool,
    /// K-1: the bytes reserved for its decode in flight (a handoff).
    flight: usize,
    /// Amendment R53 [S2c]: the window times whose decoded frames its
    /// decoder keeps (a refill's [start, t) less those converted since).
    retained: BTreeSet<i64>,
    /// Amendment R53 [S2c]: its decode in flight converts a kept frame (the
    /// decoder's cursor does not move).
    converting: bool,
    /// Amendment R57 [S2c]: kept frames above a newer post's t leave the
    /// pass: its decoder drops those outside `discard` (the kept times that
    /// stay, [low, bound]) before its next decode, whose hold takes their
    /// reservations, `discarding` (K-1). Amendment R61: `low` cuts a
    /// continued window shortened to fit K-3 (`i64::MIN`: no cut).
    discard: Option<(i64, i64)>,
    discarding: usize,
    /// Amendment R64 [S2c] (F8, B): the kept times `discard` drops, which
    /// its decoder keeps until it serves the discard; one the plan gives
    /// another reader is handed off.
    dropping: BTreeSet<i64>,
    /// Amendment R66 [S2c] (F14): those of a dispatched discard-only job,
    /// which its decoder keeps until it serves the job (the reader is
    /// back, its next step).
    dispatched: BTreeSet<i64>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Affinity {
    Kept(Reverse<usize>, Reverse<usize>),
    Decoding,
    Ready,
    Following,
    OnlyCandidate,
    Preroll,
    Cached,
    Nearest(usize, u64),
}

impl<K> Slot<K> {
    fn follows(&self, last: Option<&i64>) -> bool {
        last.is_some_and(|t| self.cursor == Some(t.saturating_add(1)))
    }

    fn wants_to_grow(&self, want: usize) -> bool {
        self.threads > 0
            && self.threads < want
            && (self.threads < self.requested_threads || !self.follows(self.plan.lookahead.last()))
    }

    fn playback_affinity(
        &self,
        region: &Region,
        index: usize,
        next: i64,
        wanted: &HashSet<i64>,
    ) -> Option<Affinity> {
        let preroll = region.required.is_empty();
        let cursor = match self.state {
            ReaderState::Decoding { at, .. } if !self.converting => {
                if at == next {
                    return Some(if preroll {
                        Affinity::Preroll
                    } else {
                        Affinity::Decoding
                    });
                }
                let after = at.saturating_add(1);
                if after != next
                    && (at > next || wanted.contains(&at))
                    && !region.required.contains(&at)
                    && !region.lookahead.contains(&at)
                {
                    return None;
                }
                Some(after)
            }
            _ => self.cursor,
        };
        if region.merged
            && region.required.first().is_some_and(|at| next < *at)
            && self.follows(region.required.iter().chain(&region.lookahead).max())
        {
            return Some(Affinity::Cached);
        }
        Some(if cursor != Some(next) {
            Affinity::Nearest(index, cursor.map_or(u64::MAX, |c| c.abs_diff(next)))
        } else if preroll {
            Affinity::Preroll
        } else if matches!(self.state, ReaderState::Decoding { .. }) {
            Affinity::Following
        } else {
            Affinity::Ready
        })
    }
}

/// One region of demand on a source, served by one reader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Region {
    pub(crate) required: Vec<i64>,
    pub(crate) lookahead: Vec<i64>,
    /// Amendment R41: a fallback region, two or more of one source's
    /// playheads on one reader. Within a job it decodes forward only;
    /// across jobs it may rewind once (`merged_rewinds`).
    pub(crate) merged: bool,
}

impl Region {
    fn first(&self) -> i64 {
        let first = self.required.iter().chain(&self.lookahead).min();
        first.copied().unwrap_or(0)
    }

    fn first_missing<F>(&self, ring: Option<&BTreeMap<i64, F>>) -> Option<i64> {
        self.required
            .iter()
            .chain(&self.lookahead)
            .copied()
            .find(|at| !ring.is_some_and(|cache| cache.contains_key(at)))
    }
}

/// What a reader does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Decode `at` under `bytes` reserved (K-1): the reader's drop guard
    /// owns them from here.
    Decode {
        at: i64,
        version: u64,
        bytes: usize,
        /// Amendment R53 [S2c]: `at` is a refill's t and this its window's
        /// start: decode [from, at], convert `at` only, keep the rest.
        from: Option<i64>,
        /// Amendment R54 (K-1): f, the converted frame's exact size; `bytes`
        /// may be more (an unconverted window frame's max(f, d)), the excess
        /// released once the frame is converted.
        size: usize,
        /// Amendment R57 [S2c]: first drop the kept frames outside these
        /// times, [low, bound] (their reservations are in `bytes`, released
        /// with the excess).
        discard: Option<(i64, i64)>,
    },
    /// H-5: queue for `want` permits, then open at the grant.
    Open {
        want: usize,
    },
    /// H-5: close the decoder and release its permits (a `shrink`, or a
    /// short reader closing before it grows).
    Close,
    /// Amendment R59 [S2c]: a discard-only job, for a reader holding
    /// discarded kept frames with no decode to start: drop those outside
    /// `keep`, [low, bound], then release `bytes`, their K-1 charges.
    Discard {
        keep: (i64, i64),
        bytes: usize,
    },
    Wait {
        until: Duration,
    },
    Retire,
}

/// What a post or an assignment hands back: readers to start, and what
/// was removed, to drop after unlock.
pub(crate) struct Posted<K, F> {
    pub(crate) spawn: Vec<(u64, K)>,
    /// H-5: readers in `PermitWait` whose demand is obsolete: their
    /// tickets are cancelled in `Permits`, after unlock.
    pub(crate) cancel: Vec<u64>,
    /// Idle readers the assignment retired (they need a `work` wake).
    pub(crate) retired: bool,
    pub(crate) dropped: (Vec<F>, Vec<MediaError>),
}

/// K-1: what the scheduler reads of a frame: its reservation's bytes, and
/// whether anything besides the ring holds it (pinned, K-5).
pub(crate) trait Weighed: Clone {
    fn bytes(&self) -> usize;
    fn pinned(&self) -> bool;
}

/// K-2's outcome for the current job's required set.
pub(crate) enum Admission<F> {
    /// Reserved; `generated` bytes (K-1's rasters) now belong to the caller.
    Ready { generated: usize },
    /// Draining: evicted lookahead (drop after unlock) and the readers
    /// whose lookahead decodes to stop; wait on `ready`, then admit again.
    Wait { evicted: Vec<F>, stop: Vec<u64> },
}

fn paired_backward_cut(
    continuing: &Region,
    incoming: &Region,
    outgoing: &Region,
    continuing_first: bool,
    lookahead: &[i64],
) -> bool {
    if continuing.required.len() != 1
        || !incoming.required.is_empty()
        || outgoing.required.len() != 1
        || continuing.lookahead.len() != outgoing.lookahead.len() + incoming.lookahead.len()
    {
        return false;
    }
    let cutting = outgoing.lookahead.iter().chain(&incoming.lookahead);
    let pairs = continuing.lookahead.iter().zip(cutting);
    pairs
        .flat_map(|(a, b)| if continuing_first { [a, b] } else { [b, a] })
        .eq(lookahead)
}

fn regions(required: &[i64], lookahead: &[i64], paired: bool) -> (Vec<Region>, u64) {
    let mut times: Vec<(i64, bool)> = required.iter().map(|t| (*t, true)).collect();
    times.extend(lookahead.iter().map(|t| (*t, false)));
    times.sort_by_key(|(t, required)| (*t, !required));
    times.dedup_by_key(|(t, _)| *t);
    let mut runs: Vec<Region> = Vec::new();
    let mut last: Option<(i64, bool)> = None;
    for (t, required) in times {
        let continues = last.is_some_and(|(last, last_required)| {
            t - last <= REGION_GAP && (last_required || !required)
        });
        if !continues {
            runs.push(Region::default());
        }
        let run = runs.last_mut().expect("a run");
        if required {
            run.required.push(t);
        } else {
            run.lookahead.push(t);
        }
        last = Some((t, required));
    }
    if let [outgoing, incoming, inset] = runs.as_mut_slice()
        && !outgoing.required.is_empty()
        && incoming.required.is_empty()
        && let Some(inset_start) = inset.required.first()
        && inset.lookahead.len() >= outgoing.lookahead.len() + incoming.lookahead.len()
        && lookahead.iter().filter(|t| *t < inset_start).is_sorted()
    {
        outgoing.lookahead.append(&mut incoming.lookahead);
        outgoing.merged = true;
        runs.remove(1);
        return (runs, 1);
    }
    if paired
        && let [continuing, incoming, outgoing] = runs.as_mut_slice()
        && paired_backward_cut(
            continuing,
            incoming,
            outgoing,
            required.first() == continuing.required.first(),
            lookahead,
        )
    {
        outgoing.lookahead.append(&mut incoming.lookahead);
        outgoing.merged = true;
        runs.remove(1);
        return (runs, 1);
    }
    runs.sort_by_key(|run| run.required.is_empty());
    let mut folds = 0;
    if runs.len() > READERS_PER_SOURCE {
        let rest = runs.split_off(READERS_PER_SOURCE);
        folds = u64::try_from(rest.len()).unwrap_or(u64::MAX);
        let second = &mut runs[READERS_PER_SOURCE - 1];
        for run in rest {
            second.required.extend(run.required);
            second.lookahead.extend(run.lookahead);
        }
        second.required.sort_unstable();
        let last = second.required.last().copied().unwrap_or(i64::MIN);
        second.lookahead.retain(|t| *t > last);
        second.lookahead.sort_unstable();
        second.merged = true;
    }
    (runs, folds)
}

#[cfg(test)]
pub(crate) fn plan_regions<K: Clone + Eq>(
    demand: &[(K, Vec<i64>, Vec<i64>)],
    limit: usize,
) -> Option<Planned<K>> {
    plan_playback(demand, limit, &[])
}

/// What [`plan_playback`] planned: the regions, and the fallbacks taken to
/// fit them (each a merged region, Amendment R41).
pub(crate) struct Planned<K> {
    pub(crate) regions: Vec<(K, Region)>,
    /// R38: required regions merged to fit the reader limit R.
    pub(crate) merged: u64,
    /// Amendment R41: runs folded past H-1's two readers per source.
    pub(crate) folded: u64,
}

/// H-1/H-5: the regions a job's demand needs, within `limit` readers, and
/// the merges and H-1 folds fitting them took. Over the limit (R38, review B F3),
/// lookahead-only regions go first; only then, as a last resort, are two of
/// one source's required regions merged, the nearest pair first, keeping
/// only the lookahead past the merged region's last required time, so its
/// reader decodes forward only within the job. Across jobs its playheads
/// advance, so it may rewind once per job (Amendment R41: counted in
/// `merged_rewinds`). `None` means more distinct required sources than
/// readers: the frame renders synchronously (K-3).
pub(crate) fn plan_playback<K: Clone + Eq>(
    demand: &[(K, Vec<i64>, Vec<i64>)],
    limit: usize,
    paired_sources: &[K],
) -> Option<Planned<K>> {
    let needed = demand
        .iter()
        .filter(|(_, required, _)| !required.is_empty());
    if needed.count() > limit {
        return None;
    }
    let mut folded = 0u64;
    let mut per_source: Vec<(K, Vec<Region>)> = Vec::with_capacity(demand.len());
    for (key, required, lookahead) in demand {
        let (runs, folds) = regions(required, lookahead, paired_sources.contains(key));
        folded += folds;
        per_source.push((key.clone(), runs));
    }
    let count = |sources: &[(K, Vec<Region>)]| sources.iter().map(|(_, r)| r.len()).sum::<usize>();
    if count(&per_source) > limit {
        for (_, runs) in &mut per_source {
            runs.retain(|run| !run.required.is_empty());
        }
    }
    let mut merged = 0u64;
    while count(&per_source) > limit {
        let Some((source, index)) = nearest_pair(&per_source) else {
            break; // unreachable: one region per required source fits
        };
        let runs = &mut per_source[source].1;
        let later = runs.remove(index);
        let earlier = &mut runs[index - 1];
        earlier.required.extend(later.required);
        earlier.required.sort_unstable();
        let last = earlier.required.last().copied().unwrap_or(i64::MIN);
        earlier.lookahead.extend(later.lookahead);
        earlier.lookahead.retain(|t| *t > last);
        earlier.lookahead.sort_unstable();
        earlier.merged = true;
        merged += 1;
    }
    let mut all: Vec<(K, Region)> = (per_source.into_iter())
        .flat_map(|(key, runs)| runs.into_iter().map(move |run| (key.clone(), run)))
        .collect();
    all.sort_by_key(|(_, run)| run.required.is_empty());
    Some(Planned {
        regions: all,
        merged,
        folded,
    })
}

/// R38: the two adjacent required regions of one source nearest in time
/// (the later's first required time less the earlier's last), as the
/// source's index and the later region's; ties go to the earliest.
fn nearest_pair<K>(per_source: &[(K, Vec<Region>)]) -> Option<(usize, usize)> {
    let pairs = per_source
        .iter()
        .enumerate()
        .flat_map(|(source, (_, runs))| {
            (1..runs.len()).map(move |index| {
                let earlier = runs[index - 1].required.last().copied().unwrap_or(0);
                let later = runs[index].required.first().copied().unwrap_or(0);
                (later.saturating_sub(earlier).max(0), source, index)
            })
        });
    pairs.min().map(|(_, source, index)| (source, index))
}

/// H-2/H-3: the readers' shared state: plans, states, the rings of decoded
/// frames per source and the failures of the current plan version.
#[derive(Clone)]
pub(crate) struct Readers<K, F> {
    version: u64,
    /// H-5: P, the permit pool.
    pool: usize,
    limit: usize,
    /// H-5: the current plan's w.
    want: usize,
    next_id: u64,
    pub(crate) slots: Vec<Slot<K>>,
    rings: HashMap<K, BTreeMap<i64, F>>,
    failures: Frames<K, (u64, MediaError)>,
    required: FrameSet<K>,
    continuation: FrameSet<K>,
    wanted: HashMap<K, HashSet<i64>>,
    /// Required regions no reader could take yet (no free slot).
    pending: Vec<(K, Region)>,
    /// K-1: C, and the bytes reserved now (every owner's); `peak` is I12's
    /// witness.
    budget: usize,
    live: usize,
    peak: usize,
    /// The current plan's frame bytes per source (f at the proxy raster).
    sizes: HashMap<K, usize>,
    /// K-2: required frames reserved and not yet decoding.
    reserved: Frames<K, usize>,
    /// K-2: no lookahead is admitted while the required set waits.
    draining: bool,
    /// The job's generated rasters (G) and required bytes (H).
    generated: usize,
    required_bytes: usize,
    /// K-2: lookahead refusals, once per source per plan.
    pub(crate) starved: u64,
    /// R38 (review B F3): required regions merged to fit the reader limit.
    pub(crate) regions_merged: u64,
    /// Amendment R41: runs folded past H-1's two readers per source.
    pub(crate) regions_folded: u64,
    /// Amendment R41: decodes by a merged region's reader at or before the
    /// time it decoded last (a backward seek).
    pub(crate) merged_rewinds: u64,
    starved_keys: HashSet<K>,
    /// K-5 (review B F4): per source, its last required times and the
    /// direction its demand travels, for eviction (bounded, U-1).
    travel: SourceMemory<K, (Vec<i64>, Travel)>,
    /// S-3 [S2c]: the backward windows the current plan holds: their ring
    /// frames stay across posts while their source is in the plan (one
    /// entry per planned source at most).
    windows: Windows<K>,
    /// Amendment R54 (K-1): per held window's source, an unconverted window
    /// frame's reservation, max(f, d) (d: its decoded frame, kept).
    kept_sizes: HashMap<K, usize>,
    /// Amendment R64 [S2c] (F8): the current plan's times a reader keeps
    /// decoded that another reader will decode (B, the fallback: a keeper
    /// that is retiring or detached, or wanted by a kept region of its
    /// own); `kept_handoffs` counts each as it is decoded again.
    handoff: FrameSet<K>,
    pub(crate) kept_handoffs: u64,
}

impl<K, F> Default for Readers<K, F> {
    fn default() -> Self {
        Self::new(std::thread::available_parallelism().map_or(1, usize::from))
    }
}

impl<K, F> Readers<K, F> {
    /// Readers for P = `pool`: R = clamp(P, 1, 8).
    pub(crate) fn new(pool: usize) -> Self {
        Self {
            version: 0,
            pool: pool.max(1),
            limit: reader_limit(pool),
            want: 1,
            next_id: 0,
            slots: Vec::new(),
            rings: HashMap::new(),
            failures: Frames::default(),
            required: FrameSet::default(),
            continuation: FrameSet::default(),
            wanted: HashMap::new(),
            pending: Vec::new(),
            budget: usize::MAX,
            live: 0,
            peak: 0,
            sizes: HashMap::new(),
            reserved: Frames::default(),
            draining: false,
            generated: 0,
            required_bytes: 0,
            starved: 0,
            regions_merged: 0,
            regions_folded: 0,
            merged_rewinds: 0,
            starved_keys: HashSet::new(),
            travel: SourceMemory::default(),
            windows: HashMap::new(),
            kept_sizes: HashMap::new(),
            handoff: FrameSet::default(),
            kept_handoffs: 0,
        }
    }

    /// K-1: C for this path.
    pub(crate) const fn with_budget(mut self, budget: usize) -> Self {
        self.budget = budget;
        self
    }

    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    /// K-1: bytes reserved now, and the most ever (I12: both ≤ C).
    #[cfg(test)]
    pub(crate) const fn live(&self) -> (usize, usize) {
        (self.live, self.peak)
    }

    #[cfg(test)]
    pub(crate) const fn draining(&self) -> bool {
        self.draining
    }

    /// K-3: whether a required set of `bytes` fits in C at all.
    pub(crate) const fn fits(&self, bytes: usize) -> bool {
        bytes <= self.budget
    }

    /// K-1: a drop guard's bytes come back (its last owner went).
    pub(crate) const fn release(&mut self, bytes: usize) {
        self.live = self.live.saturating_sub(bytes);
    }

    /// R38 D3: charge `bytes` of rasters another path already cached, if
    /// they fit in C beside everything live and no required set is
    /// draining; `false`: the caller drops them instead.
    pub(crate) fn adopt(&mut self, bytes: usize) -> bool {
        !self.draining && self.reserve(bytes, self.budget)
    }

    /// K-1: reserve `bytes` if live stays ≤ `limit`.
    fn reserve(&mut self, bytes: usize, limit: usize) -> bool {
        Self::reserve_in(&mut self.live, &mut self.peak, bytes, limit)
    }

    /// `reserve` over the two counters it changes, so `admit` can reserve
    /// while it still borrows the required frames' source keys.
    fn reserve_in(live: &mut usize, peak: &mut usize, bytes: usize, limit: usize) -> bool {
        let fits = live.checked_add(bytes).is_some_and(|next| next <= limit);
        if fits {
            *live += bytes;
            *peak = (*peak).max(*live);
        }
        fits
    }

    #[cfg(test)]
    pub(crate) const fn version(&self) -> u64 {
        self.version
    }
}

impl<K: Clone + Eq + Hash, F: Weighed> Readers<K, F> {
    fn slot(&mut self, id: u64) -> Option<&mut Slot<K>> {
        self.slots.iter_mut().find(|slot| slot.id == id)
    }

    /// H-3: a new plan version for a job's regions, with its sources' f
    /// and G (K-2). Every older failure and every ring frame outside the new
    /// plan is removed (returned); regions go to the nearest free reader of
    /// their source, then to new readers.
    pub(crate) fn post(
        &mut self,
        regions: Vec<(K, Region)>,
        plan: (HashMap<K, usize>, usize),
        now: Duration,
    ) -> Posted<K, F> {
        self.post_within(regions, plan, &[], now, |_| false)
    }

    /// [`Self::post`], its continued windows fitted in the room `detached`
    /// readers leave ([`Self::room`], Amendment R62).
    #[allow(
        clippy::too_many_lines,
        reason = "one atomic plan/accounting transition"
    )]
    fn post_within(
        &mut self,
        regions: Vec<(K, Region)>,
        (sizes, generated): (HashMap<K, usize>, usize),
        detached: &[u64],
        now: Duration,
        stopping: impl Fn(u64) -> bool,
    ) -> Posted<K, F> {
        self.version += 1;
        let version = self.version;
        (self.required, self.wanted) = (FrameSet::default(), HashMap::new());
        (self.sizes, self.generated) = (sizes, generated);
        self.starved_keys.clear();
        let mut points: HashMap<K, Vec<i64>> = HashMap::new();
        for (key, region) in &regions {
            let wanted = self.wanted.entry(key.clone()).or_default();
            wanted.extend(region.required.iter().chain(&region.lookahead));
            self.required
                .extend_times(key, region.required.iter().copied());
            let key_points = points.entry(key.clone()).or_default();
            key_points.extend(&region.required);
        }
        // K-5: a source's travel follows its required times; a source
        // without them keeps its direction.
        for (key, points) in points.into_iter().filter(|(_, p)| !p.is_empty()) {
            let (last, travel) = self
                .travel
                .get_or_insert_with(key, || (Vec::new(), Travel::Forward));
            *travel = follow(*travel, last, &points);
            *last = points;
        }
        let errors = self
            .failures
            .drain_values()
            .map(|(_, error)| error)
            .collect();
        let (mut continued, bounds) = self.continued(&regions);
        let room = self.room(detached);
        let keep = self.fit_continued(&mut continued, &bounds, room);
        self.continuation = FrameSet::default();
        for (key, kept) in &continued {
            let optional = kept
                .iter()
                .copied()
                .filter(|at| !self.required.contains(key, *at));
            self.continuation.extend_times(key, optional);
        }
        for (key, kept) in &continued {
            self.required.extend_times(key, kept.iter().copied());
            self.wanted.entry(key.clone()).or_default().extend(kept);
        }
        self.discard_outside(&keep);
        // Reservations of frames no longer required return at once.
        let required = &self.required;
        let gone = (self.reserved).remove_where(|key, at| !required.contains(key, at));
        let released: usize = gone.into_iter().sum();
        self.release(released);
        self.windows.retain(|key, _| self.wanted.contains_key(key));
        self.recharge();
        self.required_bytes = self.required_set_bytes();
        let mut frames = Vec::new();
        let (wanted, windows) = (&self.wanted, &self.windows);
        self.rings.retain(|key, ring| {
            let keep = wanted.get(key);
            // S-3 [S2c]: a held window's frames stay with its source.
            let window = windows.get(key).map(|(start, end)| *start..=*end);
            let held = |t: &i64| window.as_ref().is_some_and(|window| window.contains(t));
            let kept = |t: &i64| keep.is_some_and(|keep| keep.contains(t) || held(t));
            let gone = ring.extract_if(.., |t, _| !kept(t));
            frames.extend(gone.map(|(_, frame)| frame));
            !ring.is_empty()
        });
        for slot in &mut self.slots {
            slot.plan = Plan {
                version,
                ..Plan::default()
            };
            slot.floor = None;
        }
        self.pending.clear();
        let regions_len = regions.len();
        // Amendment R54 [S2c]: a continued window's kept frames join the
        // source's first region with required times.
        let regions: Vec<(K, Region, Option<Vec<i64>>)> = (regions.into_iter())
            .map(|(key, mut region)| {
                let kept = (!region.required.is_empty())
                    .then(|| continued.remove(&key))
                    .flatten();
                if let Some(kept) = &kept {
                    region.required.extend(kept);
                }
                (key, region, kept)
            })
            .collect();
        let readers = self.preferred_readers(&regions, detached, stopping);
        for (index, (key, region, kept)) in regions.into_iter().enumerate() {
            let first = region.first();
            let free = match readers[index] {
                Some(id) => self.slots.iter_mut().find(|slot| slot.id == id),
                None => self
                    .slots
                    .iter_mut()
                    .filter(|slot| slot.key == key && slot.state != ReaderState::Retiring)
                    .filter(|slot| !readers.contains(&Some(slot.id)))
                    .filter(|slot| slot.plan.required.is_empty() && slot.plan.lookahead.is_empty())
                    .min_by_key(|slot| {
                        let near = slot.cursor.map_or(u64::MAX, |c| c.abs_diff(first));
                        (!slot.retained.contains(&first), near)
                    }),
            };
            let window = self.windows.get(&key).copied();
            match free {
                Some(slot) => slot.plan = plan(version, region, window, kept.as_deref()),
                None => self.pending.push((key, region)),
            }
        }
        self.hand_off(detached);
        self.want = want(self.pool, regions_len);
        Posted {
            dropped: (frames, errors),
            ..self.assign(now)
        }
    }

    /// Amendment R63 [S2c] (K-1, the one charge rule; F1): at a post, a
    /// reservation an earlier plan made below this plan's charge (a frame
    /// now in a held window below its t) returns; admission reserves it
    /// again at its charge.
    fn recharge(&mut self) {
        let short: Vec<(K, i64)> = (self.reserved.iter())
            .filter(|(key, at, bytes)| **bytes < self.frame_bytes(key, *at))
            .map(|(key, at, _)| (key.clone(), at))
            .collect();
        let raised: usize = (short.iter())
            .filter_map(|(key, at)| self.reserved.remove(key, *at))
            .sum();
        self.release(raised);
        // Amendment R64 [S2c] (K-1, the one charge rule): one above it
        // (a window this plan no longer holds) returns the excess, unless a
        // reader keeps the time decoded (max(charge, d) while kept).
        let over: Vec<((K, i64), usize)> = (self.reserved.iter())
            .filter_map(|(key, at, bytes)| {
                let most = self.kept_charge(key, at);
                (*bytes > most).then(|| ((key.clone(), at), most))
            })
            .collect();
        let mut excess = 0usize;
        for ((key, at), most) in over {
            if let Some(bytes) = self.reserved.get_mut(&key, at) {
                excess = excess.saturating_add(*bytes - most);
                *bytes = most;
            }
        }
        self.release(excess);
    }

    fn preferred_readers(
        &self,
        regions: &[(K, Region, Option<Vec<i64>>)],
        detached: &[u64],
        stopping: impl Fn(u64) -> bool,
    ) -> Vec<Option<u64>> {
        let withdrawing = |slot: &Slot<K>| {
            matches!(slot.state, ReaderState::Decoding { .. }) && stopping(slot.id)
        };
        let mut wants = Vec::new();
        for (index, (key, region, _)) in regions.iter().enumerate() {
            let active = self
                .slots
                .iter()
                .filter(|slot| &slot.key == key && slot.state != ReaderState::Retiring)
                .filter(|slot| !detached.contains(&slot.id));
            let preroll = region.required.is_empty();
            let spare = || {
                let required = regions
                    .iter()
                    .filter(|(other, r, _)| other == key && !r.required.is_empty())
                    .count();
                active.clone().filter(|slot| !withdrawing(slot)).count() > required
            };
            let playback = regions
                .iter()
                .any(|(other, r, _)| other == key && !r.lookahead.is_empty());
            let next = if playback && (!preroll || spare()) {
                region.first_missing(self.rings.get(key))
            } else {
                None
            };
            let first = wants.len();
            for slot in active {
                let kept =
                    |times: &[i64]| times.iter().filter(|t| slot.retained.contains(t)).count();
                let required = kept(&region.required);
                let all = required + kept(&region.lookahead);
                let affinity = if all > 0 {
                    Affinity::Kept(Reverse(required), Reverse(all))
                } else if !playback || withdrawing(slot) {
                    continue;
                } else if let Some(next) = next {
                    let Some(rank) = slot.playback_affinity(region, index, next, &self.wanted[key])
                    else {
                        continue;
                    };
                    rank
                } else if !preroll
                    && slot.follows(region.lookahead.last().or(region.required.last()))
                {
                    Affinity::Cached
                } else {
                    continue;
                };
                wants.push((affinity, index, slot.id));
            }
            if !preroll && let [(rank @ Affinity::Nearest(..), _, _)] = &mut wants[first..] {
                *rank = Affinity::OnlyCandidate;
            }
        }
        wants.sort_unstable();
        let mut assigned = vec![None; regions.len()];
        let mut taken = HashSet::new();
        for (_, index, id) in wants {
            if assigned[index].is_none() && taken.insert(id) {
                assigned[index] = Some(id);
            }
        }
        assigned
    }

    /// Amendment R64 [S2c] (F8, B: the fallback): a time a reader keeps
    /// decoded that the plan gave another reader (or a waiting region) is
    /// decoded again there. A live reader's kept times outside its new
    /// plan go out through a discard, their reservations riding it (R57,
    /// R59): the time is then missing, and admission reserves it for its
    /// new reader. A retiring or detached reader's stay with it (F3: its
    /// charges do not grow after detention decided), D13's gap. So is a
    /// time a busy reader's pending discard drops (an earlier post's), its
    /// decoder keeping it until it serves the discard. Each such time is
    /// counted when it is decoded again (`kept_handoffs`).
    fn hand_off(&mut self, detached: &[u64]) {
        self.handoff.clear();
        let wanted = &self.wanted;
        for slot in &mut self.slots {
            let own: Vec<i64> = (slot.plan.required.iter())
                .chain(&slot.plan.lookahead)
                .copied()
                .filter(|at| slot.retained.contains(at))
                .collect();
            let elsewhere = |at: &i64| {
                !own.contains(at)
                    && wanted
                        .get(&slot.key)
                        .is_some_and(|wanted| wanted.contains(at))
            };
            // A time its pending discard drops is handed off too (its
            // decoder still keeps it), unless its own plan wants it back;
            // so is one a dispatched discard drops until it is served
            // (Amendment R66, F14).
            let planned =
                |at: &&i64| slot.plan.required.contains(at) || slot.plan.lookahead.contains(at);
            let dropping = (slot.dropping.iter())
                .chain(&slot.dispatched)
                .filter(|at| !planned(at));
            let dropped: Vec<i64> = dropping.copied().filter(elsewhere).collect();
            self.handoff
                .extend_times(&slot.key, dropped.iter().copied());
            let handed: Vec<i64> = slot.retained.iter().copied().filter(elsewhere).collect();
            if handed.is_empty() {
                continue;
            }
            self.handoff.extend_times(&slot.key, handed.iter().copied());
            if slot.state == ReaderState::Retiring || detached.contains(&slot.id) {
                continue;
            }
            let low = own.iter().min().copied().unwrap_or(i64::MAX);
            let bound = own.iter().max().copied().unwrap_or(i64::MIN);
            let gone: Vec<i64> = (slot.retained.iter())
                .copied()
                .filter(|at| !(low..=bound).contains(at))
                .collect();
            for at in gone {
                slot.retained.remove(&at);
                slot.dropping.insert(at);
                if let Some(bytes) = self.reserved.remove(&slot.key, at) {
                    slot.discarding = slot.discarding.saturating_add(bytes);
                }
            }
            let narrowed = |(l, b): (i64, i64)| (l.max(low), b.min(bound));
            slot.discard = Some(slot.discard.map_or((low, bound), narrowed));
        }
    }

    /// Amendment R54 [S2c]: per held window whose source the job requires
    /// only inside it ([start, t]), the window times a reader keeps decoded
    /// and the ring lacks, descending: they stay required (with their
    /// reservations), so the window keeps converting after the step. A job
    /// requiring a time of the source outside its window cancels them.
    /// Amendment R57 [S2c]: only those below the job's own times t′ (its
    /// largest, the bound, returned per source): nearest first, never above.
    fn continued(&self, regions: &[(K, Region)]) -> (HashMap<K, Vec<i64>>, HashMap<K, i64>) {
        let (mut continued, mut bounds) = (HashMap::new(), HashMap::new());
        for (key, (start, t)) in &self.windows {
            let own: Vec<i64> = (regions.iter())
                .filter(|(k, _)| k == key)
                .flat_map(|(_, region)| region.required.iter().copied())
                .collect();
            let Some(bound) = own.iter().max().copied() else {
                continue;
            };
            if !own.iter().all(|at| (start..=t).contains(&at)) {
                continue;
            }
            bounds.insert(key.clone(), bound);
            let ring = self.rings.get(key);
            let mut kept: Vec<i64> = (self.slots.iter())
                .filter(|slot| &slot.key == key)
                .flat_map(|slot| slot.retained.iter().copied())
                .filter(|at| (*start..bound).contains(at) && !own.contains(at))
                .filter(|at| !ring.is_some_and(|ring| ring.contains_key(at)))
                .collect();
            kept.sort_unstable_by(|a, b| b.cmp(a));
            kept.dedup();
            if !kept.is_empty() {
                continued.insert(key.clone(), kept);
            }
        }
        (continued, bounds)
    }

    /// Amendment R61 [S2c] (K-3): the continued windows join the required
    /// set only as far as it fits in C beside G: each source's nearest its
    /// t first, one step of every source at a time, down to none (t alone).
    /// Amendment R62 [S2c]: in `room`, C less the detached readers' charges
    /// ([`Self::room`], as detention decides).
    /// Returns per window source the kept times that stay, [low, bound]
    /// (its bound t′): `low` is the lowest time it still requires if its
    /// continuation was cut, `i64::MIN` otherwise. Call with the job's own
    /// required set (before the continuation joins it).
    fn fit_continued(
        &self,
        continued: &mut HashMap<K, Vec<i64>>,
        bounds: &HashMap<K, i64>,
        room: usize,
    ) -> HashMap<K, (i64, i64)> {
        // Amendment R66 [S2c] (F13): each frame at the charge admission
        // reserves it at, max(f, d) for a time a reader still keeps.
        let mut set = (self.required.iter())
            .map(|(key, at, ())| self.kept_charge(key, at))
            .fold(self.generated, usize::saturating_add);
        let depth = continued.values().map(Vec::len).max().unwrap_or(0);
        let mut fit = depth;
        for level in 0..depth {
            let bytes = (continued.iter())
                .filter_map(|(key, kept)| kept.get(level).map(|at| self.kept_charge(key, *at)))
                .fold(0, usize::saturating_add);
            let Some(next) = set.checked_add(bytes).filter(|next| *next <= room) else {
                fit = level;
                break;
            };
            set = next;
        }
        let mut keep = HashMap::new();
        for (key, bound) in bounds {
            let own = self.required.times(key).min();
            let low = match continued.get_mut(key) {
                Some(kept) if kept.len() > fit => {
                    kept.truncate(fit);
                    kept.last().copied().or(own).unwrap_or(*bound)
                }
                _ => i64::MIN,
            };
            keep.insert(key.clone(), (low, *bound));
        }
        continued.retain(|_, kept| !kept.is_empty());
        keep
    }

    /// Amendment R57 [S2c]: per source and its bound t′, every reader's kept
    /// frames above t′ leave the pass (never converted); their reservations
    /// move to the reader, released once its decoder has dropped them (K-1).
    /// Amendment R61: so do those below `low`, a cut continuation's.
    fn discard_outside(&mut self, keep: &HashMap<K, (i64, i64)>) {
        for slot in &mut self.slots {
            let Some((low, bound)) = keep.get(&slot.key).copied() else {
                continue;
            };
            // Amendment R63 [S2c] (F3): a retiring reader's kept frames stay
            // with their reservations until it closes; moving them onto it
            // after detention decided would detain the plan's own frames.
            if slot.state == ReaderState::Retiring {
                continue;
            }
            let gone: Vec<i64> = (slot.retained.iter())
                .copied()
                .filter(|at| !(low..=bound).contains(at))
                .collect();
            if gone.is_empty() {
                continue;
            }
            for at in gone {
                slot.retained.remove(&at);
                slot.dropping.insert(at);
                if let Some(bytes) = self.reserved.remove(&slot.key, at) {
                    slot.discarding = slot.discarding.saturating_add(bytes);
                }
            }
            let narrowed = |(l, b): (i64, i64)| (l.max(low), b.min(bound));
            slot.discard = Some(slot.discard.map_or((low, bound), narrowed));
        }
    }

    /// Amendment R54 (K-1): a required frame's reservation: max(f, d) for a
    /// held window's frame below its t (its decoded frame may be kept), f
    /// otherwise.
    fn frame_bytes(&self, key: &K, at: i64) -> usize {
        let f = self.sizes.get(key).copied().unwrap_or(0);
        charge((&self.windows, &self.kept_sizes), f, key, at)
    }

    /// Amendment R64 / R66 [S2c] (K-1, the one charge rule; F11, F13): a
    /// frame's charge while a reader keeps it decoded, max(charge, d); its
    /// charge otherwise. A reservation is never above it, and admission
    /// reserves a missing frame at it.
    fn kept_charge(&self, key: &K, at: i64) -> usize {
        let charge = self.frame_bytes(key, at);
        let kept = (self.slots.iter()).any(|slot| slot.key == *key && slot.retained.contains(&at));
        if kept {
            charge.max(self.kept_sizes.get(key).copied().unwrap_or(0))
        } else {
            charge
        }
    }

    /// K-2: H, the required frames' reservations.
    fn required_set_bytes(&self) -> usize {
        (self.required.iter())
            .map(|(key, at, ())| self.frame_bytes(key, at))
            .fold(0, usize::saturating_add)
    }

    /// Amendment R54 (K-1): `key`'s decoded frames at `times` are gone (the
    /// decoder dropped them): their reservations shrink to f. Amendment R62
    /// [S2c]: only once no reader keeps one (the caller's reader has already
    /// let them go): a time another reader of the source still keeps decoded
    /// keeps its max(f, d) until that reader drops it too.
    fn unkept(&mut self, key: &K, times: BTreeSet<i64>) {
        let mut excess = 0usize;
        let slots = &self.slots;
        let kept =
            |at: i64| (slots.iter()).any(|slot| slot.key == *key && slot.retained.contains(&at));
        let times: Vec<i64> = times.into_iter().filter(|at| !kept(*at)).collect();
        for at in times {
            // Amendment R63 [S2c] (F5): to the one charge rule's, not f (a
            // held window's frame below its t stays max(f, d)).
            let charge = self.frame_bytes(key, at);
            if let Some(bytes) = self.reserved.get_mut(key, at) {
                excess = excess.saturating_add(bytes.saturating_sub(charge));
                *bytes = (*bytes).min(charge);
            }
        }
        self.release(excess);
    }

    /// Amendment R54 [S2c]: reader `id`'s refill of `t` (its decode in
    /// flight, under plan `version`) kept the window's decoded frames from
    /// `kept_from` (`None`: none). The window is clipped to them: times
    /// below leave its plan, the job's required set and the held window,
    /// and their reservations return. Amendment R61 [S2c]: only while that
    /// plan is current. A refill a newer post superseded clips only the
    /// reader's kept times (what its decoder holds); the newer plan's
    /// window and explicit targets stay as posted; R75 D14 removes only
    /// unavailable optional continuation belonging to this refill, by the
    /// exact `kept` times. A current refill still clips by `kept_from`,
    /// which covers times left to the ring (R63 F2).
    #[cfg(test)]
    pub(crate) fn refilled(&mut self, id: u64, frame: (i64, u64), kept_from: Option<i64>) {
        let kept = (kept_from.unwrap_or(frame.0)..frame.0).collect();
        self.refilled_exact(id, frame, kept_from, &kept);
    }

    pub(crate) fn refilled_exact(
        &mut self,
        id: u64,
        (t, version): (i64, u64),
        kept_from: Option<i64>,
        kept: &BTreeSet<i64>,
    ) {
        let Some(slot) = self.slot(id) else {
            return;
        };
        // Amendment R66 [S2c] (K-1): a reader retired while it refilled
        // keeps what its decoder kept too (its one decode was this refill).
        let retiring = slot.state == ReaderState::Retiring;
        if !retiring && slot.state != (ReaderState::Decoding { at: t, version }) {
            return;
        }
        let key = slot.key.clone();
        let from = kept_from.unwrap_or(t).min(t);
        let clipped = slot
            .retained
            .extract_if(.., |at| !kept.contains(at))
            .collect();
        // Amendment R66 [S2c] (F8, B): so are the times its pending
        // discard drops (its decoder kept none below `from`).
        slot.dropping.retain(|at| kept.contains(at));
        let current = !retiring && slot.plan.version == version;
        if !current {
            // Amendment R64 [S2c] (K-1): the times it does not keep shrink
            // to their charge (no reader keeps them decoded).
            if !retiring {
                self.shorten_unavailable(&key, &clipped);
            }
            self.unkept(&key, clipped);
            return;
        }
        let gone: Vec<i64> = (slot.plan.required.iter())
            .copied()
            .filter(|at| *at < from)
            .collect();
        slot.plan.required.retain(|at| *at >= from);
        if let Some((start, end)) = &mut slot.plan.window {
            *start = (*start).max(from);
            debug_assert_eq!(*end, t, "the refill's window");
        }
        if let Some((start, end)) = self.windows.get_mut(&key)
            && *end == t
        {
            *start = (*start).max(from);
        }
        let mut released = 0usize;
        for at in gone {
            self.required.remove(&key, at);
            if let Some(bytes) = self.reserved.remove(&key, at) {
                released = released.saturating_add(bytes);
            }
        }
        self.release(released);
        self.required_bytes = self.required_set_bytes();
    }

    /// D14: only unavailable optional continuation belonging to this refill.
    fn shorten_unavailable(&mut self, key: &K, absent: &BTreeSet<i64>) {
        let gone: HashSet<i64> = absent.iter().copied().filter(|at| {
            self.continuation.contains(key, *at)
                && !self.rings.get(key).is_some_and(|ring| ring.contains_key(at))
                && !self.slots.iter().any(|slot| slot.key == *key &&
                    (slot.retained.contains(at) || slot.dropping.contains(at) || slot.dispatched.contains(at)
                    || matches!(slot.state, ReaderState::Decoding { at: flying, .. } if flying == *at)))
        }).collect();
        for slot in self.slots.iter_mut().filter(|slot| slot.key == *key) {
            slot.plan.required.retain(|at| !gone.contains(at));
        }
        for (source, region) in &mut self.pending {
            if source == key {
                region.required.retain(|at| !gone.contains(at));
            }
        }
        if let Some(wanted) = self.wanted.get_mut(key) {
            wanted.retain(|at| !gone.contains(at));
        }
        let mut released = 0usize;
        for at in gone {
            self.required.remove(key, at);
            self.continuation.remove(key, at);
            if let Some(bytes) = self.reserved.remove(key, at) {
                released += bytes;
            }
        }
        self.release(released);
        self.required_bytes = self.required_set_bytes();
    }

    /// R38 / R41: [`Self::post`] a planned job, counting its merges and
    /// H-1 folds (the preview drains them at Ready). Amendment R62 [S2c]:
    /// beside the readers `detached` (those K-3's detention saw).
    pub(crate) fn post_planned(
        &mut self,
        planned: Planned<K>,
        plan: (HashMap<K, usize>, usize),
        detached: &[u64],
        now: Duration,
        stopping: impl Fn(u64) -> bool,
    ) -> Posted<K, F> {
        self.regions_merged += planned.merged;
        self.regions_folded += planned.folded;
        self.post_within(planned.regions, plan, detached, now, stopping)
    }

    /// S-3 [S2c]: a paused job's backward windows. `steps` holds each
    /// source with one required time t, and its floor (the clip's
    /// in-point); `set` is the job's set (H + G), each source's f in
    /// `sizes`. A step below the source's last required time `last` to a t
    /// not resident refills only within B of it (Amendment R52:
    /// last − B < t < last; a longer jump back seeks as before S-3):
    /// B = clamp(⌊share / f⌋, 1, 16) with share = (C − G − H) / n,
    /// start = max(floor, t − B + 1), and [start, t) joins t's required
    /// times (K-2 charges them; B·f ≤ share keeps the set within C). A
    /// resident t inside its source's window keeps the window (a hit).
    /// Returns the windows to hold and the refills; nothing changes until
    /// [`Self::hold`].
    pub(crate) fn backward(
        &self,
        steps: &[(K, i64, i64)],
        sizes: &HashMap<K, usize>,
        set: usize,
    ) -> (Windows<K>, Vec<(K, Vec<i64>)>) {
        let share = self.budget.saturating_sub(set) / sizes.len().max(1);
        let mut windows = HashMap::new();
        let mut refills = Vec::new();
        for (key, t, floor) in steps {
            let t = *t;
            if (self.rings.get(key)).is_some_and(|ring| ring.contains_key(&t)) {
                let window = self.windows.get(key);
                if let Some(window) = window.filter(|(start, end)| (*start..=*end).contains(&t)) {
                    windows.insert(key.clone(), *window);
                }
                continue;
            }
            // Amendment R53 [S2c]: a step into the held window to a frame a
            // reader keeps decoded (not yet converted), or is converting,
            // keeps the window: that reader converts it, with no refill.
            let held = self
                .windows
                .get(key)
                .filter(|(start, end)| (start..=end).contains(&&t));
            let kept = (self.slots.iter()).any(|slot| {
                let converting = slot.converting
                    && matches!(slot.state, ReaderState::Decoding { at, .. } if at == t);
                slot.key == *key && (converting || slot.retained.contains(&t))
            });
            if let Some(window) = held.filter(|_| kept) {
                windows.insert(key.clone(), *window);
                continue;
            }
            let f = sizes.get(key).copied().unwrap_or(0);
            let frames = share.checked_div(f).unwrap_or(1).clamp(1, WINDOW_FRAMES);
            let b = i64::try_from(frames).unwrap_or(1);
            // Amendment R52: only a step refills, last − B < t < last, with
            // `last` the source's last posted required time (source space)
            // and B this window's own size; a longer jump back seeks.
            let last = self.travel.peek(key);
            let last = last.and_then(|(points, _)| points.iter().max().copied());
            if last.is_none_or(|last| t >= last || t <= last.saturating_sub(b)) {
                continue;
            }
            let back = b - 1;
            let start = t.saturating_sub(back).max(*floor).max(0);
            if start < t {
                windows.insert(key.clone(), (start, t));
                refills.push((key.clone(), (start..t).collect()));
            }
        }
        (windows, refills)
    }

    /// S-3 [S2c]: a paused job's backward windows ([`Self::backward`], `kept`
    /// each step source's max(f, d), `set` the job's set at f for B): each
    /// refill's times join its source's required times in `per_source`.
    /// Amendment R62 [S2c]: returns the windows to hold and the job's set
    /// H + G by [`charge`] over those windows ([`job_bytes`]), what the post
    /// will charge: K-3 decides on it.
    pub(crate) fn backward_job(
        &self,
        steps: &[(K, i64, i64)],
        (sizes, kept): (&HashMap<K, usize>, &HashMap<K, usize>),
        per_source: &mut [(K, Vec<i64>, Vec<i64>)],
        (set, generated): (usize, usize),
    ) -> (Windows<K>, usize) {
        let (windows, refills) = self.backward(steps, kept, set);
        for (key, times) in refills {
            if let Some((_, required, _)) = per_source.iter_mut().find(|(k, ..)| *k == key) {
                required.extend(times);
            }
        }
        let set = self.job_set(per_source, (&windows, kept), sizes, generated);
        (windows, set)
    }

    /// Amendment R63 [S2c] (K-3, F7): the set H + G of the job
    /// `per_source` requires, each frame at the charge it will hold
    /// ([`job_bytes`]): max(f, d) while a reader keeps it decoded, its
    /// [`charge`] under the windows `held` otherwise. K-3 decides on it.
    pub(crate) fn job_set(
        &self,
        per_source: &[(K, Vec<i64>, Vec<i64>)],
        held: (&Windows<K>, &HashMap<K, usize>),
        sizes: &HashMap<K, usize>,
        generated: usize,
    ) -> usize {
        let required =
            (per_source.iter()).flat_map(|(key, times, _)| times.iter().map(move |at| (key, *at)));
        let keeps = |key: &K, at: i64| {
            (self.slots.iter()).any(|slot| slot.key == *key && slot.retained.contains(&at))
        };
        job_bytes(required, held, sizes, generated, keeps)
    }

    /// S-3 [S2c]: the windows the next post holds (a playback job holds
    /// none; a post forgets those of sources it does not plan).
    /// Amendment R54 (K-1): `kept` holds each window source's max(f, d).
    pub(crate) fn hold(&mut self, windows: Windows<K>, kept: HashMap<K, usize>) {
        self.windows = windows;
        self.kept_sizes = kept;
    }

    /// Give waiting regions new readers while slots are free; while one
    /// still waits, obsolete idle readers retire at once. Returns the
    /// readers to start, and the obsolete `PermitWait` readers whose
    /// tickets to cancel (H-5).
    pub(crate) fn assign(&mut self, now: Duration) -> Posted<K, F> {
        let mut spawn = Vec::new();
        let mut index = 0;
        while self.slots.len() < self.limit && index < self.pending.len() {
            // H-1: ≤ 2 readers per source, a retiring one included.
            let key = &self.pending[index].0;
            if self.slots.iter().filter(|slot| slot.key == *key).count() >= READERS_PER_SOURCE {
                index += 1;
                continue;
            }
            let (key, region) = self.pending.remove(index);
            let id = self.next_id;
            self.next_id += 1;
            let window = self.windows.get(&key).copied();
            self.slots.push(Slot {
                id,
                key: key.clone(),
                plan: plan(self.version, region, window, None),
                state: ReaderState::Idle { since: now },
                cursor: None,
                last: None,
                floor: None,
                lookahead_failed: None,
                threads: 0,
                requested_threads: 0,
                cancelled: false,
                flight: 0,
                retained: BTreeSet::new(),
                converting: false,
                discard: None,
                discarding: 0,
                dropping: BTreeSet::new(),
                dispatched: BTreeSet::new(),
            });
            spawn.push((id, key));
        }
        // Lookahead-only regions never wait for a reader.
        self.pending
            .retain(|(_, region)| !region.required.is_empty());
        let mut retired = false;
        if !self.pending.is_empty() {
            for slot in &mut self.slots {
                if obsolete(slot) && matches!(slot.state, ReaderState::Idle { .. }) {
                    slot.state = ReaderState::Retiring;
                    retired = true;
                }
            }
        }
        let mut cancel = Vec::new();
        for slot in &mut self.slots {
            if slot.state == ReaderState::PermitWait && obsolete(slot) && !slot.cancelled {
                slot.cancelled = true;
                cancel.push(slot.id);
            }
        }
        Posted {
            spawn,
            cancel,
            retired,
            dropped: (Vec::new(), Vec::new()),
        }
    }

    /// H-5: the reader `id` left `PermitWait` with `granted` permits
    /// (`None`: its ticket was cancelled or the lane stopped).
    pub(crate) fn granted(&mut self, id: u64, granted: Option<usize>, now: Duration) {
        if let Some(slot) = self.slot(id) {
            (slot.threads, slot.cancelled) = (granted.unwrap_or(0), false);
            if slot.state == ReaderState::PermitWait {
                slot.state = ReaderState::Idle { since: now };
            }
        }
    }

    /// H-5: the reader `id` closed its decoder and released its permits.
    pub(crate) fn closed(&mut self, id: u64) {
        if let Some(slot) = self.slot(id) {
            (slot.threads, slot.cursor, slot.discard) = (0, None, None);
            (slot.dropping, slot.dispatched) = (BTreeSet::new(), BTreeSet::new());
            let dropped = std::mem::take(&mut slot.discarding);
            let (key, gone) = (slot.key.clone(), std::mem::take(&mut slot.retained));
            self.release(dropped);
            self.unkept(&key, gone);
        }
    }

    /// Whether a required region still waits for a reader.
    pub(crate) fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// H-2: the reader `id`'s next step, evaluated under the lock.
    pub(crate) fn next(&mut self, id: u64, now: Duration, shutdown: bool) -> Next {
        let pending = self.waiting();
        let work = self.work_for(id);
        let owed = self.owed(id);
        let want = self.want;
        let others = self.slots.iter().filter(|slot| slot.id != id);
        let ticket = others
            .clone()
            .any(|slot| slot.state == ReaderState::PermitWait);
        let short = others.clone().any(|slot| slot.wants_to_grow(want));
        let free = (self.pool).saturating_sub(self.slots.iter().map(|slot| slot.threads).sum());
        let Some(slot) = self.slot(id) else {
            return Next::Retire;
        };
        // Amendment R62 [S2c]: a reader asking is back: a discard-only job
        // it was given has released its charges (a decode's bytes left its
        // flight when its result came back).
        // Amendment R66 [S2c] (F14): its decoder has served that job.
        if !matches!(slot.state, ReaderState::Decoding { .. }) {
            slot.flight = 0;
            slot.dispatched.clear();
        }
        if shutdown || slot.state == ReaderState::Retiring {
            slot.state = ReaderState::Retiring;
            return Next::Retire;
        }
        let blocked = matches!(work, Err(true));
        let shrink = slot.threads > want && (ticket || short);
        if let Ok((at, required)) = work {
            if slot.threads == 0 {
                slot.requested_threads = want;
                slot.state = ReaderState::PermitWait;
                return Next::Open { want };
            }
            // Review A F2: a needed shrink is served at the decode boundary
            // before more lookahead, so a waiting ticket (required work) is
            // not queued behind this reader's horizon (H-3, H-5).
            if shrink && !required {
                return Next::Close;
            }
            return self.decode(id, at, required);
        }
        // Amendment R59 [S2c]: no reader idles holding discard charges.
        // Amendment R62 [S2c]: until it is back (its next step) they are
        // its flight, as a decode's bytes are (detention sees them).
        // Amendment R66 [S2c] (F14): the times it drops stay its decoder's
        // until it serves the job.
        if let Some(keep) = slot.discard.take() {
            slot.dispatched = std::mem::take(&mut slot.dropping);
            let bytes = std::mem::take(&mut slot.discarding);
            slot.flight = bytes;
            return Next::Discard { keep, bytes };
        }
        // Inactive: H-5 rebalancing, then retirement.
        let grow = free > 0 && slot.wants_to_grow(want);
        if shrink || grow {
            return Next::Close;
        }
        let since = match slot.state {
            ReaderState::Idle { since } | ReaderState::BudgetWait { since } => since,
            ReaderState::Decoding { .. } | ReaderState::PermitWait | ReaderState::Retiring => now,
        };
        // A required time another reader is decoding stays owed: if that
        // result is stale and fails, this reader re-demands it (H-3).
        let quiet = now >= since + QUIESCENCE && !owed;
        if ((pending || ticket) && obsolete(slot)) || quiet {
            slot.state = ReaderState::Retiring;
            return Next::Retire;
        }
        // Amendment R59: the invariant, counted in test builds.
        #[cfg(test)]
        if slot.discard.is_some() || slot.discarding > 0 {
            crate::pf1_clock::idle_with_discards(id);
        }
        slot.state = if blocked {
            ReaderState::BudgetWait { since }
        } else {
            ReaderState::Idle { since }
        };
        let until = since + QUIESCENCE;
        Next::Wait {
            until: if until > now { until } else { now + QUIESCENCE },
        }
    }

    /// Whether a required time of `id`'s plan has neither a frame nor a
    /// failure yet.
    fn owed(&self, id: u64) -> bool {
        let Some(slot) = self.slots.iter().find(|slot| slot.id == id) else {
            return false;
        };
        let ring = self.rings.get(&slot.key);
        (slot.plan.required.iter()).any(|t| {
            !ring.is_some_and(|ring| ring.contains_key(t)) && !self.failures.contains(&slot.key, *t)
        })
    }

    /// Amendment R43: whether a reader other than `id` requires `at` of
    /// `id`'s source (it waits for `id`'s result: wake it).
    pub(crate) fn awaited(&self, id: u64, at: i64) -> bool {
        let Some(key) = self
            .slots
            .iter()
            .find(|slot| slot.id == id)
            .map(|slot| &slot.key)
        else {
            return false;
        };
        (self.slots.iter())
            .any(|slot| slot.id != id && &slot.key == key && slot.plan.required.contains(&at))
    }

    /// The next time in `id`'s plan (Amendment R43: in order, R37's
    /// forward walk). Its first required time without a frame or a failure
    /// is decoded once reserved; until then (another reader decodes it, or
    /// it waits for admission again) the reader waits rather than passing
    /// it, so no required time it passed can come back. Once every required
    /// time has a result, the first admissible lookahead past its position
    /// in this plan that nobody has (K-2). `Err(true)`: lookahead waits on
    /// the budget.
    fn work_for(&mut self, id: u64) -> Result<(i64, bool), bool> {
        let Some(slot) = self.slots.iter().find(|slot| slot.id == id) else {
            return Err(false);
        };
        let ring = self.rings.get(&slot.key);
        let resolved = |t: &i64| {
            ring.is_some_and(|ring| ring.contains_key(t)) || self.failures.contains(&slot.key, *t)
        };
        let taken = |t: &i64| {
            resolved(t)
                || self.slots.iter().any(|other| {
                    other.id != id
                        && other.key == slot.key
                        && matches!(other.state, ReaderState::Decoding { at, .. } if at == *t)
                })
        };
        let key = slot.key.clone();
        if let Some(at) = slot.plan.required.iter().find(|t| !resolved(t)) {
            let held = |t: &i64| self.reserved.contains(&key, *t);
            // Amendment R63 [S2c] (K-2, F4): a refill's t waits until its
            // window's times are reserved too (it keeps them as it decodes).
            let refill = (slot.plan.window).is_some_and(|(_, t)| t == *at);
            let window = !refill || (slot.plan.required.iter()).all(|t| resolved(t) || held(t));
            let reserved = held(at) && window;
            return if reserved {
                Ok((*at, true))
            } else {
                Err(false)
            };
        }
        let past = |t: &&i64| slot.floor.is_none_or(|floor| **t > floor);
        let lookahead = (slot.lookahead_failed != Some(slot.plan.version))
            .then(|| (slot.plan.lookahead.iter()).find(|t| past(t) && !taken(t)))
            .flatten()
            .copied();
        let Some(at) = lookahead else {
            return Err(false);
        };
        if slot.plan.merged
            && slot
                .plan
                .lookahead
                .iter()
                .take_while(|t| **t != at)
                .any(|t| !resolved(t))
        {
            return Err(false);
        }
        if self.admissible(&key) {
            return Ok((at, false));
        }
        if self.starved_keys.insert(key) {
            self.starved += 1;
        }
        Err(true)
    }

    /// K-2: lookahead for `key` while not draining, live + f ≤ C − H and
    /// its lookahead below share = (C − G − H) / n.
    fn admissible(&self, key: &K) -> bool {
        let f = self.sizes.get(key).copied().unwrap_or(0);
        let headroom = self.budget.saturating_sub(self.required_bytes);
        let share = headroom.saturating_sub(self.generated) / self.sizes.len().max(1);
        let fits = self
            .live
            .checked_add(f)
            .is_some_and(|next| next <= headroom);
        !self.draining && fits && self.lookahead_bytes(key).saturating_add(f) <= share
    }

    /// K-5: `key`'s lookahead bytes: ring frames and decodes in flight that
    /// the job does not require.
    fn lookahead_bytes(&self, key: &K) -> usize {
        let lookahead = |at: &i64| !self.required.contains(key, *at);
        let ring = self.rings.get(key).into_iter().flatten();
        let resident: usize = ring
            .filter(|(at, _)| lookahead(at))
            .map(|(_, f)| f.bytes())
            .sum();
        let flying = self
            .slots
            .iter()
            .filter(|slot| &slot.key == key)
            .filter_map(|slot| {
                let ReaderState::Decoding { at, .. } = slot.state else {
                    return None;
                };
                lookahead(&at).then_some(slot.flight)
            });
        resident + flying.sum::<usize>()
    }

    /// Start decoding `at`: a required frame takes its reservation; a
    /// lookahead one reserves f now (checked by `admissible`).
    fn decode(&mut self, id: u64, at: i64, required: bool) -> Next {
        let Some(key) = self
            .slots
            .iter()
            .find(|slot| slot.id == id)
            .map(|slot| slot.key.clone())
        else {
            return Next::Retire;
        };
        let f = self.sizes.get(&key).copied().unwrap_or(0);
        let charged = if required {
            self.reserved.remove(&key, at).unwrap_or(0)
        } else {
            let reserved = self.reserve(f, self.budget);
            debug_assert!(reserved, "admissible lookahead fits");
            f
        };
        // Amendment R63 [S2c] (F2): a refill keeps none of the window times
        // the ring holds.
        let window = (self.slots.iter().find(|slot| slot.id == id))
            .and_then(|slot| slot.plan.window)
            .filter(|(_, t)| *t == at);
        let resident: BTreeSet<i64> = (window.zip(self.rings.get(&key)))
            .map(|((start, _), ring)| ring.range(start..at).map(|(t, _)| *t).collect())
            .unwrap_or_default();
        let slot = self.slot(id).expect("the reader's slot");
        let (discard, discarding) = (slot.discard.take(), std::mem::take(&mut slot.discarding));
        slot.dropping.clear();
        let bytes = charged.saturating_add(discarding);
        let version = slot.plan.version;
        let rewind = slot.plan.merged && slot.last.is_some_and(|last| at <= last);
        (slot.state, slot.flight) = (ReaderState::Decoding { at, version }, bytes);
        (slot.last, slot.floor) = (Some(at), Some(at));
        // Amendment R53 [S2c]: a refill's t decodes its window and keeps it;
        // a kept time converts; anything else decodes and drops the kept.
        let from = (slot.plan.window).and_then(|(start, t)| (t == at).then_some(start));
        slot.converting = false;
        let mut gone = BTreeSet::new();
        if let Some(start) = from {
            slot.retained = (start..at).filter(|t| !resident.contains(t)).collect();
        } else if slot.retained.remove(&at) {
            slot.converting = true;
        } else {
            gone = std::mem::take(&mut slot.retained);
        }
        let converting = slot.converting;
        self.unkept(&key, gone);
        // Amendment R64 [S2c] (F8): a kept time handed to this reader is
        // decoded again (a refill's window, or this decode's time).
        // Amendment R66 [S2c] (F14): a conversion decodes nothing.
        let times = match from {
            Some(start) => start..=at,
            None => at..=at,
        };
        let again = if converting {
            0
        } else {
            times
                .filter(|t| self.handoff.remove(&key, *t).is_some())
                .count()
        };
        if again > 0 {
            self.kept_handoffs += again as u64;
            #[cfg(test)]
            crate::pf1_clock::add(crate::pf1_clock::KEPT_HANDOFF, again as u64);
        }
        self.merged_rewinds += u64::from(rewind);
        Next::Decode {
            at,
            version,
            bytes,
            from,
            size: f,
            discard,
        }
    }

    /// H-3: a reader's result for `at`, decoded under plan `version`. A frame
    /// is kept while the current plan wants it (bytes are determined by
    /// (source, time)); a failure only if its version is the reader's current
    /// one and the time is required now. Anything else is returned.
    pub(crate) fn deliver(
        &mut self,
        id: u64,
        at: i64,
        version: u64,
        result: Result<F, MediaError>,
        now: Duration,
    ) -> (Option<F>, Option<MediaError>) {
        let is_required = |key: &K| self.required.contains(key, at);
        let required = (self.slots.iter().find(|slot| slot.id == id))
            .is_some_and(|slot| is_required(&slot.key));
        let Some(slot) = self.slot(id) else {
            return (result.as_ref().ok().cloned(), result.err());
        };
        // A reader retired while it decoded stays retiring (H-6), and its
        // result comes back: the preview is going and has cleared the rings
        // (review A S1), so nothing may repopulate them.
        slot.flight = 0;
        if slot.state == ReaderState::Retiring {
            // Amendment R66 [S2c] (K-1): on a failure its decoder keeps
            // nothing (the read loop's settle), so neither does its slot.
            if result.is_err() {
                slot.converting = false;
                (slot.dropping, slot.dispatched) = (BTreeSet::new(), BTreeSet::new());
                let (key, gone) = (slot.key.clone(), std::mem::take(&mut slot.retained));
                self.unkept(&key, gone);
            }
            return (result.as_ref().ok().cloned(), result.err());
        }
        slot.state = ReaderState::Idle { since: now };
        let key = slot.key.clone();
        let converted = std::mem::take(&mut slot.converting);
        match result {
            Ok(frame) => {
                if !converted {
                    slot.cursor = Some(at + 1);
                }
                // Amendment R53 [S2c]: a converted window frame stays held
                // after a newer post, as the ring's window frames do.
                let held =
                    (self.windows.get(&key)).is_some_and(|(start, t)| (start..=t).contains(&&at));
                let wanted =
                    held || (self.wanted.get(&key)).is_some_and(|wanted| wanted.contains(&at));
                // K-2: while draining, only required frames are kept.
                if wanted && (required || !self.draining) {
                    if let Some(bytes) = self.reserved.remove(&key, at) {
                        self.release(bytes);
                    }
                    let ring = self.rings.entry(key).or_default();
                    (ring.insert(at, frame), None)
                } else {
                    (Some(frame), None)
                }
            }
            Err(error) => {
                slot.cursor = None;
                (slot.dropping, slot.dispatched) = (BTreeSet::new(), BTreeSet::new());
                let gone = std::mem::take(&mut slot.retained);
                let current = version == slot.plan.version;
                let lookahead = slot.plan.lookahead.contains(&at);
                if !(current && required) && lookahead {
                    slot.lookahead_failed = Some(slot.plan.version);
                }
                self.unkept(&key, gone);
                if current && required {
                    let old = self.failures.insert_owned(key, at, (version, error));
                    (None, old.map(|(_, error)| error))
                } else {
                    (None, Some(error))
                }
            }
        }
    }

    /// K-2: the reader `id`'s lookahead decode stopped (its guard releases
    /// the bytes).
    pub(crate) fn stopped(&mut self, id: u64, now: Duration) {
        if let Some(slot) = self.slot(id) {
            // Amendment R43: a stopped decode leaves its reader just before
            // it: decoding that time again is no rewind.
            if let ReaderState::Decoding { at, version } = slot.state {
                slot.last = Some(at - 1);
                if version == slot.plan.version {
                    slot.floor = Some(at - 1);
                }
            }
            (slot.flight, slot.cursor) = (0, None);
            (slot.converting, slot.dropping) = (false, BTreeSet::new());
            slot.dispatched.clear();
            if slot.state != ReaderState::Retiring {
                slot.state = ReaderState::Idle { since: now };
            }
            let (key, gone) = (slot.key.clone(), std::mem::take(&mut slot.retained));
            self.unkept(&key, gone);
        }
    }

    /// Amendment R63 [S2c] (F2): the window times reader `id`'s refill
    /// keeps (its dispatch's: the window less the ring's times).
    pub(crate) fn retaining(&self, id: u64) -> BTreeSet<i64> {
        (self.slots.iter().find(|slot| slot.id == id))
            .map(|slot| slot.retained.clone())
            .unwrap_or_default()
    }

    /// MO4: whether `at` is lookahead of a source that plays backwards: all
    /// that reader `id` is to decode comes before what is shown now.
    pub(crate) fn runs_backwards(&self, id: u64, at: i64) -> bool {
        let Some(slot) = self.slots.iter().find(|slot| slot.id == id) else {
            return false;
        };
        let shown = self.required.times(&slot.key).min();
        slot.plan.lookahead.contains(&at)
            && slot.plan.required.is_empty()
            && (slot.plan.lookahead.iter()).all(|time| shown.is_some_and(|shown| *time < shown))
    }

    /// K-2: whether a required frame has no frame, failure, reservation or
    /// decode in flight (admission, again).
    pub(crate) fn unreserved(&self) -> bool {
        self.required
            .iter()
            .any(|(key, at, ())| self.missing(key, at))
    }

    fn missing(&self, key: &K, at: i64) -> bool {
        let flying = (self.slots.iter()).any(|slot| {
            &slot.key == key && matches!(slot.state, ReaderState::Decoding { at: t, .. } if t == at)
        });
        !(self.rings.get(key)).is_some_and(|ring| ring.contains_key(&at))
            && !self.failures.contains(key, at)
            && !self.reserved.contains(key, at)
            && !flying
    }

    /// K-2: reserve the job's missing required frames and `generated`
    /// bytes atomically. If they do not fit, drain: no lookahead is
    /// admitted, unpinned lookahead is evicted (K-5) and lookahead decodes
    /// stop; the caller waits for live ownership and admits again.
    /// A set over C never gets here (K-3 is decided before the post).
    pub(crate) fn admit(&mut self, generated: usize) -> Admission<F> {
        let set = self.required_bytes.saturating_add(generated);
        debug_assert!(set <= self.budget, "K-3: a set over C was posted");
        // Amendment R66 [S2c] (K-1, the one charge rule; F13): a time a
        // reader still keeps decoded is reserved at max(charge, d), as K-3
        // counted it (a playback that left it, then one requiring it again
        // before its reader moved on). The source keys stay borrowed from
        // `required`; `reserved` clones one only for a source's first frame.
        let missing: Vec<(&K, i64, usize)> = (self.required.iter())
            .filter(|(key, at, ())| self.missing(key, *at))
            .map(|(key, at, ())| (key, at, self.kept_charge(key, at)))
            .collect();
        let q = missing.iter().map(|(_, _, bytes)| bytes).sum::<usize>() + generated;
        if Self::reserve_in(&mut self.live, &mut self.peak, q, self.budget) {
            for (key, at, bytes) in missing {
                self.reserved.insert(key, at, bytes);
            }
            self.draining = false;
            return Admission::Ready { generated };
        }
        self.draining = true;
        let evicted = self.evict(self.live.saturating_add(q) - self.budget);
        let required = &self.required;
        let stop = (self.slots.iter())
            .filter(|slot| {
                matches!(slot.state, ReaderState::Decoding { at, .. }
                    if !required.contains(&slot.key, at))
            })
            .map(|slot| slot.id)
            .collect();
        Admission::Wait { evicted, stop }
    }

    /// K-5: unpinned lookahead, sources over their share first, then frames
    /// behind their source's travel (review B F4), then the frame farthest
    /// from its source's required times, until `need` bytes will be
    /// released.
    fn evict(&mut self, need: usize) -> Vec<F> {
        type Rank = (bool, bool, std::cmp::Reverse<u64>);
        let headroom = self.budget.saturating_sub(self.required_bytes);
        let share = headroom.saturating_sub(self.generated) / self.sizes.len().max(1);
        let mut victims: Vec<(Rank, K, i64)> = Vec::new();
        for (key, ring) in &self.rings {
            let over = self.lookahead_bytes(key) > share;
            let travel = self.travel.peek(key).map_or(Travel::Forward, |(_, t)| *t);
            let rank = |at: i64| -> Rank {
                let nearest = (self.required.times(key)).min_by_key(|t| (t.abs_diff(at), *t));
                let Some(point) = nearest else {
                    return (!over, false, std::cmp::Reverse(u64::MAX));
                };
                let behind = match travel {
                    Travel::Forward => at < point,
                    Travel::Backward => at > point,
                };
                (!over, !behind, std::cmp::Reverse(point.abs_diff(at)))
            };
            for (at, frame) in ring {
                if !self.required.contains(key, *at) && !frame.pinned() {
                    victims.push((rank(*at), key.clone(), *at));
                }
            }
        }
        victims.sort_by_key(|(rank, _, at)| (*rank, *at));
        let mut freed = 0;
        let mut evicted = Vec::new();
        for (_, key, at) in victims {
            if freed >= need {
                break;
            }
            if let Some(frame) = self.rings.get_mut(&key).and_then(|ring| ring.remove(&at)) {
                freed += frame.bytes();
                evicted.push(frame);
            }
        }
        self.rings.retain(|_, ring| !ring.is_empty());
        evicted
    }

    /// A reader that could not start (or, Amendment R43, panicked) records
    /// its required times the current job still requires as failed in the
    /// current version (E-2) and leaves.
    pub(crate) fn fail_start(&mut self, id: u64, error: &MediaError) {
        if let Some(index) = self.slots.iter().position(|slot| slot.id == id) {
            let slot = self.slots.remove(index);
            self.release(slot.discarding);
            for at in &slot.plan.required {
                if self.required.contains(&slot.key, *at) {
                    self.failures
                        .insert(&slot.key, *at, (self.version, error.clone()));
                }
            }
            // Amendment R66 [S2c] (F15, K-1): a panicking reader's decoder
            // went with it, as `exited`'s does (F9): its kept frames'
            // reservations shrink to their charge once no reader keeps them.
            self.unkept(&slot.key, slot.retained);
        }
    }

    /// Amendment R47 (K-3): whether `planned`, a required set of `set`
    /// bytes, cannot be admitted until readers in `detached` (retired, alive
    /// past a retirement's deadline, perhaps never exiting) exit. A detached
    /// reader keeps its slot (and its place in H-1's count of its source),
    /// its permits and the bytes of its decode in flight, so the plan is
    /// detained if its required regions need more slots than R leaves
    /// beside them (or more readers of a source than H-1 does), if they
    /// hold the whole pool (no reader could open), or if the set does not
    /// fit in C beside their bytes ([`Self::room`]; Amendment R61: in
    /// flight and discarded). Everything else a plan waits for is held by
    /// readers that exit at their next check.
    pub(crate) fn detained(&self, detached: &[u64], planned: &Planned<K>, set: usize) -> bool {
        let stuck: Vec<&Slot<K>> = (self.slots.iter())
            .filter(|slot| detached.contains(&slot.id))
            .collect();
        if stuck.is_empty() {
            return false;
        }
        let required: Vec<&K> = (planned.regions.iter())
            .filter(|(_, region)| !region.required.is_empty())
            .map(|(key, _)| key)
            .collect();
        let of = |key: &K| stuck.iter().filter(|slot| slot.key == *key).count();
        let per_source = (required.iter()).any(|key| {
            let regions = required.iter().filter(|other| *other == key).count();
            regions + of(key) > READERS_PER_SOURCE
        });
        let slots = !required.is_empty() && required.len() + stuck.len() > self.limit;
        let threads: usize = stuck.iter().map(|slot| slot.threads).sum();
        let permits = !required.is_empty() && threads >= self.pool;
        slots || per_source || permits || set > self.room(detached)
    }

    /// Amendment R47 / R61 / R62 [S2c] (K-3): C less what the readers in
    /// `detached` hold: their decodes in flight and their discarded kept
    /// frames' charges. Detention and the continued windows' fit both
    /// decide against it.
    pub(crate) fn room(&self, detached: &[u64]) -> usize {
        let stuck = (self.slots.iter()).filter(|slot| detached.contains(&slot.id));
        let held = stuck
            .map(|slot| slot.flight.saturating_add(slot.discarding))
            .fold(0, usize::saturating_add);
        self.budget.saturating_sub(held)
    }

    /// The reader `id` closed its decoder and exits.
    pub(crate) fn exited(&mut self, id: u64) {
        let Some(index) = self.slots.iter().position(|slot| slot.id == id) else {
            return;
        };
        let slot = self.slots.remove(index);
        // Amendment R57: a decoder closed with frames to drop.
        self.release(slot.discarding);
        // Amendment R64 [S2c] (F9, K-1): so are its kept frames: their
        // reservations shrink to their charge once no reader keeps them.
        self.unkept(&slot.key, slot.retained);
    }

    /// The job's required frames in order, once each has a frame or a
    /// failure of the current plan version.
    pub(crate) fn resolve(&self, required: &[(K, i64)]) -> Option<Vec<Result<F, MediaError>>> {
        let resolved = |(key, at): &(K, i64)| {
            let frame = self.rings.get(key).and_then(|ring| ring.get(at));
            if let Some(frame) = frame {
                return Some(Ok(frame.clone()));
            }
            let failure = self.failures.get(key, *at);
            let current = failure.filter(|(version, _)| *version == self.version);
            current.map(|(_, error)| Err(error.clone()))
        };
        required.iter().map(resolved).collect()
    }

    /// Every reader retires (the preview is going); the reservations of
    /// frames not yet decoding return.
    pub(crate) fn retire_all(&mut self) {
        for slot in &mut self.slots {
            slot.state = ReaderState::Retiring;
        }
        self.pending.clear();
        let reserved: usize = self.reserved.drain_values().sum();
        self.release(reserved);
    }

    /// Amendment R41 (a source leaves the document; U-1): every reader of a
    /// source `keep` rejects retires now, a queued ticket of theirs is
    /// cancelled, and the source's frames, failures, reservations, waiting
    /// regions and travel go. Returns the retired readers (to stop and wait
    /// for: they close their decoders as they exit) and what to cancel and
    /// drop after unlock.
    pub(crate) fn forget(&mut self, keep: impl Fn(&K) -> bool) -> (Vec<u64>, Posted<K, F>) {
        let (mut retired, mut cancel) = (Vec::new(), Vec::new());
        for slot in self.slots.iter_mut().filter(|slot| !keep(&slot.key)) {
            if slot.state == ReaderState::PermitWait && !slot.cancelled {
                slot.cancelled = true;
                cancel.push(slot.id);
            }
            slot.state = ReaderState::Retiring;
            retired.push(slot.id);
        }
        let gone = self.reserved.remove_sources(&keep);
        let released: usize = gone.into_iter().sum();
        self.release(released);
        let mut frames = Vec::new();
        self.rings.retain(|key, ring| {
            let kept = keep(key);
            if !kept {
                frames.extend(std::mem::take(ring).into_values());
            }
            kept
        });
        let errors = (self.failures.remove_sources(&keep).into_iter())
            .map(|(_, error)| error)
            .collect();
        self.required.remove_sources(&keep);
        self.wanted.retain(|key, _| keep(key));
        self.sizes.retain(|key, _| keep(key));
        self.pending.retain(|(key, _)| keep(key));
        self.starved_keys.retain(|key| keep(key));
        self.travel.retain(|key| keep(key));
        let posted = Posted {
            spawn: Vec::new(),
            cancel,
            retired: !retired.is_empty(),
            dropped: (frames, errors),
        };
        (retired, posted)
    }

    /// Whether the current plan wants any of `key`'s frames.
    pub(crate) fn planned(&self, key: &K) -> bool {
        self.wanted.contains_key(key)
    }

    /// Amendment R62's witness: the required frames' reservations, each
    /// with its charge by the one charge rule (Amendment R64: the held
    /// window's, not a kept frame's), and the times readers keep decoded.
    #[cfg(test)]
    pub(crate) fn reservations(&self) -> (Vec<(usize, usize)>, usize) {
        let kept = self.slots.iter().map(|slot| slot.retained.len()).sum();
        let reserved = (self.reserved.iter())
            .map(|(key, at, bytes)| (*bytes, self.frame_bytes(key, at)))
            .collect();
        (reserved, kept)
    }

    /// U-1's witness: the sources whose travel is remembered.
    #[cfg(test)]
    pub(crate) fn travel_keys(&self) -> Vec<K> {
        self.travel.keys().cloned().collect()
    }

    /// U-1's witness: remember at most `cap` sources' travel.
    #[cfg(test)]
    pub(crate) fn remember(&mut self, cap: usize) {
        self.travel = SourceMemory::with_cap(cap);
    }

    /// The readers decoding now (Amendment R37: a withdrawn plan stops
    /// them).
    pub(crate) fn decoding(&self) -> Vec<u64> {
        let decoding = |slot: &&Slot<K>| matches!(slot.state, ReaderState::Decoding { .. });
        self.slots
            .iter()
            .filter(decoding)
            .map(|slot| slot.id)
            .collect()
    }

    /// Review A F1: a preview cache clear. While a job waits (`active`),
    /// its required frames stay (its readers, reservations and wait are
    /// unchanged) and every other ring frame goes. Otherwise the demand is
    /// complete and is invalidated with the frames: an empty plan (K-3's),
    /// so no reader stays owed a cleared frame. Amendment R41: every reader
    /// of it then retires (closing its decoder; returned, to stop and wait
    /// for) and the travel of sources no plan wants is forgotten (U-1).
    pub(crate) fn clear_cache(&mut self, active: bool, now: Duration) -> (Vec<u64>, Posted<K, F>) {
        if !active {
            let mut posted = self.post(Vec::new(), (HashMap::new(), 0), now);
            let (retired, forgot) = self.forget(|_| false);
            posted.cancel.extend(forgot.cancel);
            posted.retired |= forgot.retired;
            posted.dropped.0.extend(forgot.dropped.0);
            posted.dropped.1.extend(forgot.dropped.1);
            return (retired, posted);
        }
        let required = &self.required;
        let mut frames = Vec::new();
        self.rings.retain(|key, ring| {
            let gone = ring.extract_if(.., |t, _| !required.contains(key, *t));
            frames.extend(gone.map(|(_, frame)| frame));
            !ring.is_empty()
        });
        let wanted = &self.wanted;
        self.travel.retain(|key| wanted.contains_key(key));
        let posted = Posted {
            spawn: Vec::new(),
            cancel: Vec::new(),
            retired: false,
            dropped: (frames, Vec::new()),
        };
        (Vec::new(), posted)
    }

    /// Every ring frame, removed (the preview is going).
    pub(crate) fn clear_rings(&mut self) -> Vec<F> {
        let rings = self.rings.drain().flat_map(|(_, ring)| ring.into_values());
        rings.collect()
    }

    /// The times `key`'s ring holds.
    #[cfg(test)]
    pub(crate) fn ring_times(&self, key: &K) -> Vec<i64> {
        self.rings
            .get(key)
            .map(|ring| ring.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Ring frames, each shared allocation counted once: (frames, bytes).
    pub(crate) fn ring_bytes(&self) -> (usize, usize)
    where
        F: crate::frame::CachedFrame,
    {
        let frames = self.rings.values().flat_map(BTreeMap::values);
        let mut seen = HashSet::new();
        let (mut count, mut bytes) = (0, 0usize);
        for frame in frames {
            count += 1;
            if seen.insert(frame.shared_buffer_id()) {
                bytes = bytes.saturating_add(frame.byte_len());
            }
        }
        (count, bytes)
    }
}

/// H-5's `Permits` monitor state: a pool of P frame threads that only
/// readers hold, granted strictly FIFO. Pure; the lane wraps it in its own
/// leaf lock and condvar (H-4: never taken with `Sched`).
#[derive(Clone, Debug)]
pub(crate) struct PermitBook {
    pool: usize,
    held: BTreeMap<u64, usize>,
    tickets: VecDeque<(u64, usize)>,
    /// Amendment R43 (re-review R41 blocker 4): the readers started and not
    /// yet exited. A cancel for any other reader is dropped, so a cancel
    /// decided before its reader exited leaves nothing behind.
    live: BTreeSet<u64>,
    /// Cancelled requests of live readers, kept until their reader polls (a
    /// cancel can precede the ticket) or exits; at most
    /// [`CANCELLED_CAP`].
    cancelled: BTreeSet<u64>,
    pub(crate) shutdown: bool,
    /// Polls per reader (review A F3's witness).
    #[cfg(test)]
    pub(crate) polls: BTreeMap<u64, usize>,
    /// Amendment R43's witness: exits (`forget`) per reader.
    #[cfg(test)]
    pub(crate) forgets: BTreeMap<u64, usize>,
}

/// Amendment R43: at most this many cancelled requests are kept. Only live
/// readers' are (≤ R at a time), so the cap is a backstop: past it the
/// lowest id's is dropped, and that reader, if it is granted, retires at its
/// next step (its plan is obsolete) instead.
pub(crate) const CANCELLED_CAP: usize = 64;

/// A queued request's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    Granted(usize),
    Wait,
    Cancelled,
}

impl PermitBook {
    pub(crate) fn new(pool: usize) -> Self {
        Self {
            pool: pool.max(1),
            held: BTreeMap::new(),
            tickets: VecDeque::new(),
            live: BTreeSet::new(),
            cancelled: BTreeSet::new(),
            shutdown: false,
            #[cfg(test)]
            polls: BTreeMap::new(),
            #[cfg(test)]
            forgets: BTreeMap::new(),
        }
    }

    /// Permits held by readers (≤ P, I11).
    pub(crate) fn in_use(&self) -> usize {
        self.held.values().sum()
    }

    /// The permits reader `id` holds (Amendment R47's witness).
    #[cfg(test)]
    pub(crate) fn held(&self, id: u64) -> usize {
        self.held.get(&id).copied().unwrap_or(0)
    }

    /// Queue `id` for `want` permits, behind every waiter.
    pub(crate) fn enqueue(&mut self, id: u64, want: usize) {
        if !self.tickets.iter().any(|(ticket, _)| *ticket == id) {
            self.tickets.push_back((id, want.max(1)));
        }
    }

    /// Only the head is granted, min(want, free) once one is free; a
    /// cancelled or stopped request leaves the queue.
    pub(crate) fn poll(&mut self, id: u64) -> Poll {
        #[cfg(test)]
        {
            *self.polls.entry(id).or_default() += 1;
        }
        if self.shutdown || self.cancelled.remove(&id) {
            self.tickets.retain(|(ticket, _)| *ticket != id);
            return Poll::Cancelled;
        }
        let free = self.pool.saturating_sub(self.in_use());
        match self.tickets.front() {
            Some(&(head, want)) if head == id && free > 0 => {
                self.tickets.pop_front();
                let granted = want.min(free);
                self.held.insert(id, granted);
                Poll::Granted(granted)
            }
            _ => Poll::Wait,
        }
    }

    /// Amendment R43: the reader `id` starts (before its thread runs, so
    /// before any cancel of its ticket can be decided).
    pub(crate) fn join(&mut self, id: u64) {
        self.live.insert(id);
    }

    /// Cancel `id`'s request: a no-op once it exited (Amendment R43).
    pub(crate) fn cancel(&mut self, id: u64) {
        if !self.live.contains(&id) {
            return;
        }
        if self.cancelled.len() >= CANCELLED_CAP && !self.cancelled.contains(&id) {
            self.cancelled.pop_first();
        }
        self.cancelled.insert(id);
    }

    pub(crate) fn release(&mut self, id: u64) {
        self.held.remove(&id);
    }

    /// The reader `id` exited: nothing of it stays.
    pub(crate) fn forget(&mut self, id: u64) {
        #[cfg(test)]
        {
            *self.forgets.entry(id).or_default() += 1;
        }
        self.live.remove(&id);
        self.held.remove(&id);
        self.cancelled.remove(&id);
        self.tickets.retain(|(ticket, _)| *ticket != id);
    }
}

fn plan(
    version: u64,
    mut region: Region,
    window: Option<(i64, i64)>,
    kept: Option<&[i64]>,
) -> Plan {
    // Amendment R43: a reader walks its plan in order.
    region.required.sort_unstable();
    if !region.merged {
        region.lookahead.sort_unstable();
    }
    // Amendment R54 [S2c]: a step inside a held window converts its own
    // times first, then the window's kept frames, descending (`kept`).
    if let Some(kept) = kept {
        let mut required: Vec<i64> = (region.required.iter())
            .rev()
            .filter(|at| !kept.contains(at))
            .copied()
            .collect();
        required.extend(kept);
        return Plan {
            version,
            required,
            lookahead: region.lookahead,
            merged: region.merged,
            window: None,
        };
    }
    // Amendment R53 [S2c]: a refill's region (its window, t included) walks
    // t first, then down the window.
    let window = window.filter(|(start, t)| {
        !region.merged
            && region.required.len() > 1
            && region.required.contains(t)
            && region.required.iter().all(|at| (start..=t).contains(&at))
    });
    if window.is_some() {
        region.required.reverse();
    }
    Plan {
        version,
        required: region.required,
        lookahead: region.lookahead,
        merged: region.merged,
        window,
    }
}

fn obsolete<K>(slot: &Slot<K>) -> bool {
    slot.plan.required.is_empty() && slot.plan.lookahead.is_empty()
}

/// H-2 `FrameWait`: the preview's next step, evaluated under the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitStep {
    Shutdown,
    Superseded,
    Ready,
    /// A paused wait runs a queued agent job, then re-evaluates (R-4).
    Suspend,
    /// A playback wait ended at its deadline: the previous image is held.
    Held {
        agent: bool,
    },
    Wait,
}

/// What `FrameWait`'s predicate reads (a predicate's inputs, not a state).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WaitView {
    pub(crate) shutdown: bool,
    pub(crate) superseded: bool,
    pub(crate) resolved: bool,
    pub(crate) playback: bool,
    pub(crate) agent_waiting: bool,
    /// Playback: the clock passed the frame.
    pub(crate) expired: bool,
    /// Playback: the agent deadline (lead + 1 frames) passed.
    pub(crate) agent_due: bool,
}

/// Amendment R49: what a paused `FrameWait` sees of the lane (a
/// predicate's inputs, not a state).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct PausedView {
    /// A post replaced the job's lane version.
    pub(crate) newer: bool,
    /// A `play` was issued after the job (Amendment R37).
    pub(crate) played: bool,
    /// The newest post is a paused job of the wait's epoch (a drag's
    /// `request_frame`).
    pub(crate) drag: bool,
    /// The wait is younger than `RETIRE_DEADLINE`.
    pub(crate) young: bool,
}

/// Amendment R49: a paused wait is superseded by a `play`, or by a newer
/// post, except a newer paused job of its epoch while the wait is younger
/// than the deadline: it finishes and publishes, then the newest renders.
pub(crate) const fn paused_superseded(view: PausedView) -> bool {
    view.played || view.newer && !(view.drag && view.young)
}

pub(crate) const fn wait_step(view: WaitView) -> WaitStep {
    if view.shutdown {
        WaitStep::Shutdown
    } else if view.superseded {
        WaitStep::Superseded
    } else if view.resolved {
        WaitStep::Ready
    } else if !view.playback && view.agent_waiting {
        WaitStep::Suspend
    } else if view.playback && view.expired {
        WaitStep::Held { agent: false }
    } else if view.playback && view.agent_waiting && view.agent_due {
        WaitStep::Held { agent: true }
    } else {
        WaitStep::Wait
    }
}

#[cfg(test)]
#[path = "sched_accounting.rs"]
mod accounting;

#[cfg(test)]
mod tests {
    //! H-8 / I15 (S2b-1), I11 (S2b-2), I12 (S2b-3): an exhaustive
    //! (event × state) model of the readers' shared state, the permit book
    //! and the preview's admission, then seeded sequences; every loop has a
    //! step budget, the clock is injected and nothing sleeps.
    use std::collections::BTreeSet;

    use super::*;
    include!("s3b_d14_sched_tests.rs");

    /// On-demand measurement for the ownership fixes (H3): scheduler passes
    /// over an 8-source timeline (one playhead per source, 1 required and 9
    /// lookahead times each), each pass a post, an admission, every reader
    /// run until it waits, and a resolve. The keys are real
    /// `VideoSourceKey`s with a path and a SHA-256 fingerprint. Prints one
    /// `H3_PASS` line.
    #[test]
    #[ignore = "on-demand measurement"]
    fn h3_multi_source_scheduler_pass_cost() {
        type MeasureKey = crate::render::VideoSourceKey;
        const SOURCES: u64 = 8;
        const PASSES: i64 = 20_000;
        let keys: Vec<MeasureKey> = (0..SOURCES)
            .map(|asset| {
                let path = format!("/media/footage/day-02/A00{asset}_C014_0921KX.mov");
                crate::render::VideoSourceKey::new(
                    kinewright_core::AssetId(asset),
                    std::path::Path::new(&path),
                    &kinewright_core::MediaSourceFingerprint {
                        content_sha256: Some(format!("{asset:064x}")),
                        byte_len: Some(4_000_000_000),
                    },
                    kinewright_core::Rational::new(30_000, 1_001).expect("fps"),
                    &kinewright_core::ColorDescription::unknown(),
                    None,
                    None,
                )
            })
            .collect();
        let mut readers: Readers<MeasureKey, Fr> = Readers::new(8).with_budget(10_000 * F);
        let sizes: HashMap<MeasureKey, usize> = keys.iter().map(|key| (key.clone(), F)).collect();
        let pass = |readers: &mut Readers<MeasureKey, Fr>, t: i64| {
            let demand: Vec<(MeasureKey, Vec<i64>, Vec<i64>)> = (keys.iter())
                .map(|key| (key.clone(), vec![t], (t + 1..=t + 9).collect()))
                .collect();
            let regions = plan_regions(&demand, readers.limit())
                .expect("readers")
                .regions;
            let posted = readers.post(regions, (sizes.clone(), 0), Duration::ZERO);
            readers.release(posted.dropped.0.iter().map(|fr| fr.bytes).sum());
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            for _ in 0..BUDGET {
                let mut moved = false;
                let ids: Vec<u64> = readers.slots.iter().map(|slot| slot.id).collect();
                for id in ids {
                    match readers.next(id, Duration::ZERO, false) {
                        Next::Open { want } => readers.granted(id, Some(want), Duration::ZERO),
                        Next::Decode {
                            at, version, bytes, ..
                        } => {
                            let fr = Fr {
                                value: 0,
                                bytes,
                                pinned: false,
                            };
                            let (back, _) =
                                readers.deliver(id, at, version, Ok(fr), Duration::ZERO);
                            readers.release(back.map_or(0, |back| back.bytes));
                        }
                        Next::Close => readers.closed(id),
                        Next::Discard { bytes, .. } => readers.release(bytes),
                        Next::Retire => readers.exited(id),
                        Next::Wait { .. } => continue,
                    }
                    moved = true;
                }
                if !moved {
                    break;
                }
            }
            let required: Vec<(MeasureKey, i64)> =
                keys.iter().map(|key| (key.clone(), t)).collect();
            assert!(readers.resolve(&required).is_some(), "pass {t} resolved");
        };
        for t in 0..20 {
            pass(&mut readers, t);
        }
        let started = std::time::Instant::now();
        for t in 20..20 + PASSES {
            pass(&mut readers, t);
        }
        let elapsed = started.elapsed();
        println!(
            "H3_PASS sources={SOURCES} passes={PASSES} per_pass_us={:.1}",
            elapsed.as_secs_f64() * 1e6 / f64::from(i32::try_from(PASSES).unwrap()),
        );
    }

    /// A model frame: its value, its reservation, and whether a render
    /// pins it (the preview's `Arc` count).
    #[derive(Clone, Debug)]
    struct Fr {
        value: u32,
        bytes: usize,
        pinned: bool,
    }

    impl Weighed for Fr {
        fn bytes(&self) -> usize {
            self.bytes
        }

        fn pinned(&self) -> bool {
            self.pinned
        }
    }

    type Model = Readers<u8, Fr>;
    /// A job: per source, its required and lookahead times; then G.
    type Job = (&'static [(u8, &'static [i64], &'static [i64])], usize);

    const JOBS: [Job; 8] = [
        (&[(0, &[0], &[1, 2])], 0),
        (&[(0, &[0], &[1]), (1, &[5], &[6])], F),
        // A same-source jump: two regions of source 0.
        (&[(0, &[0, 40], &[41])], 0),
        (&[(1, &[5], &[]), (2, &[9], &[]), (0, &[1], &[])], 0),
        // Title only.
        (&[], F),
        // Pre-roll: a lookahead-only region.
        (&[(0, &[3], &[30, 31])], 0),
        // K-3: a required set over C.
        (&[(0, &[0, 1, 2, 3, 4, 5], &[])], 0),
        // K-2: job 0's lookahead still wanted beside a wider set: it drains.
        (&[(0, &[0], &[1, 2]), (1, &[5], &[]), (2, &[9], &[])], 2 * F),
    ];
    const BUDGET: usize = 512;
    /// f, each source's frame bytes, and C (K-1) for the model.
    const F: usize = 10;
    const C: usize = 50;

    /// The value of (source, time): any reader decodes the same value, so a
    /// relabelled frame is visible.
    fn frame(key: u8, at: i64) -> u32 {
        u32::from(key) << 16 | u32::try_from(at).expect("time")
    }

    #[derive(Clone)]
    struct World {
        readers: Model,
        book: PermitBook,
        /// Readers queued in `Permits` (`PermitWait`).
        waiting: Vec<u64>,
        /// Readers closing their decoder to release (a `Close`).
        releasing: Vec<u64>,
        now: Duration,
        shutdown: bool,
        /// Reader threads running (spawned, not yet exited).
        live: Vec<u64>,
        /// Decodes in flight: (reader, key, time, version, reserved bytes).
        flight: Vec<(u64, u8, i64, u64, usize)>,
        /// Readers that returned `Retire` and are closing.
        closing: Vec<u64>,
        /// The newest job's required set, if it went to the readers.
        job: Option<Vec<(u8, i64)>>,
        /// (source, frame threads) of every decode started.
        decodes: Vec<(u8, usize)>,
        /// K-2: the job's G and sources (n), and whether it still waits for
        /// admission.
        generated: usize,
        sources: usize,
        admitting: bool,
        /// K-1's other owners: the admitted G, the kept title rasters, and
        /// a render's pins (and its G).
        granted: usize,
        titles: usize,
        render: Option<(Vec<(u8, i64)>, usize)>,
        /// Readers whose stop flag is set (K-2).
        stops: BTreeSet<u64>,
        /// Amendment R43: (reader, plan version) of every decode started.
        started: BTreeSet<(u64, u64)>,
    }

    #[derive(Clone, Copy, Debug)]
    enum Event {
        Post(usize),
        Step(usize),
        Finish(usize, bool),
        /// A stopped lookahead decode returns `Cancelled` (K-2).
        Cancel(usize),
        /// The preview admits the job's set (again).
        Admit,
        /// The job renders (pins its frames), then is done (unpins).
        Render,
        Done,
        Exit(usize),
        Poll(usize),
        Release(usize),
        Assign {
            fail: bool,
        },
        Tick,
        Shutdown,
    }

    impl World {
        fn new(parallelism: usize) -> Self {
            Self {
                readers: Model::new(parallelism).with_budget(C),
                book: PermitBook::new(parallelism),
                waiting: Vec::new(),
                releasing: Vec::new(),
                now: Duration::ZERO,
                shutdown: false,
                live: Vec::new(),
                flight: Vec::new(),
                closing: Vec::new(),
                job: None,
                decodes: Vec::new(),
                generated: 0,
                sources: 0,
                admitting: false,
                granted: 0,
                titles: 0,
                render: None,
                stops: BTreeSet::new(),
                started: BTreeSet::new(),
            }
        }

        fn events(&self) -> Vec<Event> {
            // The preview renders synchronously: no post while it renders.
            let mut events: Vec<Event> = if self.render.is_none() {
                (0..JOBS.len()).map(Event::Post).collect()
            } else {
                vec![Event::Done]
            };
            events.extend(self.stepping().into_iter().map(Event::Step));
            for (index, (id, ..)) in self.flight.iter().enumerate() {
                events.extend([Event::Finish(index, true), Event::Finish(index, false)]);
                if self.stops.contains(id) {
                    events.push(Event::Cancel(index));
                }
            }
            if self.admits() {
                events.push(Event::Admit);
            }
            if self.renders() {
                events.push(Event::Render);
            }
            events.extend((0..self.closing.len()).map(Event::Exit));
            events.extend((0..self.waiting.len()).map(Event::Poll));
            events.extend((0..self.releasing.len()).map(Event::Release));
            events.extend([Event::Assign { fail: false }, Event::Assign { fail: true }]);
            events.extend([Event::Tick, Event::Shutdown]);
            events
        }

        /// Live readers that step: not decoding, queued or releasing
        /// (those are outside the lock).
        fn stepping(&self) -> Vec<usize> {
            let busy = |id: &u64| {
                self.flight.iter().any(|(reader, ..)| reader == id)
                    || self.waiting.contains(id)
                    || self.releasing.contains(id)
            };
            (0..self.live.len())
                .filter(|index| !busy(&self.live[*index]))
                .collect()
        }

        /// The preview admits while its job has G or a frame unreserved.
        fn admits(&self) -> bool {
            let pending = self.admitting || self.readers.unreserved();
            !self.shutdown && self.render.is_none() && self.job.is_some() && pending
        }

        /// The job renders once admitted and resolved.
        fn renders(&self) -> bool {
            let resolved =
                (self.job.as_ref()).is_some_and(|job| self.readers.resolve(job).is_some());
            self.render.is_none() && !self.admitting && resolved
        }

        /// Frames handed back release their bytes (the last owner went):
        /// never one a render pins.
        fn drop_frames(&mut self, frames: Vec<Fr>) {
            for frame in frames {
                assert!(!frame.pinned, "K-5: a pinned frame left the rings");
                self.readers.release(frame.bytes);
            }
        }

        fn state_of(&self, id: u64) -> &'static str {
            match self.readers.slots.iter().find(|slot| slot.id == id) {
                Some(slot) => match slot.state {
                    ReaderState::Idle { .. } => "idle",
                    ReaderState::BudgetWait { .. } => "budget-wait",
                    ReaderState::PermitWait => "permit-wait",
                    ReaderState::Decoding { .. } => "decoding",
                    ReaderState::Retiring => "retiring",
                },
                None => "gone",
            }
        }

        /// Apply `event`; returns the (event × state) cell it covered.
        #[allow(clippy::too_many_lines)] // one arm per event
        fn apply(&mut self, event: Event) -> String {
            match event {
                Event::Post(job) => {
                    let demand: Vec<(u8, Vec<i64>, Vec<i64>)> = (JOBS[job].0.iter())
                        .map(|(k, r, l)| (*k, r.to_vec(), l.to_vec()))
                        .collect();
                    self.post(&demand, JOBS[job].1)
                }
                Event::Step(index) => self.step(index),
                Event::Finish(index, ok) => {
                    let (id, key, at, version, bytes) = self.flight.remove(index);
                    let current = version == self.readers.version();
                    let required = self
                        .job
                        .as_ref()
                        .is_some_and(|job| job.contains(&(key, at)));
                    let draining = self.readers.draining;
                    let result = if ok {
                        let value = frame(key, at);
                        Ok(Fr {
                            value,
                            bytes,
                            pinned: false,
                        })
                    } else {
                        // The reader's guard releases (after unlock).
                        Err(MediaError::Backend(format!("decode {key}@{at} v{version}")))
                    };
                    let (frame_back, _) = self.readers.deliver(id, at, version, result, self.now);
                    let kept = ok && frame_back.is_none();
                    assert!(
                        !(kept && draining && !required),
                        "K-2: lookahead kept draining"
                    );
                    if let Some(back) = &frame_back {
                        assert_eq!(
                            back.value,
                            frame(key, at),
                            "a returned frame was relabelled"
                        );
                    }
                    self.drop_frames(frame_back.into_iter().collect());
                    if !ok {
                        self.readers.release(bytes);
                    }
                    let fresh = if current { "current" } else { "stale" };
                    let need = if required { "required" } else { "lookahead" };
                    let drain = if draining { "-draining" } else { "" };
                    format!(
                        "finish-{}×{fresh}-{need}{drain}",
                        if ok { "ok" } else { "err" }
                    )
                }
                Event::Cancel(index) => {
                    let (id, .., bytes) = self.flight.remove(index);
                    self.readers.stopped(id, self.now);
                    self.readers.release(bytes);
                    "cancel".into()
                }
                Event::Admit => self.admit(),
                Event::Render => {
                    let job = self.job.clone().expect("a job");
                    for (key, at) in &job {
                        let ring = self.readers.rings.get_mut(key);
                        if let Some(frame) = ring.and_then(|ring| ring.get_mut(at)) {
                            frame.pinned = true;
                        }
                    }
                    self.render = Some((job, std::mem::take(&mut self.granted)));
                    "render".into()
                }
                Event::Done => {
                    let (job, generated) = self.render.take().expect("a render");
                    for (key, at) in &job {
                        let ring = self.readers.rings.get_mut(key);
                        if let Some(frame) = ring.and_then(|ring| ring.get_mut(at)) {
                            frame.pinned = false;
                        }
                    }
                    // The renderer keeps only this job's rasters (G).
                    self.titles += generated;
                    let excess = self.titles.saturating_sub(self.generated);
                    self.titles -= excess;
                    self.readers.release(excess);
                    "done".into()
                }
                Event::Exit(index) => {
                    let id = self.closing.remove(index);
                    self.book.forget(id);
                    self.readers.exited(id);
                    "exit×retiring".into()
                }
                Event::Poll(index) => {
                    let id = self.waiting[index];
                    let head = self.book.tickets.front().map(|(ticket, _)| *ticket);
                    match self.book.poll(id) {
                        Poll::Granted(granted) => {
                            assert_eq!(head, Some(id), "a grant bypassed the FIFO head");
                            self.waiting.remove(index);
                            self.readers.granted(id, Some(granted), self.now);
                            let short = granted < self.readers.want;
                            format!("poll→granted{}", if short { "-short" } else { "" })
                        }
                        Poll::Cancelled => {
                            self.waiting.remove(index);
                            self.readers.granted(id, None, self.now);
                            "poll→cancelled".into()
                        }
                        Poll::Wait if head == Some(id) => "poll→wait-none-free".into(),
                        Poll::Wait => "poll→wait-behind".into(),
                    }
                }
                Event::Release(index) => {
                    let id = self.releasing.remove(index);
                    self.book.release(id);
                    self.readers.closed(id);
                    "release".into()
                }
                Event::Assign { fail } => {
                    let assigned = self.readers.assign(self.now);
                    assigned.cancel.iter().for_each(|id| self.book.cancel(*id));
                    let any = !assigned.spawn.is_empty();
                    for (id, _) in assigned.spawn {
                        if fail {
                            let error = MediaError::Backend("decode-reader: injected".into());
                            self.readers.fail_start(id, &error);
                        } else {
                            self.book.join(id);
                            self.live.push(id);
                        }
                    }
                    format!("assign-{}×{}", if fail { "fail" } else { "ok" }, any)
                }
                Event::Tick => {
                    self.now += QUIESCENCE;
                    let idle = (self.readers.slots.iter())
                        .any(|slot| matches!(slot.state, ReaderState::Idle { .. }));
                    format!("tick×{}", if idle { "idle" } else { "none" })
                }
                Event::Shutdown => {
                    let states: BTreeSet<_> =
                        self.live.iter().map(|id| self.state_of(*id)).collect();
                    (self.shutdown, self.book.shutdown) = (true, true);
                    // The preview goes: its drop retires every reader.
                    self.readers.retire_all();
                    format!("shutdown×{states:?}")
                }
            }
        }

        /// A reader's `next` under the lock, and what the thread does.
        fn step(&mut self, index: usize) -> String {
            let id = self.live[index];
            let state = self.state_of(id);
            let slot = self.readers.slots.iter().find(|slot| slot.id == id);
            let ahead = slot.map_or(0, |slot| self.lookahead(slot.key));
            let position = slot.and_then(|slot| slot.last);
            let before = (self.readers.draining, self.readers.live);
            match self.readers.next(id, self.now, self.shutdown) {
                Next::Decode {
                    at, version, bytes, ..
                } => {
                    // Amendment R43: after its first decode in a plan
                    // version a reader only moves past its position: at
                    // most one rewind per job, that first decode.
                    if !self.started.insert((id, version)) {
                        assert!(
                            position.is_none_or(|last| at > last),
                            "R43: reader {id} rewound to {at} from {position:?} within v{version}"
                        );
                    }
                    let key = self.key(id);
                    let required = self
                        .job
                        .as_ref()
                        .is_some_and(|job| job.contains(&(key, at)));
                    if !required {
                        // K-2, independently: ¬draining, live + f ≤ C − H
                        // and the source's lookahead + f ≤ its share.
                        let h = self.job.as_ref().map_or(0, Vec::len) * F;
                        let share = (C - h).saturating_sub(self.generated) / self.sources.max(1);
                        let (draining, live) = before;
                        assert!(!draining, "K-2: lookahead started draining");
                        assert!(live + F <= C - h, "K-2: lookahead over C − H");
                        assert!(ahead + F <= share, "K-2: lookahead over its share");
                    }
                    // The reader clears its stop flag under `Sched`.
                    self.stops.remove(&id);
                    self.flight.push((id, key, at, version, bytes));
                    let threads = self.slot(id).threads;
                    assert!(threads >= 1, "a decoder without permits");
                    self.decodes.push((key, threads));
                    let deferred = threads > self.readers.want
                        && (self.readers.slots.iter()).any(|slot| {
                            slot.state == ReaderState::PermitWait
                                || slot.threads > 0 && slot.threads < self.readers.want
                        });
                    if deferred {
                        // Review A F2: only a required decode defers a shrink.
                        assert!(required, "lookahead decoded before a needed shrink");
                        return format!("step×{state}→decode-shrink-deferred");
                    }
                    format!("step×{state}→decode")
                }
                Next::Open { want } => {
                    let behind = !self.book.tickets.is_empty();
                    self.book.enqueue(id, want);
                    self.waiting.push(id);
                    format!("step×{state}→open{}", if behind { "-behind" } else { "" })
                }
                Next::Close => {
                    let threads = self.slot(id).threads;
                    self.releasing.push(id);
                    let why = if threads > self.readers.want {
                        "shrink"
                    } else {
                        "grow"
                    };
                    format!("step×{state}→close-{why}")
                }
                Next::Discard { bytes, .. } => {
                    self.readers.release(bytes);
                    format!("step×{state}→discard")
                }
                Next::Wait { until } => {
                    assert!(until > self.now, "a wait that never sleeps");
                    let blocked = self.state_of(id) == "budget-wait";
                    format!(
                        "step×{state}→{}",
                        if blocked { "budget-wait" } else { "wait" }
                    )
                }
                Next::Retire => {
                    self.live.remove(index);
                    self.closing.push(id);
                    let prompt = self
                        .readers
                        .slots
                        .iter()
                        .any(|slot| slot.state == ReaderState::PermitWait)
                        && !self.shutdown;
                    format!("step×{state}→retire{}", if prompt { "-prompt" } else { "" })
                }
            }
        }

        /// Post `demand` as the monitor's `schedule` does.
        fn post(&mut self, demand: &[(u8, Vec<i64>, Vec<i64>)], generated: usize) -> String {
            if self.shutdown {
                return "post×shutdown".into();
            }
            // The last job's unrendered G returns (it was superseded).
            self.readers.release(std::mem::take(&mut self.granted));
            let quiet = self.flight.is_empty();
            let required: BTreeSet<(u8, i64)> = demand
                .iter()
                .flat_map(|(k, r, _)| r.iter().map(|t| (*k, *t)))
                .collect();
            let regions = plan_regions(demand, self.readers.limit()).map(|planned| planned.regions);
            let over = !self.readers.fits(required.len() * F + generated);
            let fallback = regions.is_none() || over;
            let sizes = if fallback {
                HashMap::new()
            } else {
                demand.iter().map(|(k, ..)| (*k, F)).collect()
            };
            let regions = regions.filter(|_| !over).unwrap_or_default();
            let posted = self.readers.post(regions, (sizes, generated), self.now);
            for (id, _) in &posted.spawn {
                self.book.join(*id);
            }
            self.live.extend(posted.spawn.iter().map(|(id, _)| *id));
            let cancelled = !posted.cancel.is_empty();
            posted.cancel.iter().for_each(|id| self.book.cancel(*id));
            self.drop_frames(posted.dropped.0);
            self.job = (!fallback).then(|| required.into_iter().collect());
            (self.generated, self.admitting) = (generated, !fallback);
            self.sources = demand.len();
            if fallback {
                // More sources than readers, or a set over C: K-3.
                return format!("post→fallback-{}", if over { "budget" } else { "readers" });
            }
            if cancelled {
                return "post→cancel-ticket".into();
            }
            format!("post×{}", if quiet { "quiet" } else { "decoding" })
        }

        /// K-2 as the preview's `schedule` loop does it.
        fn admit(&mut self) -> String {
            let generated = if self.admitting { self.generated } else { 0 };
            match self.readers.admit(generated) {
                Admission::Ready { generated } => {
                    self.granted += generated;
                    self.admitting = false;
                    "admit→ready".into()
                }
                Admission::Wait { evicted, stop } => {
                    let label = format!(
                        "admit→wait{}{}",
                        if evicted.is_empty() { "" } else { "-evict" },
                        if stop.is_empty() { "" } else { "-stop" }
                    );
                    self.drop_frames(evicted);
                    self.stops.extend(stop);
                    // The title rasters go too.
                    self.readers.release(std::mem::take(&mut self.titles));
                    label
                }
            }
        }

        /// K-5, independently: `key`'s lookahead bytes, resident and in
        /// flight (frames the job does not require).
        fn lookahead(&self, key: u8) -> usize {
            let job = self.job.as_deref().unwrap_or_default();
            let ring = self.readers.rings.get(&key).into_iter().flatten();
            let resident = ring.filter(|(at, _)| !job.contains(&(key, **at)));
            let flying = (self.flight.iter())
                .filter(|(_, k, at, ..)| *k == key && !job.contains(&(key, *at)));
            resident.map(|(_, f)| f.bytes).sum::<usize>()
                + flying.map(|(.., bytes)| bytes).sum::<usize>()
        }

        fn slot(&self, id: u64) -> &Slot<u8> {
            let slot = self.readers.slots.iter().find(|slot| slot.id == id);
            slot.expect("a live reader has a slot")
        }

        fn key(&self, id: u64) -> u8 {
            (self.readers.slots.iter())
                .find(|slot| slot.id == id)
                .map(|slot| slot.key)
                .expect("a live reader has a slot")
        }

        /// The safety invariants, after every event.
        fn check(&self) {
            let readers = &self.readers;
            // K-1/I12: live counts every owner exactly, and never passes C.
            let rings: usize = readers
                .rings
                .values()
                .flat_map(BTreeMap::values)
                .map(|f| f.bytes)
                .sum();
            let reserved: usize = readers.reserved.values().sum();
            let flying: usize = self.flight.iter().map(|(.., bytes)| bytes).sum();
            let rendering = self.render.as_ref().map_or(0, |(_, generated)| *generated);
            let owners = rings + reserved + flying + self.granted + self.titles;
            assert_eq!(
                readers.live,
                owners + rendering,
                "K-1: live bytes and their owners"
            );
            assert!(readers.live().1 <= C, "I12: live bytes over C");
            assert!(
                readers.slots.len() <= readers.limit(),
                "more readers than R"
            );
            // I11: reader frame threads ≤ P; the book and the slots agree;
            // a ticket exactly for each reader in `PermitWait`.
            assert!(self.book.in_use() <= self.book.pool, "permits over P");
            for slot in &readers.slots {
                let held = self.book.held.get(&slot.id).copied().unwrap_or(0);
                assert_eq!(slot.threads, held, "reader {} threads", slot.id);
            }
            let tickets: BTreeSet<u64> = self.book.tickets.iter().map(|(id, _)| *id).collect();
            assert_eq!(
                tickets.len(),
                self.book.tickets.len(),
                "a reader queued twice"
            );
            assert_eq!(tickets, self.waiting.iter().copied().collect(), "tickets");
            // Amendment R43: only live readers' cancels are kept.
            assert!(
                self.book.cancelled.is_subset(&self.book.live),
                "a cancel outlived its reader"
            );
            for key in 0..4u8 {
                let per_key = readers.slots.iter().filter(|slot| slot.key == key).count();
                assert!(
                    per_key <= READERS_PER_SOURCE,
                    "more than two readers of {key}"
                );
            }
            for (key, at, (version, _)) in readers.failures.iter() {
                assert_eq!(*version, readers.version(), "a stale failure was kept");
                assert!(
                    readers.required.contains(key, at),
                    "a lookahead failure was kept"
                );
            }
            for (key, ring) in &readers.rings {
                let wanted = readers.wanted.get(key);
                for (at, value) in ring {
                    assert!(
                        wanted.is_some_and(|w| w.contains(at)),
                        "an unwanted ring frame"
                    );
                    assert_eq!(value.value, frame(*key, *at), "a relabelled ring frame");
                }
            }
            let mut decoding = HashSet::new();
            for slot in &readers.slots {
                if let ReaderState::Decoding { at, .. } = slot.state {
                    assert!(
                        decoding.insert((slot.key, at)),
                        "two readers decode one frame"
                    );
                }
            }
            // No lost required request.
            if let (Some(job), false) = (&self.job, self.shutdown) {
                for (key, at) in job {
                    let resolved = readers
                        .rings
                        .get(key)
                        .is_some_and(|ring| ring.contains_key(at))
                        || readers.failures.contains(key, *at);
                    let owned = readers.slots.iter().any(|slot| {
                        slot.key == *key
                            && slot.state != ReaderState::Retiring
                            && slot.plan.required.contains(at)
                    });
                    let waiting = (readers.pending.iter())
                        .any(|(k, region)| k == key && region.required.contains(at));
                    assert!(resolved || owned || waiting, "required {key}@{at} was lost");
                }
            }
        }

        /// A fair run with no new post and no clock: every reader steps,
        /// every decode succeeds, every closing reader exits.
        fn settle(&mut self) {
            for _ in 0..BUDGET {
                let done = self.flight.is_empty()
                    && self.closing.is_empty()
                    && self.waiting.is_empty()
                    && self.releasing.is_empty();
                let resolved = !self.admitting
                    && (self.job.as_ref()).is_none_or(|job| self.readers.resolve(job).is_some());
                let quiet = self.live.iter().all(|id| {
                    let mut probe = self.readers.clone();
                    matches!(probe.next(*id, self.now, self.shutdown), Next::Wait { .. })
                });
                if done && quiet && (resolved && !self.readers.waiting() || self.shutdown) {
                    return;
                }
                if !self.shutdown {
                    self.apply(Event::Assign { fail: false });
                }
                if self.render.is_some() {
                    self.apply(Event::Done);
                }
                if self.admits() {
                    self.apply(Event::Admit);
                }
                for index in self.stepping().into_iter().rev() {
                    self.apply(Event::Step(index));
                }
                while !self.flight.is_empty() {
                    self.apply(Event::Finish(0, true));
                }
                while !self.closing.is_empty() {
                    self.apply(Event::Exit(0));
                }
                while !self.releasing.is_empty() {
                    self.apply(Event::Release(0));
                }
                for index in (0..self.waiting.len()).rev() {
                    self.apply(Event::Poll(index));
                }
                self.check();
            }
            panic!("the fair run did not settle within {BUDGET} steps");
        }

        /// Liveness: a fair run resolves the job, or after shutdown every
        /// reader exits; a quiescence tick then retires every reader.
        fn check_live(&self) {
            let mut world = self.clone();
            if world.shutdown {
                // H-6: shutdown ends every permit wait at once, before any
                // holder frees a permit.
                for id in world.waiting.clone() {
                    let poll = world.book.clone().poll(id);
                    assert!(matches!(poll, Poll::Cancelled), "shutdown left {id} queued");
                }
            }
            world.settle();
            if world.shutdown {
                assert!(world.readers.slots.is_empty(), "a reader outlived shutdown");
                assert_eq!(world.book.in_use(), 0, "permits outlived shutdown");
                return;
            }
            world.apply(Event::Tick);
            world.settle();
            assert!(world.readers.slots.is_empty(), "a quiescent reader stayed");
            assert_eq!(world.book.in_use(), 0, "a retired reader kept permits");
            assert!(world.book.tickets.is_empty() && world.book.cancelled.is_empty());
        }
    }

    fn explore(world: &World, depth: usize, cells: &mut BTreeSet<String>, visited: &mut usize) {
        *visited += 1;
        if depth == 0 {
            world.check_live();
            return;
        }
        for event in world.events() {
            let mut next = world.clone();
            cells.insert(next.apply(event));
            next.check();
            explore(&next, depth - 1, cells, visited);
        }
    }

    /// The (event × state) cells the model must reach, or it is vacuous.
    const CELLS: [&str; 38] = [
        "post→fallback-readers",
        "post×decoding",
        "step×idle→decode",
        "step×idle→wait",
        "step×idle→retire",
        "step×retiring→retire",
        "finish-ok×current-required",
        "finish-ok×stale-required",
        "finish-err×current-required",
        "finish-err×stale-required",
        "finish-err×current-lookahead",
        "assign-fail×true",
        "tick×idle",
        "shutdown×{\"decoding\"}",
        "shutdown×{\"idle\"}",
        // S2b-2 (H-5, I11).
        "step×idle→open",
        "step×idle→open-behind",
        "step×idle→close-shrink",
        "step×idle→close-grow",
        "step×idle→decode-shrink-deferred",
        "step×idle→retire-prompt",
        "poll→granted",
        "poll→granted-short",
        "poll→wait-behind",
        "poll→wait-none-free",
        "poll→cancelled",
        "post→cancel-ticket",
        // S2b-3 (K-1…K-5, I12).
        "post→fallback-budget",
        "admit→ready",
        "admit→wait-evict",
        "admit→wait-stop",
        "cancel",
        "finish-ok×stale-lookahead-draining",
        "step×idle→budget-wait",
        "step×budget-wait→decode",
        "step×budget-wait→wait",
        "render",
        "done",
    ];

    /// I15 (S2b-1): every sequence of five events from each P's start (four
    /// from the two targeted starts below), then the liveness run from every
    /// leaf. Bounded exploration of the pure transitions: condvar wake-ups
    /// and cache clears are not modelled (their witnesses are in preview).
    #[test]
    #[cfg_attr(
        not(feature = "slow-tests"),
        ignore = "slow tier: cargo test --features slow-tests"
    )]
    fn the_reader_model_holds_for_every_short_sequence() {
        let mut cells = BTreeSet::new();
        let mut visited = 0;
        for parallelism in [1, 2, 3, 20] {
            let mut world = World::new(parallelism);
            // Start from a posted job with its readers running.
            world.apply(Event::Post(1));
            explore(&world, 5, &mut cells, &mut visited);
        }
        // A reader holding 16 of 20 permits when the plan widens: it
        // shrinks, and the head ticket waits with none free.
        let mut world = World::new(20);
        world.apply(Event::Post(0));
        world.settle();
        world.apply(Event::Post(3));
        world.apply(Event::Admit);
        explore(&world, 4, &mut cells, &mut visited);
        // K-2: job 0's reader decodes its lookahead when a wider set that
        // still wants it arrives: admission drains, stops and evicts.
        let mut world = World::new(20);
        for event in [Event::Post(0), Event::Admit, Event::Step(0), Event::Poll(0)] {
            world.apply(event);
        }
        for event in [Event::Step(0), Event::Finish(0, true), Event::Step(0)] {
            world.apply(event);
        }
        assert_eq!(world.flight.len(), 1, "a lookahead decode in flight");
        explore(&world, 4, &mut cells, &mut visited);
        // K-2: readers whose required frames are decoded wait on the
        // budget for their lookahead (Amendment R43: a reader walks its
        // required times before any lookahead).
        let mut world = World::new(20);
        world.apply(Event::Post(1));
        world.apply(Event::Admit);
        world.settle();
        let states: Vec<_> = world.live.iter().map(|id| world.state_of(*id)).collect();
        assert!(states.contains(&"budget-wait"), "{states:?}");
        explore(&world, 4, &mut cells, &mut visited);
        let missing: Vec<_> = CELLS
            .iter()
            .filter(|cell| !cells.contains(**cell))
            .collect();
        assert!(
            missing.is_empty(),
            "uncovered cells {missing:?}; covered {cells:?}"
        );
        assert!(visited > 10_000, "{visited} states");
        eprintln!("{visited} states, {} cells", cells.len());
    }

    /// I15 (S2b-1): seeded sequences, longer than the exhaustive depth.
    #[test]
    fn the_reader_model_holds_for_seeded_sequences() {
        let mut cells = BTreeSet::new();
        for seed in 1..=400u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut below = |bound: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                usize::try_from(state % bound as u64).expect("index")
            };
            let mut world = World::new([1, 2, 3, 20][below(4)]);
            for step in 0..48 {
                let events = world.events();
                let mut event = events[below(events.len())];
                // Shutdown is terminal: keep it rare.
                if matches!(event, Event::Shutdown) && step < 40 {
                    event = Event::Tick;
                }
                cells.insert(world.apply(event));
                world.check();
                if step % 8 == 7 {
                    world.check_live();
                }
            }
            world.check_live();
        }
        assert!(cells.len() >= CELLS.len(), "{cells:?}");
    }

    /// H-3: a reader owed a frame another reader is decoding for an older
    /// plan does not quiesce; when that decode fails stale, it re-demands it.
    #[test]
    fn an_owed_reader_outlives_the_quiescence_deadline() {
        let mut world = World::new(20);
        world.apply(Event::Post(2));
        world.apply(Event::Admit);
        let (near, far) = (world.live[0], world.live[1]);
        for index in [0, 1] {
            assert_eq!(world.apply(Event::Step(index)), "step×idle→open");
            world.apply(Event::Poll(0));
        }
        world.apply(Event::Step(0));
        world.apply(Event::Step(1));
        // `far` decodes 40 and 41, so its cursor is nearest a new region.
        world.apply(Event::Finish(1, true));
        world.apply(Event::Step(1));
        world.apply(Event::Finish(1, true));
        let regions = vec![(
            0u8,
            Region {
                required: vec![0],
                ..Region::default()
            },
        )];
        let posted = world
            .readers
            .post(regions, (HashMap::from([(0, F)]), 0), world.now);
        world.drop_frames(posted.dropped.0);
        world.job = Some(vec![(0, 0)]);
        world.apply(Event::Admit);
        let plan = |world: &World, id| {
            let slot = world.readers.slots.iter().find(|slot| slot.id == id);
            slot.expect("slot").plan.required.clone()
        };
        assert_eq!((plan(&world, far), plan(&world, near)), (vec![0], vec![]));
        assert_eq!(
            world.readers.next(far, world.now, false),
            Next::Wait { until: QUIESCENCE }
        );
        world.apply(Event::Tick);
        let label = world.apply(Event::Step(1));
        world.check();
        assert_eq!(label, "step×idle→wait", "the owed reader stays");
        // The older plan's decode of 0 fails: dropped, and re-demanded.
        let label = world.apply(Event::Finish(0, false));
        assert_eq!(label, "finish-err×stale-required");
        assert!(world.readers.failures.is_empty());
        // Unreserved again: the preview re-admits it (K-2).
        assert_eq!(world.apply(Event::Admit), "admit→ready");
        assert_eq!(world.apply(Event::Step(1)), "step×idle→decode");
        world.check_live();
    }

    /// K-2 (S2b-3): a source's lookahead stops at its share
    /// (C − G − H) / n, here below C − H: G counts from the post.
    #[test]
    fn lookahead_stops_at_its_share_of_c_less_g() {
        let mut readers = Model::new(20).with_budget(10 * F);
        let demand = [(0, vec![0], vec![1, 2, 3, 4])];
        let regions = plan_regions(&demand, readers.limit())
            .expect("a reader")
            .regions;
        readers.post(regions, (HashMap::from([(0, F)]), 6 * F), Duration::ZERO);
        // share = (10 − 6 − 1) f = 3f; C − H = 9f.
        for at in 1..=3 {
            assert!(readers.admissible(&0), "lookahead {at} is within the share");
            let fr = Fr {
                value: frame(0, at),
                bytes: F,
                pinned: false,
            };
            readers.rings.entry(0).or_default().insert(at, fr);
            assert!(readers.reserve(F, usize::MAX));
        }
        assert!(!readers.admissible(&0), "a fourth frame passes the share");
    }

    /// K-5 (S2b-3): a drain evicts unpinned lookahead of sources over
    /// their share first, farthest from the required times first, and only
    /// what the set needs; required and pinned frames stay.
    #[test]
    fn eviction_takes_over_share_sources_then_the_farthest() {
        let mut readers = Model::new(20).with_budget(10 * F);
        let demand = [(0, vec![0], vec![1, 2, 3, 4, 5]), (1, vec![0], vec![1, 2])];
        let regions = plan_regions(&demand, readers.limit())
            .expect("two readers")
            .regions;
        let sizes = HashMap::from([(0, F), (1, F)]);
        readers.post(regions, (sizes, 4 * F), Duration::ZERO);
        let fr = |key: u8, at: i64| Fr {
            value: frame(key, at),
            bytes: F,
            pinned: key == 0 && at == 5,
        };
        for (key, ats) in [(0u8, 1..=6), (1, 1..=2)] {
            let ring = readers.rings.entry(key).or_default();
            ring.extend(ats.map(|at| (at, fr(key, at))));
        }
        assert!(readers.reserve(8 * F, usize::MAX));
        // H = 2f, G = 4f: share = (10 − 2 − 4) f / 2 = 2f. Source 0 holds
        // 6f (over), source 1 2f (not over). Live 8f + the missing 2f + G
        // = 14f: 4f must go.
        let Admission::Wait { evicted, stop } = readers.admit(4 * F) else {
            panic!("the set does not fit beside the lookahead");
        };
        let order: Vec<u32> = evicted.iter().map(|f| f.value).collect();
        assert_eq!(order, [frame(0, 6), frame(0, 4), frame(0, 3), frame(0, 2)]);
        assert!(stop.is_empty());
        assert!(!readers.admissible(&1), "no lookahead while draining");
    }

    /// K-5 (review B F4): a drain evicts the lookahead behind its source's
    /// travel first: forward (99 → 100) evicts 99 before 101, a reversal
    /// (101 → 100) evicts 101 before 99, and a tie (99 and 101 → 100: steps
    /// +1 and −1) is forward.
    #[test]
    fn eviction_follows_the_travel_direction() {
        for (previous, first) in [(&[99][..], 99), (&[101][..], 101), (&[99, 101][..], 99)] {
            let mut readers = Model::new(20).with_budget(4 * F);
            let sizes = || (HashMap::from([(0, F)]), 0);
            let region = |required: &[i64], lookahead: &[i64]| {
                let region = Region {
                    required: required.to_vec(),
                    lookahead: lookahead.to_vec(),
                    ..Region::default()
                };
                vec![(0u8, region)]
            };
            readers.post(region(previous, &[]), sizes(), Duration::ZERO);
            readers.post(region(&[100], &[99, 101]), sizes(), Duration::ZERO);
            for at in [99, 101] {
                let fr = Fr {
                    value: frame(0, at),
                    bytes: F,
                    pinned: false,
                };
                readers.rings.entry(0).or_default().insert(at, fr);
            }
            assert!(readers.reserve(2 * F, usize::MAX));
            // Live 2f + the missing 100 (f) + G 2f = 5f > C = 4f: one goes.
            let Admission::Wait { evicted, .. } = readers.admit(2 * F) else {
                panic!("{previous:?}: the set does not fit beside the lookahead");
            };
            let order: Vec<u32> = evicted.iter().map(|f| f.value).collect();
            assert_eq!(order, [frame(0, first)], "{previous:?} → 100");
        }
    }

    /// S-3 [S2c]: one paused job requiring `t` of source 0 (in-point
    /// `floor`, G = `g`), its windows held as the preview holds them, then
    /// served; returns the times decoded, in order.
    fn paused_step(readers: &mut Model, t: i64, floor: i64, g: usize) -> Vec<i64> {
        let sizes = HashMap::from([(0u8, F)]);
        let (windows, refills) = readers.backward(&[(0, t, floor)], &sizes, F + g);
        let mut required = vec![t];
        required.extend(refills.into_iter().flat_map(|(_, times)| times));
        let regions = plan_regions(&[(0, required, Vec::new())], readers.limit());
        readers.hold(windows, HashMap::new());
        let posted = readers.post(
            regions.expect("a reader").regions,
            (sizes, g),
            Duration::ZERO,
        );
        let dropped: usize = posted.dropped.0.iter().map(Fr::bytes).sum();
        readers.release(dropped);
        let admitted = readers.admit(g);
        assert!(
            matches!(admitted, Admission::Ready { .. }),
            "{t}: the set fits"
        );
        let mut decoded = BTreeMap::new();
        drive(readers, &mut decoded);
        readers.release(g);
        let resolved = readers.resolve(&[(0, t)]).expect("t resolved");
        assert_eq!(
            resolved[0].as_ref().ok().map(|f| f.value),
            Some(frame(0, t))
        );
        let mut times: Vec<i64> = decoded.into_values().flatten().collect();
        times.sort_unstable();
        times
    }

    /// S-3 [S2c]: a backward paused step to a frame not resident refills
    /// [max(floor, t − B + 1), t], B = clamp(⌊share / f⌋, 1, 16) with share
    /// = (C − G − H) / n, as required frames (K-2: the peak stays within C);
    /// a step inside the window decodes nothing, a step below it refills
    /// again, and a forward step never refills.
    #[test]
    fn a_backward_step_refills_a_bounded_window_and_then_hits() {
        // (C, G, floor, the window refilled at 39 from 40)
        let cases = [
            (100 * F, 0, 0, Some(24)),  // B = 16, the ceiling
            (10 * F, 0, 0, Some(31)),   // share = 9f: B = 9
            (5 * F, F, 0, Some(37)),    // share = (5 − 1 − 1) f: B = 3
            (100 * F, 0, 35, Some(35)), // the clip's in-point
            (2 * F, F, 0, None),        // share 0: B = 1, no window
        ];
        for (c, g, floor, start) in cases {
            let label = format!("C {c} G {g} floor {floor}");
            let mut readers = Model::new(20).with_budget(c);
            assert_eq!(paused_step(&mut readers, 40, floor, g), [40], "{label}");
            assert_eq!(
                paused_step(&mut readers, 41, floor, g),
                [41],
                "{label}: forward"
            );
            let start = start.unwrap_or(39);
            let window: Vec<i64> = (start..=39).collect();
            assert_eq!(
                paused_step(&mut readers, 39, floor, g),
                window,
                "{label}: refill"
            );
            for t in (start..39).rev() {
                assert!(
                    paused_step(&mut readers, t, floor, g).is_empty(),
                    "{label}: hit {t}"
                );
            }
            if start > floor {
                let decoded = paused_step(&mut readers, start - 1, floor, g);
                assert_eq!(decoded.last(), Some(&(start - 1)), "{label}: refill again");
                assert_eq!(decoded.len(), window.len(), "{label}: the same B");
            }
            assert!(
                readers.live().1 <= c,
                "{label}: peak {:?} over C",
                readers.live()
            );
        }
    }

    /// Amendment R52 [S2c]: only a step refills. With B = 9 (C = 10f) a
    /// target at or below last − B, `last` the source's last required
    /// time, seeks alone (a jump); last − B + 1 refills; and a step back
    /// from a jump's target refills as any step does.
    #[test]
    fn only_a_step_within_b_of_the_last_time_refills() {
        // (path, the times its last step decodes)
        let cases: [(&[i64], Vec<i64>); 4] = [
            (&[40, 31], vec![31]),                // last − B: a jump
            (&[40, 32], (24..=32).collect()),     // last − B + 1: a step
            (&[40, 20], vec![20]),                // far below
            (&[40, 31, 30], (22..=30).collect()), // a step from the jump
        ];
        for (path, expected) in cases {
            let mut readers = Model::new(20).with_budget(10 * F);
            let mut decoded = Vec::new();
            for t in path {
                decoded = paused_step(&mut readers, *t, 0, 0);
            }
            assert_eq!(decoded, expected, "{path:?}");
        }
    }

    /// S-3 [S2c] with K-5: a held window's frames are evicted by travel:
    /// dragging back (39 → 36) evicts those above the playhead first, and
    /// after a reversal (35 → 36) those below it.
    #[test]
    fn a_held_window_is_evicted_behind_the_travel_after_a_reversal() {
        for (path, first) in [
            (&[40, 39, 36][..], [39, 38]),
            (&[40, 39, 35, 36][..], [31, 32]),
        ] {
            let mut readers = Model::new(20).with_budget(10 * F);
            for t in path {
                paused_step(&mut readers, *t, 0, 0);
            }
            // The window is [31, 39] (B = 9), 9f live. A job requiring 36
            // and source 1's 0 with G = 2f: 9f + f + 2f > C = 10f.
            let sizes = HashMap::from([(0u8, F), (1, F)]);
            let steps = [(0u8, 36, 0), (1, 0, 0)];
            let (windows, refills) = readers.backward(&steps, &sizes, 4 * F);
            assert!(refills.is_empty(), "{path:?}: 36 is a hit");
            assert_eq!(windows.get(&0), Some(&(31, 39)), "{path:?}");
            let demand = [(0u8, vec![36], Vec::new()), (1, vec![0], Vec::new())];
            let regions = plan_regions(&demand, readers.limit()).expect("readers");
            readers.hold(windows, HashMap::new());
            readers.post(regions.regions, (sizes, 2 * F), Duration::ZERO);
            let Admission::Wait { evicted, .. } = readers.admit(2 * F) else {
                panic!("{path:?}: the set does not fit beside the window");
            };
            let order: Vec<u32> = evicted.iter().map(|f| f.value).collect();
            assert_eq!(order, first.map(|at| frame(0, at)), "{path:?}");
        }
    }

    /// Amendment R59 [S2c]: one paused post of `steps` (source, t, in-point)
    /// with each window source's kept size `kept`, its windows held as the
    /// preview holds them; returns the admission.
    fn post_paused(
        readers: &mut Model,
        steps: &[(u8, i64, i64)],
        kept: HashMap<u8, usize>,
    ) -> Admission<Fr> {
        let sizes: HashMap<u8, usize> = steps.iter().map(|(key, ..)| (*key, F)).collect();
        let (windows, refills) = readers.backward(steps, &sizes, steps.len() * F);
        let demand: Vec<(u8, Vec<i64>, Vec<i64>)> = (steps.iter())
            .map(|(key, t, _)| {
                let window = refills.iter().filter(|(k, _)| k == key);
                let mut required = vec![*t];
                required.extend(window.flat_map(|(_, times)| times.iter().copied()));
                (*key, required, Vec::new())
            })
            .collect();
        let regions = plan_regions(&demand, readers.limit()).expect("readers");
        readers.hold(windows, kept);
        let posted = readers.post(regions.regions, (sizes, 0), Duration::ZERO);
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        readers.admit(0)
    }

    /// Amendment R59 [S2c] (the two-source liveness witness): source 0's
    /// reader keeps a window's decoded frames (36–38 of [36, 39]); a step to
    /// 35 beside source 1's 0 refills [27, 35], so 36–38 are discarded and
    /// their charges stay with that reader until its decoder drops them. The
    /// new set does not fit beside them (d = 2f), and the reader has no
    /// decode it may start. It drops them at once (a discard-only job), so
    /// source 1's frame is admitted without that reader retiring.
    #[test]
    fn a_reader_holding_discards_drops_them_so_the_other_source_is_admitted() {
        let mut readers = Model::new(20).with_budget(20 * F);
        paused_step(&mut readers, 40, 36, 0);
        let ready = post_paused(&mut readers, &[(0, 39, 36)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = (readers.slots.iter().find(|slot| slot.key == 0)).map(|slot| slot.id);
        let id = id.expect("source 0's reader");
        // The refill only: 39 converted, 36–38 kept (decoded).
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                break (at, version, bytes);
            }
        };
        assert_eq!(refill.0, 39, "the refill's t");
        deliver_ok(&mut readers, id, 0, refill);
        assert_eq!(readers.slots[0].retained, BTreeSet::from([36, 37, 38]));
        let steps = [(0, 35, 0), (1, 0, 0)];
        let waited = post_paused(&mut readers, &steps, HashMap::from([(0, 2 * F)]));
        assert!(
            matches!(waited, Admission::Wait { .. }),
            "the set (f + 8 × 2f + f) does not fit beside the 3f discarded"
        );
        let ids: Vec<u64> = readers.slots.iter().map(|slot| slot.id).collect();
        for id in &ids {
            step_reader(&mut readers, *id);
        }
        assert!(
            readers.slots.iter().any(|slot| slot.id == id),
            "the reader holding the discards has not retired"
        );
        assert!(
            matches!(readers.admit(0), Admission::Ready { .. }),
            "R59: source 1's 0 is admitted without waiting for the reader to retire"
        );
        let mut decoded = BTreeMap::new();
        drive(&mut readers, &mut decoded);
        assert!(
            readers.resolve(&[(0, 35), (1, 0)]).is_some(),
            "both resolved"
        );
    }

    /// Amendment R61 [S2c] (reviews A1/B1, the stale refill): source 0's
    /// reader refills [4, 19] (B = 16, GOP 10: t's own decode keeps only
    /// 10–18). While that decode runs, a newer post requires `target`: a
    /// seek below the window (3, 2) or a step inside it (8, with the
    /// window's kept frames below it continued). The refill then completes
    /// with exact kept coverage from 10. R75 D14 removes only unavailable
    /// optional continuation after supersession. The target stays required and reserved, the
    /// held window as posted, and the reader delivers the target; nothing
    /// stays charged once the job is done but the ring's frames.
    #[test]
    fn a_superseded_refill_leaves_the_newer_plan_whole() {
        for target in [3, 2, 8] {
            let mut readers = Model::new(20).with_budget(100 * F);
            paused_step(&mut readers, 20, 0, 0);
            let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::new());
            assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
            let id = readers.slots[0].id;
            let refill = loop {
                if let Next::Decode {
                    at,
                    version,
                    bytes,
                    from,
                    ..
                } = step_reader(&mut readers, id)
                {
                    assert_eq!(from, Some(4), "the refill's window");
                    break (at, version, bytes);
                }
            };
            assert_eq!(refill.0, 19, "the refill's t");
            let ready = post_paused(&mut readers, &[(0, target, 0)], HashMap::new());
            assert!(
                matches!(ready, Admission::Ready { .. }),
                "{target}: admitted"
            );
            let window = readers.windows.get(&0).copied();
            readers.refilled(id, (refill.0, refill.1), Some(10));
            if target == 8 {
                assert_eq!(
                    readers.required.frames(),
                    HashSet::from([(0, target)]),
                    "R75 D14: only unavailable optional continuation is shortened"
                );
            }
            assert!(
                readers.required.contains(&0, target),
                "{target}: still required"
            );
            assert!(
                readers.reserved.contains(&0, target),
                "{target}: still reserved"
            );
            assert!(
                readers.slots[0].plan.required.contains(&target),
                "{target}: still in the reader's plan"
            );
            assert_eq!(readers.windows.get(&0).copied(), window, "{target}");
            assert!(
                readers.slots[0].retained.iter().all(|at| *at >= 10),
                "{target}: only what the decoder keeps"
            );
            deliver_ok(&mut readers, id, 0, refill);
            let decoded = walk(&mut readers, id, 0);
            if target == 8 {
                assert_eq!(
                    decoded,
                    vec![target],
                    "no optional re-decode; explicit target progresses"
                );
            }
            assert!(decoded.contains(&target), "{target}: decoded {decoded:?}");
            let resolved = readers.resolve(&[(0, target)]).expect("resolved");
            assert_eq!(
                resolved[0].as_ref().ok().map(|f| f.value),
                Some(frame(0, target)),
                "{target}: delivered"
            );
            assert!(readers.reserved.is_empty(), "{target}: no reservation left");
            let ring: usize = (readers.rings.values().flat_map(BTreeMap::values))
                .map(Fr::bytes)
                .sum();
            assert_eq!(readers.live().0, ring, "{target}: only the ring charged");
        }
    }

    /// Source 0's reader A refilled [4, 19] (C = 100f, d = 3f): its decode
    /// of 19 in flight keeps 4–18, reserved at max(f, d) = 3f. Returns A's
    /// id.
    fn refilled_4_to_19(readers: &mut Model) -> u64 {
        paused_step(readers, 20, 0, 0);
        let ready = post_paused(readers, &[(0, 19, 0)], HashMap::from([(0, 3 * F)]));
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let a = readers.slots[0].id;
        loop {
            if let Next::Decode { at, from, .. } = step_reader(readers, a) {
                assert_eq!((at, from), (19, Some(4)), "the refill");
                break;
            }
        }
        assert_eq!(readers.slots[0].retained, (4..19).collect());
        let charged = |at: i64| readers.reserved.get(&0, at).copied();
        assert!((4..19).all(|at| charged(at) == Some(3 * F)), "max(f, d)");
        a
    }

    /// Amendment R62 [S2c] (the `unkept` residual, item 1): two readers of
    /// source 0 keep the same times decoded. Reader A refilled [4, 19] and
    /// keeps 4–18 at max(f, d) = 3f; reader B (a copy of A's slot, set up
    /// directly) keeps 10–12. Amendment R64 item 3: outside a held window
    /// (a playback post holds none), where a dropped time's charge is f.
    /// A's decoder drops its frames (it closes): only the times no other
    /// reader keeps shrink to f; 10–12 keep B's 3f until B drops them too.
    /// K-1 stays exact: live falls by exactly what the reservations shed.
    #[test]
    fn a_time_two_readers_keep_shrinks_only_when_the_last_drops_it() {
        let mut readers = Model::new(20).with_budget(100 * F);
        let a = refilled_4_to_19(&mut readers);
        let mut b = readers.slots[0].clone();
        (b.id, b.state) = (
            readers.next_id,
            ReaderState::Idle {
                since: Duration::ZERO,
            },
        );
        readers.next_id += 1;
        b.retained = BTreeSet::from([10, 11, 12]);
        readers.slots.push(b.clone());
        // No window held: a kept time's charge is f.
        readers.hold(HashMap::new(), HashMap::from([(0, 3 * F)]));
        assert!((4..19).all(|at| readers.frame_bytes(&0, at) == F), "f");
        let charged = |readers: &Model, at: i64| readers.reserved.get(&0, at).copied();
        let reserved = |readers: &Model| readers.reserved.values().sum::<usize>();
        let (live, held) = (readers.live().0, reserved(&readers));
        readers.closed(a);
        for at in 4..19 {
            let expected = if (10..=12).contains(&at) { 3 * F } else { F };
            assert_eq!(
                charged(&readers, at),
                Some(expected),
                "{at}: B still keeps it"
            );
        }
        assert_eq!(
            live - readers.live().0,
            held - reserved(&readers),
            "K-1 exact"
        );
        let (live, held) = (readers.live().0, reserved(&readers));
        readers.closed(b.id);
        assert!(
            (4..19).all(|at| charged(&readers, at) == Some(F)),
            "the last went"
        );
        assert_eq!(
            live - readers.live().0,
            held - reserved(&readers),
            "K-1 exact"
        );
        assert_eq!(
            held - reserved(&readers),
            3 * 2 * F,
            "B's three shed 2f each"
        );
    }

    /// Amendment R63 [S2c] (F5, the one charge rule): inside the held
    /// window below its t a dropped time's charge is max(f, d), not f.
    /// Reader A refilled [4, 19] and keeps 4–18 at 3f; its decoder drops
    /// them (it closes) while the window is held: every reservation stays
    /// 3f, nothing is released, and the set H stays what K-3 decided.
    #[test]
    fn a_dropped_time_inside_the_held_window_keeps_its_charge() {
        let mut readers = Model::new(20).with_budget(100 * F);
        let a = refilled_4_to_19(&mut readers);
        let (live, required) = (readers.live().0, readers.required_bytes);
        readers.closed(a);
        assert!(readers.slots[0].retained.is_empty(), "A keeps nothing");
        let charged = |at: i64| readers.reserved.get(&0, at).copied();
        assert!(
            (4..19).all(|at| charged(at) == Some(3 * F)),
            "the window's charge, max(f, d)"
        );
        assert_eq!(readers.live().0, live, "nothing released");
        assert_eq!(readers.required_bytes, required, "H as decided");
    }

    /// Amendment R64 [S2c] (F9, K-1): a retiring reader exits with kept
    /// frames. Reader A refilled [4, 19] and keeps 4–18 at max(f, d) = 3f;
    /// the window is no longer held (their charge is f), and A retires. Its
    /// exit drops its decoder: every reservation shrinks to f, and live
    /// falls by exactly what they shed (before the fix they stayed 3f).
    #[test]
    fn an_exiting_reader_returns_its_kept_frames_charges() {
        let mut readers = Model::new(20).with_budget(100 * F);
        let a = refilled_4_to_19(&mut readers);
        readers.hold(HashMap::new(), HashMap::from([(0, 3 * F)]));
        readers.slot(a).expect("A").state = ReaderState::Retiring;
        let live = readers.live().0;
        let next = step_reader(&mut readers, a);
        assert_eq!(next, Next::Retire, "A exits");
        assert!(readers.slot(a).is_none(), "gone");
        let charged = |at: i64| readers.reserved.get(&0, at).copied();
        assert!((4..19).all(|at| charged(at) == Some(F)), "every one f");
        assert_eq!(live - readers.live().0, 15 * 2 * F, "K-1 exact");
    }

    /// Amendment R66 [S2c] (K-1): a reader retired while its refill was in
    /// flight, whose decode then fails, keeps nothing. The read loop checks
    /// its stop flag outside the lock, so a retirement can land between
    /// that check and the result's delivery; the loop has already dropped
    /// the decoder's kept frames (item 7's rule). Reader A refills [4, 19],
    /// keeping 4–18 at 3f; the window is no longer held (their charge is
    /// f); A retires and its failure is delivered: its slot keeps nothing
    /// and every reservation shrinks to f (before the fix the slot kept
    /// 4–18 at 3f until A exited).
    #[test]
    fn a_retiring_readers_failed_refill_keeps_nothing() {
        let mut readers = Model::new(20).with_budget(100 * F);
        let a = refilled_4_to_19(&mut readers);
        let ReaderState::Decoding { version, .. } = readers.slot(a).expect("A").state else {
            panic!("A refills");
        };
        readers.hold(HashMap::new(), HashMap::from([(0, 3 * F)]));
        readers.slot(a).expect("A").state = ReaderState::Retiring;
        let live = readers.live().0;
        let error = MediaError::Backend("the decode fails".to_owned());
        let _ = readers.deliver(a, 19, version, Err(error), Duration::ZERO);
        assert!(
            readers.slot(a).expect("A").retained.is_empty(),
            "nothing kept"
        );
        let charged = |at: i64| readers.reserved.get(&0, at).copied();
        assert!((4..19).all(|at| charged(at) == Some(F)), "every one f");
        assert_eq!(live - readers.live().0, 15 * 2 * F, "K-1 exact");
    }

    /// Amendment R64 [S2c] (K-1): a refill a newer post superseded keeps
    /// only from where its decode produced the window (its key frame).
    /// Reader A's refill of [4, 19] is in flight, keeping 4–18 at 3f.
    /// Playback then requires 4–19 (no window held: a dropped time's
    /// charge is f); the region goes to A, its keeper. The refill comes
    /// back stale, having kept from 8: 4–7 are not kept, so their
    /// reservations shrink to f; 8–18 stay 3f (before the fix 4–7 stayed
    /// 3f, kept by nobody).
    #[test]
    fn a_superseded_refill_returns_what_it_does_not_keep() {
        let mut readers = Model::new(20).with_budget(100 * F);
        let a = refilled_4_to_19(&mut readers);
        let ReaderState::Decoding { version, .. } = readers.slot(a).expect("A").state else {
            panic!("A refills");
        };
        let all: Vec<i64> = (4..=19).collect();
        post_playback(&mut readers, &[(&all, &[])], 3 * F);
        assert_eq!(readers.slot(a).expect("A").plan.required.len(), 16, "A's");
        let charged = |readers: &Model, at: i64| readers.reserved.get(&0, at).copied();
        assert!(
            (4..19).all(|at| charged(&readers, at) == Some(3 * F)),
            "kept"
        );
        let live = readers.live().0;
        readers.refilled(a, (19, version), Some(8));
        assert_eq!(readers.slot(a).expect("A").retained, (8..19).collect());
        for at in 4..19 {
            let expected = if at < 8 { F } else { 3 * F };
            assert_eq!(charged(&readers, at), Some(expected), "{at}");
        }
        assert_eq!(live - readers.live().0, 4 * 2 * F, "K-1 exact");
    }

    /// Amendment R64 [S2c] (K-1, the one charge rule at a post): a paused
    /// step to 19 holds the window [4, 19] and reserves 4–18 at their
    /// charge there, max(f, d) = 3f; no reader has decoded any. Playback
    /// then requires 10 and holds no window: 10's charge is f, and nobody
    /// keeps it decoded, so its reservation falls to f (F1 raises one
    /// below its charge; this lowers one above it).
    #[test]
    fn a_post_returns_a_reservation_above_its_charge() {
        let mut readers = Model::new(20).with_budget(100 * F);
        paused_step(&mut readers, 20, 0, 0);
        let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::from([(0, 3 * F)]));
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        assert_eq!(readers.reserved.get(&0, 10), Some(&(3 * F)), "max(f, d)");
        assert!(readers.slots.iter().all(|slot| slot.retained.is_empty()));
        let live = readers.live().0;
        let reserved: usize = readers.reserved.values().sum();
        post_playback(&mut readers, &[(&[10], &[11])], 3 * F);
        assert_eq!(readers.reserved.get(&0, 10), Some(&F), "f, its charge");
        let now: usize = readers.reserved.values().sum();
        assert_eq!(live - readers.live().0, reserved - now, "K-1 exact");
    }

    /// Amendment R63 [S2c] (F2): a refill keeps none of the window times
    /// the ring already holds. Source 0's ring holds 10 (converted earlier,
    /// charged f) when a step back from 20 to 19 refills [4, 19] (C = 100f,
    /// d = 3f). Its reader keeps 4–18 but 10, which stays the ring's and is
    /// reserved by nobody; the times kept are reserved at max(f, d), and
    /// K-1 is exact: live is the ring, the reservations and the flight.
    #[test]
    fn a_refill_keeps_none_of_the_rings_times() {
        let mut readers = Model::new(20).with_budget(100 * F);
        assert_eq!(paused_step(&mut readers, 20, 0, 0), [20]);
        let ten = Fr {
            value: frame(0, 10),
            bytes: F,
            pinned: false,
        };
        assert!(readers.reserve(F, usize::MAX));
        readers.rings.entry(0).or_default().insert(10, ten);
        let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::from([(0, 3 * F)]));
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let a = readers.slots[0].id;
        loop {
            if let Next::Decode { at, from, .. } = step_reader(&mut readers, a) {
                assert_eq!((at, from), (19, Some(4)), "the refill");
                break;
            }
        }
        let kept: BTreeSet<i64> = (4..19).filter(|at| *at != 10).collect();
        assert_eq!(
            readers.slots[0].retained, kept,
            "the window less the ring's 10"
        );
        assert_eq!(readers.retaining(a), kept, "what its decoder keeps");
        assert!(readers.rings[&0].contains_key(&10), "10 stays the ring's");
        assert_eq!(readers.reserved.get(&0, 10), None, "nobody reserves 10");
        let charged = |at: &i64| readers.reserved.get(&0, *at).copied();
        assert!(
            kept.iter().all(|at| charged(at) == Some(3 * F)),
            "max(f, d)"
        );
        let ring: usize = readers
            .rings
            .values()
            .flat_map(|ring| ring.values())
            .map(Fr::bytes)
            .sum();
        let reserved: usize = readers.reserved.values().sum();
        let flight: usize = (readers.slots.iter())
            .map(|slot| slot.flight + slot.discarding)
            .sum();
        assert_eq!(readers.live().0, ring + reserved + flight, "K-1 exact");
    }

    /// Amendment R63 [S2c] (F4, K-1): a refill's t waits for its window.
    /// C = 40f, d = 2f. Playback requires 19 and 22, each reserved at f
    /// beside G = 30f (its frame still rendering). A paused step back to 19
    /// refills [4, 19]: 19 stays reserved (its charge, f), but the window's
    /// times (2f each) do not fit beside G, so admission waits, and the
    /// reader waits too. Before the fix it dispatched 19's refill because
    /// 19 was reserved, and kept 4–18 decoded uncharged (seed 2686's
    /// shape). Once G is released the window is reserved and the refill
    /// goes.
    #[test]
    fn a_refill_waits_until_its_window_is_reserved() {
        let mut readers = Model::new(20).with_budget(40 * F);
        assert_eq!(paused_step(&mut readers, 20, 0, 0), [20]);
        post_playback(&mut readers, &[(&[19, 22], &[])], 2 * F);
        let ready = readers.admit(30 * F);
        assert!(matches!(ready, Admission::Ready { .. }), "19, 22 and G fit");
        let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::from([(0, 2 * F)]));
        assert!(
            !matches!(ready, Admission::Ready { .. }),
            "the window waits on G"
        );
        assert_eq!(readers.reserved.get(&0, 19), Some(&F), "19 carried");
        let a = readers.slots[0].id;
        for _ in 0..4 {
            let next = step_reader(&mut readers, a);
            assert!(
                !matches!(next, Next::Decode { .. }),
                "the refill waits for its window"
            );
        }
        readers.release(30 * F);
        let ready = readers.admit(0);
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let refill = loop {
            if let Next::Decode { at, from, .. } = step_reader(&mut readers, a) {
                break (at, from);
            }
        };
        assert_eq!(refill, (19, Some(4)), "the refill, its window reserved");
        assert!(
            (4..19).all(|at| readers.reserved.get(&0, at) == Some(&(2 * F))),
            "max(f, d)"
        );
    }

    /// Amendment R61 [S2c] (review A2a, K-3): C = 20f. Source 0's reader
    /// refilled [4, 19] and keeps 4–18 decoded. A step to 18 beside source
    /// 1's 0 and 6f of generated rasters continues the window (17 down to
    /// 4): 1 + 14 + 1 + 6 = 22f. The continuation is shortened nearest t
    /// first to what fits (17 down to 6): the set is admitted without K-3's
    /// assert; the cut kept frames (4, 5) are discarded with their charges,
    /// and nothing stays charged once the job is done but the ring's
    /// frames.
    #[test]
    fn a_continued_window_is_shortened_to_fit_k3() {
        let mut readers = Model::new(20).with_budget(20 * F);
        paused_step(&mut readers, 20, 0, 0);
        let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = readers.slots[0].id;
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                break (at, version, bytes);
            }
        };
        assert_eq!(refill.0, 19, "the refill's t");
        readers.refilled(id, (refill.0, refill.1), Some(4));
        deliver_ok(&mut readers, id, 0, refill);
        assert_eq!(readers.slots[0].retained, (4..19).collect());
        let sizes = HashMap::from([(0u8, F), (1, F)]);
        let (windows, refills) = readers.backward(&[(0, 18, 0), (1, 0, 0)], &sizes, 8 * F);
        assert!(refills.is_empty(), "18 is kept: no refill");
        assert_eq!(windows.get(&0), Some(&(4, 19)), "the window stays held");
        let demand = [(0u8, vec![18], Vec::new()), (1, vec![0], Vec::new())];
        let regions = plan_regions(&demand, readers.limit()).expect("readers");
        readers.hold(windows, HashMap::new());
        let posted = readers.post(regions.regions, (sizes, 6 * F), Duration::ZERO);
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        let continued: BTreeSet<i64> = (readers.required.iter())
            .filter(|(key, at, ())| **key == 0 && *at != 18)
            .map(|(_, at, ())| at)
            .collect();
        assert_eq!(continued, (6..18).collect(), "nearest t first");
        assert!(readers.required.contains(&1, 0), "source 1's 0");
        assert!(readers.required_bytes + 6 * F <= 20 * F, "H + G within C");
        let slot = &readers.slots[0];
        assert_eq!(slot.discard, Some((6, 18)), "the cut kept frames go");
        assert_eq!(slot.discarding, 2 * F, "with their charges");
        assert!(slot.retained.iter().all(|at| (6..=18).contains(at)));
        // Beside the 2f discarded and the held window's 19, it drains
        // (R59): the reader drops its discards with its next decode (its
        // hold shrinks to f once converted), and the set is admitted.
        if let Admission::Wait { evicted, .. } = readers.admit(6 * F) {
            readers.release(evicted.iter().map(Fr::bytes).sum());
            match step_reader(&mut readers, id) {
                Next::Decode {
                    at,
                    version,
                    bytes,
                    size,
                    discard,
                    ..
                } => {
                    assert_eq!((at, discard), (18, Some((6, 18))), "t′, then the cut");
                    readers.release(bytes - size);
                    deliver_ok(&mut readers, id, 0, (at, version, size));
                }
                next => assert!(
                    matches!(next, Next::Discard { keep: (6, 18), .. }),
                    "{next:?}"
                ),
            }
        }
        assert!(
            matches!(readers.admit(6 * F), Admission::Ready { .. }),
            "admitted"
        );
        let mut decoded = BTreeMap::new();
        drive(&mut readers, &mut decoded);
        readers.release(6 * F);
        let all: Vec<(u8, i64)> = (6..=18).map(|at| (0, at)).chain([(1, 0)]).collect();
        assert!(readers.resolve(&all).is_some(), "all resolved");
        assert!(readers.reserved.is_empty(), "no reservation left");
        let ring: usize = (readers.rings.values().flat_map(BTreeMap::values))
            .map(Fr::bytes)
            .sum();
        assert_eq!(readers.live().0, ring, "only the ring charged");
    }

    /// Amendment R62 [S2c]: one paused job of `steps` as the preview plans
    /// it (`backward_windows`, then `plan`'s K-3 fit, then the post and
    /// admission): each window source's max(f, d) in `kept` (f otherwise),
    /// G = `g`. `None`: K-3's fallback (the empty plan `fall_back` posts);
    /// otherwise the job's set and its admission.
    fn post_job(
        readers: &mut Model,
        steps: &[(u8, i64, i64)],
        kept: &HashMap<u8, usize>,
        g: usize,
    ) -> Option<(usize, Admission<Fr>)> {
        let sizes: HashMap<u8, usize> = steps.iter().map(|(key, ..)| (*key, F)).collect();
        let kept: HashMap<u8, usize> = (sizes.iter())
            .map(|(key, f)| (*key, kept.get(key).copied().unwrap_or(*f)))
            .collect();
        let mut per_source: Vec<(u8, Vec<i64>, Vec<i64>)> = (steps.iter())
            .map(|(key, t, _)| (*key, vec![*t], Vec::new()))
            .collect();
        // `demand_plan`'s set: the distinct required frames at f, and G.
        let set = steps.len() * F + g;
        let held = (&sizes, &kept);
        let (windows, set) = readers.backward_job(steps, held, &mut per_source, (set, g));
        if !readers.fits(set) {
            let posted = readers.post(Vec::new(), (HashMap::new(), 0), Duration::ZERO);
            readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
            return None;
        }
        let regions = plan_regions(&per_source, readers.limit()).expect("readers");
        readers.hold(windows, kept);
        let posted = readers.post(regions.regions, (sizes, g), Duration::ZERO);
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        Some((set, readers.admit(g)))
    }

    /// Amendment R62 [S2c] (one charging rule, C < d + G): C = 12f, d = 3f.
    /// A step back from 20 to 19 refills [17, 19] (B = ⌊11f / 3f⌋ = 3),
    /// charged f + 2 × 3f. A hit inside that window is charged max(f, d)
    /// by the scheduler, so K-3 decides with the same: a hit at 18 beside
    /// G = 4f is admitted with H + G equal to the set K-3 fitted, and beside
    /// G = 10f (3f + 10f > C) it falls back. Charging the hit f (11f) would
    /// post a set the admission's K-3 assert rejects.
    #[test]
    fn a_hit_in_a_held_window_is_charged_by_k3_as_admission_charges_it() {
        let kept = HashMap::from([(0u8, 3 * F)]);
        let window = || {
            let mut readers = Model::new(20).with_budget(12 * F);
            let first = post_job(&mut readers, &[(0, 20, 0)], &kept, 0);
            assert!(matches!(first, Some((_, Admission::Ready { .. }))), "20");
            drive(&mut readers, &mut BTreeMap::new());
            let refill = post_job(&mut readers, &[(0, 19, 0)], &kept, 0);
            let Some((set, Admission::Ready { .. })) = refill else {
                panic!("the refill fits");
            };
            assert_eq!(set, F + 2 * 3 * F, "t at f, 17 and 18 at max(f, d)");
            drive(&mut readers, &mut BTreeMap::new());
            assert_eq!(readers.ring_times(&0), [17, 18, 19], "the window");
            readers
        };
        let mut readers = window();
        let hit = post_job(&mut readers, &[(0, 18, 0)], &kept, 4 * F);
        let Some((set, admitted)) = hit else {
            panic!("18 beside G = 4f fits");
        };
        assert_eq!(set, 3 * F + 4 * F, "the hit at max(f, d)");
        assert_eq!(readers.required_bytes + 4 * F, set, "one rule");
        assert!(matches!(admitted, Admission::Ready { .. }), "admitted");
        let mut readers = window();
        let over = post_job(&mut readers, &[(0, 18, 0)], &kept, 10 * F);
        assert!(over.is_none(), "3f + 10f over C: K-3 falls back");
        assert!(readers.required.is_empty(), "the empty plan");
        assert!(readers.reserved.is_empty(), "nothing reserved");
    }

    /// Amendment R62 [S2c] (re-review R61 P1-1): C = 20f, d = f. Source 0's
    /// reader refilled [11, 19] (in-point 11) and keeps 11–18 decoded; a
    /// detached reader of source 1 holds 8f in flight. A step to 18 beside
    /// G = 6f (7f: detention passes, 7f + 8f ≤ C) continues the window
    /// with 17 down to 11. Fitted in C alone all seven join (14f + 8f > C:
    /// the required set waits on the detached reader); fitted in the room
    /// it leaves (12f) the continuation is cut to 17–13, so the set is
    /// admitted without that reader exiting.
    #[test]
    fn a_continued_window_fits_beside_a_detached_reader() {
        let mut readers = Model::new(20).with_budget(20 * F);
        paused_step(&mut readers, 20, 11, 0);
        let ready = post_paused(&mut readers, &[(0, 19, 11)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = readers.slots[0].id;
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                break (at, version, bytes);
            }
        };
        assert_eq!(refill.0, 19, "the refill's t");
        readers.refilled(id, (refill.0, refill.1), Some(11));
        deliver_ok(&mut readers, id, 0, refill);
        assert_eq!(readers.slots[0].retained, (11..19).collect());
        // The detached reader: source 1's, retired mid-decode with 8f.
        let mut stuck = readers.slots[0].clone();
        (stuck.id, stuck.key, stuck.state) = (readers.next_id, 1, ReaderState::Retiring);
        (stuck.retained, stuck.flight) = (BTreeSet::new(), 8 * F);
        readers.next_id += 1;
        readers.slots.push(stuck.clone());
        assert!(readers.adopt(8 * F), "its decode's bytes");
        let detached = [stuck.id];
        assert_eq!(readers.room(&detached), 12 * F, "C less its 8f");
        let sizes = HashMap::from([(0u8, F)]);
        let kept = sizes.clone();
        let mut per_source = vec![(0u8, vec![18], Vec::new())];
        let job = (F + 6 * F, 6 * F);
        let steps = [(0, 18, 11)];
        let (windows, set) = readers.backward_job(&steps, (&sizes, &kept), &mut per_source, job);
        assert_eq!(set, 7 * F, "18 is kept: no refill");
        let planned = plan_regions(&per_source, readers.limit()).expect("readers");
        assert!(!readers.detained(&detached, &planned, set), "7f + 8f fit");
        readers.hold(windows, kept);
        let posted =
            readers.post_planned(planned, (sizes, 6 * F), &detached, Duration::ZERO, |_| {
                false
            });
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        let continued: BTreeSet<i64> = (readers.required.iter())
            .filter(|(key, at, ())| **key == 0 && *at != 18)
            .map(|(_, at, ())| at)
            .collect();
        assert_eq!(continued, (13..18).collect(), "cut to the room");
        assert_eq!(readers.required_bytes + 6 * F, 12 * F, "H + G in the room");
        let mut admitted = false;
        for _ in 0..4 {
            match readers.admit(6 * F) {
                Admission::Ready { .. } => {
                    admitted = true;
                    break;
                }
                Admission::Wait { evicted, .. } => {
                    readers.release(evicted.iter().map(Fr::bytes).sum());
                    if let Next::Decode {
                        at,
                        version,
                        bytes,
                        size,
                        ..
                    } = step_reader(&mut readers, id)
                    {
                        readers.release(bytes - size);
                        deliver_ok(&mut readers, id, 0, (at, version, size));
                    }
                }
            }
        }
        assert!(admitted, "admitted beside the detached reader");
        assert!(
            readers.slots.iter().any(|slot| slot.id == stuck.id),
            "the detached reader has not exited"
        );
    }

    /// Amendment R62 [S2c] (re-review R61 P1-2): source 0's reader holds
    /// three discarded kept frames (3f, as R59's witness sets up) and,
    /// with no decode to start, is dispatched a discard-only job. Outside
    /// the lock it stalls and is detached. Its charges stay its own until
    /// it comes back: the room beside it is C less them, so a set that
    /// fits C but not beside them falls back (K-3) rather than waiting on
    /// it. Once it has released them and asks for its next step, they are
    /// gone from it.
    #[test]
    fn a_dispatched_discard_stays_charged_to_its_reader() {
        let mut readers = Model::new(20).with_budget(20 * F);
        paused_step(&mut readers, 40, 36, 0);
        let ready = post_paused(&mut readers, &[(0, 39, 36)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = readers.slots[0].id;
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                break (at, version, bytes);
            }
        };
        deliver_ok(&mut readers, id, 0, refill);
        assert_eq!(readers.slots[0].retained, BTreeSet::from([36, 37, 38]));
        let steps = [(0, 35, 0), (1, 0, 0)];
        let waited = post_paused(&mut readers, &steps, HashMap::from([(0, 2 * F)]));
        assert!(matches!(waited, Admission::Wait { .. }), "it drains");
        let Next::Discard { bytes, .. } = readers.next(id, Duration::ZERO, false) else {
            panic!("a discard-only job");
        };
        assert_eq!(bytes, 3 * F, "36-38, reserved at f");
        // It stalls outside the lock, detached.
        let detached = [id];
        assert_eq!(
            readers.room(&detached),
            20 * F - bytes,
            "its discard counts"
        );
        let planned = plan_regions(&[(1u8, vec![5], vec![])], readers.limit());
        let planned = planned.expect("a reader");
        let set = 20 * F - bytes + F;
        assert!(
            readers.detained(&detached, &planned, set),
            "K-3 falls back beside the stalled discard"
        );
        // It comes back: the bytes released, then its next step.
        readers.release(bytes);
        readers.next(id, Duration::ZERO, false);
        assert_eq!(readers.room(&detached), 20 * F, "nothing left with it");
    }

    /// H-6: a reader retired while its decode ran (the preview went) stays
    /// retiring when the result arrives, though its required frame is gone.
    /// Review A S1: that late frame comes back (it is not kept in the
    /// cleared rings), and its bytes are released with it.
    #[test]
    fn a_reader_retired_mid_decode_stays_retiring() {
        let mut world = World::new(20);
        world.apply(Event::Post(1));
        world.apply(Event::Admit);
        let id = world.live[0];
        assert_eq!(world.apply(Event::Step(0)), "step×idle→open");
        world.apply(Event::Poll(0));
        world.apply(Event::Step(0));
        let slot = world.readers.slots.iter().find(|slot| slot.id == id);
        let Some(ReaderState::Decoding { at, version }) = slot.map(|slot| slot.state) else {
            panic!("the reader decodes");
        };
        world.readers.retire_all();
        let cleared = world.readers.clear_rings();
        world.drop_frames(cleared);
        let (_, _, _, _, bytes) = world.flight.remove(0);
        let fr = Fr {
            value: frame(0, at),
            bytes,
            pinned: false,
        };
        let (back, _) = world.readers.deliver(id, at, version, Ok(fr), world.now);
        let back = back.expect("the late frame comes back");
        assert_eq!(back.value, frame(0, at));
        world.drop_frames(vec![back]);
        assert!(world.readers.rings.is_empty(), "the rings stay empty");
        let owners = world.granted + world.titles;
        assert_eq!(world.readers.live().0, owners, "its bytes were released");
        assert_eq!(world.readers.next(id, world.now, false), Next::Retire);
    }

    /// Review A F2 (H-3/H-5): at P = 2, reader A holds both permits; the
    /// plan widens to A (its required frame cached, lookahead admissible)
    /// and B (required, waiting for a permit). A closes at its decode
    /// boundary instead of decoding lookahead, and B is granted.
    #[test]
    fn a_needed_shrink_comes_before_more_lookahead() {
        let mut readers = Model::new(2).with_budget(1_000 * F);
        let mut book = PermitBook::new(2);
        let sizes = || HashMap::from([(0, F), (1, F)]);
        let post = |readers: &mut Model, demand: &[(u8, Vec<i64>, Vec<i64>)]| {
            let regions = plan_regions(demand, readers.limit())
                .expect("readers")
                .regions;
            let posted = readers.post(regions, (sizes(), 0), Duration::ZERO);
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            posted.spawn
        };
        post(&mut readers, &[(0, vec![0], vec![])]);
        let a = readers.slots[0].id;
        assert_eq!(
            readers.next(a, Duration::ZERO, false),
            Next::Open { want: 2 }
        );
        book.enqueue(a, 2);
        assert_eq!(book.poll(a), Poll::Granted(2));
        readers.granted(a, Some(2), Duration::ZERO);
        let Next::Decode {
            at, version, bytes, ..
        } = readers.next(a, Duration::ZERO, false)
        else {
            panic!("A decodes its required frame");
        };
        let fr = Fr {
            value: frame(0, at),
            bytes,
            pinned: false,
        };
        assert!(
            readers
                .deliver(a, at, version, Ok(fr), Duration::ZERO)
                .0
                .is_none()
        );
        let spawned = post(
            &mut readers,
            &[(0, vec![0], vec![1, 2, 3, 4, 5]), (1, vec![5], vec![])],
        );
        let [(b, 1)] = spawned[..] else {
            panic!("B starts: {spawned:?}");
        };
        assert_eq!(
            readers.next(b, Duration::ZERO, false),
            Next::Open { want: 1 }
        );
        book.enqueue(b, 1);
        assert_eq!(book.poll(b), Poll::Wait, "A holds the pool");
        assert!(readers.admissible(&0), "A's lookahead is admissible");
        assert_eq!(readers.next(a, Duration::ZERO, false), Next::Close);
        book.release(a);
        readers.closed(a);
        assert_eq!(
            book.poll(b),
            Poll::Granted(1),
            "B's required frame goes next"
        );
        readers.granted(b, Some(1), Duration::ZERO);
        assert!(matches!(
            readers.next(b, Duration::ZERO, false),
            Next::Decode { at: 5, .. }
        ));
        assert_eq!(
            readers.next(a, Duration::ZERO, false),
            Next::Open { want: 1 }
        );
    }

    /// Run every reader of `readers` until each waits: grants in full,
    /// decodes that succeed (recorded per reader), closes and exits.
    fn drive(readers: &mut Model, decoded: &mut BTreeMap<u64, Vec<i64>>) {
        for _ in 0..BUDGET {
            let mut moved = false;
            let ids: Vec<(u64, u8)> = (readers.slots.iter())
                .map(|slot| (slot.id, slot.key))
                .collect();
            for (id, key) in ids {
                match readers.next(id, Duration::ZERO, false) {
                    Next::Open { want } => readers.granted(id, Some(want), Duration::ZERO),
                    Next::Decode {
                        at, version, bytes, ..
                    } => {
                        decoded.entry(id).or_default().push(at);
                        let value = frame(key, at);
                        let fr = Fr {
                            value,
                            bytes,
                            pinned: false,
                        };
                        let (back, _) = readers.deliver(id, at, version, Ok(fr), Duration::ZERO);
                        readers.release(back.map_or(0, |back| back.bytes));
                    }
                    Next::Close => readers.closed(id),
                    Next::Discard { bytes, .. } => readers.release(bytes),
                    Next::Retire => readers.exited(id),
                    Next::Wait { .. } => continue,
                }
                moved = true;
            }
            if !moved {
                return;
            }
        }
        panic!("the readers did not settle within {BUDGET} steps");
    }

    /// Amendment R37 (review B F3): `typical_1080p`'s two same-source
    /// playheads 14 frames apart, each with a 10-frame window, played for
    /// 40 frames: two readers, each decoding forward only, one seek each
    /// (its open); a merged region would alternate between the playheads.
    #[test]
    fn two_playheads_fourteen_apart_read_forward_on_two_readers() {
        let shapes = |required: &[i64], lookahead: &[i64]| -> Vec<(Vec<i64>, Vec<i64>)> {
            let runs = regions(required, lookahead, false).0.into_iter();
            runs.map(|run| (run.required, run.lookahead)).collect()
        };
        // Continuation: required then lookahead, each the exact next frame.
        assert_eq!(shapes(&[0, 1], &[2, 3]), [(vec![0, 1], vec![2, 3])]);
        // A gap in the lookahead (a same-source cut) is a new region.
        let cut = shapes(&[0], &[1, 2, 3, 6, 7]);
        assert_eq!(cut, [(vec![0], vec![1, 2, 3]), (vec![], vec![6, 7])]);
        // A required time after lookahead is decoded first: a new region.
        let behind = shapes(&[5], &[3, 4]);
        assert_eq!(behind, [(vec![5], vec![]), (vec![], vec![3, 4])]);
        let mut readers = Model::new(20).with_budget(1_000 * F);
        let mut decoded = BTreeMap::new();
        for t in 0..40 {
            let lookahead = (t + 1..=t + 9).chain(t + 15..=t + 23).collect();
            let demand = [(0u8, vec![t, t + 14], lookahead)];
            let regions = plan_regions(&demand, readers.limit())
                .expect("readers")
                .regions;
            let posted = readers.post(regions, (HashMap::from([(0, F)]), 0), Duration::ZERO);
            let dropped: usize = posted.dropped.0.iter().map(|fr| fr.bytes).sum();
            readers.release(dropped);
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            drive(&mut readers, &mut decoded);
            let resolved = readers.resolve(&[(0, t), (0, t + 14)]);
            assert!(resolved.is_some(), "frame {t} resolved");
            assert_eq!(readers.slots.len(), 2, "frame {t}: one reader per playhead");
        }
        assert_eq!(decoded.len(), 2, "two readers decoded: {decoded:?}");
        for (id, times) in &decoded {
            let seeks = 1 + times.windows(2).filter(|w| w[1] != w[0] + 1).count();
            assert_eq!(seeks, 1, "reader {id} seeks once (its open): {times:?}");
        }
    }

    #[test]
    fn playback_fetches_the_next_shot_after_the_outgoing_tail_while_the_inset_continues() {
        let mut readers = Model::new(8).with_budget(18 * F);
        let mut decoded = BTreeMap::new();
        let main = |t| if t < 151 { 263 + t } else { 1047 + (t - 151) };
        for t in 144..=151 {
            let inset = 1800 + t;
            let ahead = (1..=7).flat_map(|i| [main(t + i), inset + i]).collect();
            let demand = [(0, vec![main(t), inset], ahead)];
            let plan = plan_regions(&demand, readers.limit()).unwrap();
            let posted = readers.post(plan.regions, (HashMap::from([(0, F)]), 0), Duration::ZERO);
            readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            drive(&mut readers, &mut decoded);
            assert!(readers.resolve(&[(0, main(t)), (0, inset)]).is_some());
            assert!(readers.resolve(&[(0, 1047)]).is_some(), "not ready at {t}");
        }
        let mut streams: Vec<_> = decoded.into_values().collect();
        streams.sort();
        assert_eq!(
            streams,
            [
                (407..=413).chain(1047..=1054).collect::<Vec<_>>(),
                (1944..=1958).collect(),
            ]
        );
    }

    #[test]
    fn playback_does_not_prefetch_a_backward_cut_on_the_continuing_reader() {
        for (ahead, end) in [
            ([11, 89, 12, 88, 13, 87, 14, 86], 14),
            ([11, 91, 12, 92, 13, 50, 14, 51], 14),
            ([11, 91, 12, 92, 13, 93, 14, 50], 14),
            ([11, 91, 12, 92, 51, 93, 50, 94], 12),
        ] {
            let (runs, _) = regions(&[10, 90], &ahead, true);
            assert_eq!(runs[0].lookahead, (11..=end).collect::<Vec<_>>());
        }
    }

    #[test]
    fn backward_inset_seek_waits_for_the_outgoing_frames() {
        let mut readers = Model::new(8).with_budget(12 * F);
        let demand = [(0, vec![10, 90], vec![11, 91, 12, 92, 13, 50, 14, 51])];
        let unpaired = plan_regions(&demand, readers.limit()).unwrap();
        assert_eq!(unpaired.regions[1].1.lookahead, [91, 92]);
        let post = |readers: &mut Model| {
            let plan = plan_playback(&demand, readers.limit(), &[0]).unwrap();
            let posted = readers.post(plan.regions, (HashMap::from([(0, F)]), 0), Duration::ZERO);
            readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            posted.spawn
        };
        let slots = post(&mut readers);
        let (main, inset) = (slots[0].0, slots[1].0);
        assert_eq!(walk(&mut readers, inset, 0), [90, 91, 92]);
        post(&mut readers);
        let evicted = readers.evict(F);
        assert_eq!(evicted[0].value, frame(0, 92));
        readers.release(F);
        assert_eq!(walk(&mut readers, inset, 0), [92]);
        post(&mut readers);
        assert_eq!(walk(&mut readers, inset, 0), [50, 51]);
        assert_eq!(walk(&mut readers, main, 0), [10, 11, 12, 13, 14]);
        assert_eq!(readers.merged_rewinds, 2);
    }

    #[test]
    fn an_evicted_outgoing_frame_defers_the_seek_until_the_next_plan() {
        let mut readers = Model::new(8).with_budget(8 * F);
        let demand = [(0, vec![10, 90], vec![11, 91, 50, 92])];
        let plan = plan_regions(&demand, readers.limit()).unwrap();
        let posted = readers.post(plan.regions, (HashMap::from([(0, F)]), 0), Duration::ZERO);
        let id = posted.spawn[0].0;
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert!(matches!(step_reader(&mut readers, id), Next::Open { .. }));
        for expected in [10, 11] {
            let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            else {
                panic!("expected frame {expected}");
            };
            assert_eq!(at, expected);
            deliver_ok(&mut readers, id, 0, (at, version, bytes));
        }
        let Admission::Wait { evicted, .. } = readers.admit(6 * F) else {
            panic!("the outgoing tail must make room");
        };
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].value, frame(0, 11));
        readers.release(F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert!(walk(&mut readers, id, 0).is_empty());

        let next = plan_regions(&demand, readers.limit()).unwrap();
        readers.post(next.regions, (HashMap::from([(0, F)]), 0), Duration::ZERO);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, id, 0), [11, 50]);
    }

    /// R38 (review B F3, the reader limit): at P = 2, A requires 0 and 14
    /// (lookahead 1, 2, 15, 16) and B requires 7: three required regions,
    /// two readers. The last resort merges A's two regions, keeps only the
    /// lookahead past 14 and counts one merge; every reader decodes forward
    /// only (the old fallback kept 1 and 2 and read A 0 → 14 → 1).
    #[test]
    fn over_the_reader_limit_a_merged_region_still_reads_forward() {
        let mut readers = Model::new(2).with_budget(1_000 * F);
        assert_eq!(readers.limit(), 2);
        let demand = [(0u8, vec![0, 14], vec![1, 2, 15, 16]), (1, vec![7], vec![])];
        let planned = plan_regions(&demand, readers.limit()).expect("two readers");
        let (regions, merged) = (planned.regions, planned.merged);
        let shapes: Vec<(u8, Vec<i64>, Vec<i64>)> = (regions.iter())
            .map(|(key, run)| (*key, run.required.clone(), run.lookahead.clone()))
            .collect();
        assert_eq!(
            shapes,
            [(0, vec![0, 14], vec![15, 16]), (1, vec![7], vec![])],
            "A's regions merged forward only"
        );
        assert_eq!(merged, 1, "the last resort is counted");
        let sizes = HashMap::from([(0, F), (1, F)]);
        readers.post(regions, (sizes, 0), Duration::ZERO);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let mut decoded = BTreeMap::new();
        drive(&mut readers, &mut decoded);
        assert!(readers.resolve(&[(0, 0), (0, 14), (1, 7)]).is_some());
        assert_eq!(decoded.len(), 2, "two readers: {decoded:?}");
        for (id, times) in &decoded {
            assert!(
                times.windows(2).all(|w| w[1] > w[0]),
                "reader {id} decodes forward only: {times:?}"
            );
        }
        // Without the pressure nothing merges and nothing is counted.
        let merged = plan_regions(&demand, 3).expect("three readers").merged;
        assert_eq!(merged, 0, "no merge within the limit");
    }

    /// One job's demand: per source, its required and lookahead times.
    type Demand = Vec<(u8, Vec<i64>, Vec<i64>)>;

    /// What [`drive_jobs`] saw, per job: rewinds within the job (any
    /// reader), rewinds across jobs (a job's first decode at or before the
    /// reader's previous one) by merged readers and by the rest, and the
    /// merged regions; with the merges and H-1 folds counted.
    #[derive(Debug, Default)]
    struct Rewinds {
        within: Vec<usize>,
        merged: Vec<usize>,
        unmerged: Vec<usize>,
        groups: Vec<usize>,
        merges: u64,
        folds: u64,
    }

    /// Post `jobs` demands in turn on `readers` (f = F each, admitted in
    /// full) and run each to completion. A rewind is a decode at or before
    /// the reader's previous decode.
    fn drive_jobs(readers: &mut Model, jobs: &[Demand]) -> Rewinds {
        let mut seen = Rewinds::default();
        let mut decoded: BTreeMap<u64, Vec<i64>> = BTreeMap::new();
        for demand in jobs {
            let planned = plan_regions(demand, readers.limit()).expect("readers");
            let regions = planned.regions;
            (seen.merges, seen.folds) = (seen.merges + planned.merged, seen.folds + planned.folded);
            let groups = regions.iter().filter(|(_, run)| run.merged).count();
            let sizes = demand.iter().map(|(key, ..)| (*key, F)).collect();
            let posted = readers.post(regions, (sizes, 0), Duration::ZERO);
            readers.release(posted.dropped.0.iter().map(|fr| fr.bytes).sum());
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            let before: BTreeMap<u64, usize> =
                decoded.iter().map(|(id, t)| (*id, t.len())).collect();
            drive(readers, &mut decoded);
            let required: Vec<(u8, i64)> = (demand.iter())
                .flat_map(|(key, required, _)| required.iter().map(|t| (*key, *t)))
                .collect();
            assert!(readers.resolve(&required).is_some(), "every job resolves");
            let (mut within, mut by_merged, mut by_rest) = (0, 0, 0);
            for (id, times) in &decoded {
                let start = before.get(id).copied().unwrap_or(0);
                let job = &times[start..];
                within += job.windows(2).filter(|w| w[1] <= w[0]).count();
                let previous = start.checked_sub(1).map(|index| times[index]);
                let across = job
                    .first()
                    .zip(previous)
                    .is_some_and(|(at, last)| at <= &last);
                let slot = readers.slots.iter().find(|slot| slot.id == *id);
                if slot.is_some_and(|slot| slot.plan.merged) {
                    by_merged += usize::from(across);
                } else {
                    by_rest += usize::from(across);
                }
            }
            seen.within.push(within);
            seen.merged.push(by_merged);
            seen.unmerged.push(by_rest);
            seen.groups.push(groups);
        }
        seen
    }

    /// Amendment R41's bound on what [`drive_jobs`] saw: within a job every
    /// reader decodes forward only; across jobs a merged reader rewinds at
    /// most once per job (and does: its playheads advance), no other reader
    /// rewinds, and `counted` is every rewind.
    fn bounded(seen: &Rewinds, counted: u64) {
        let within = seen.within.iter().sum::<usize>();
        assert_eq!(
            within, 0,
            "within a job every reader decodes forward: {seen:?}"
        );
        for (job, (rewinds, groups)) in seen.merged.iter().zip(&seen.groups).enumerate() {
            assert!(
                rewinds <= groups,
                "job {job}: ≤ 1 rewind per merged group: {seen:?}"
            );
        }
        let others = seen.unmerged.iter().sum::<usize>();
        assert_eq!(others, 0, "only merged readers rewind: {seen:?}");
        let rewinds: usize = seen.merged.iter().sum();
        assert!(
            rewinds > 0,
            "advancing playheads on one reader rewind: {seen:?}"
        );
        let counted = usize::try_from(counted).expect("count");
        assert_eq!(counted, rewinds, "every rewind is counted");
    }

    /// Amendment R41 (re-review BF3-2): the reviewer's two advancing
    /// playheads over 24 jobs. A requires t and t + 14 (lookahead t + 1,
    /// t + 2, t + 15, t + 16) and B requires t + 7. At P = 2 A's regions
    /// merge every job: within a job every reader decodes forward only;
    /// across jobs A's reader rewinds at most once per job, every rewind is
    /// counted, and no other reader rewinds. At P = 3 the readers suffice:
    /// nothing merges and no reader ever rewinds.
    #[test]
    fn a_merged_reader_rewinds_at_most_once_per_job() {
        let jobs: Vec<_> = (0..24)
            .map(|t| {
                let lookahead = vec![t + 1, t + 2, t + 15, t + 16];
                vec![(0u8, vec![t, t + 14], lookahead), (1, vec![t + 7], vec![])]
            })
            .collect();
        let mut readers = Model::new(2).with_budget(1_000 * F);
        let seen = drive_jobs(&mut readers, &jobs);
        assert_eq!(
            (seen.merges, seen.folds),
            (24, 0),
            "A merges every job: {seen:?}"
        );
        bounded(&seen, readers.merged_rewinds);
        let mut readers = Model::new(3).with_budget(1_000 * F);
        let seen = drive_jobs(&mut readers, &jobs);
        assert_eq!(seen.merges, 0, "within the limit nothing merges");
        let rewinds = (seen.within.iter())
            .chain(&seen.merged)
            .chain(&seen.unmerged)
            .sum::<usize>();
        assert_eq!(rewinds, 0, "readers suffice: no rewind: {seen:?}");
        assert_eq!(readers.merged_rewinds, 0);
    }

    /// Amendment R41 (re-review note 1): H-1's cap. Three playheads of one
    /// source 14 apart, each with 2 frames of lookahead, fold the third
    /// region into the second, which keeps only the lookahead past 28 (the
    /// old fold read 14 → 28 → 15) and counts one fold. Over 24 advancing
    /// jobs at P = 8 (no reader-limit merge) the fold keeps the same bound.
    #[test]
    fn the_h1_fold_reads_forward_within_a_job() {
        let (runs, folds) = regions(&[0, 14, 28], &[1, 2, 15, 16, 29, 30], false);
        let shapes: Vec<(Vec<i64>, Vec<i64>, bool)> = (runs.into_iter())
            .map(|run| (run.required, run.lookahead, run.merged))
            .collect();
        let expected = [
            (vec![0], vec![1, 2], false),
            (vec![14, 28], vec![29, 30], true),
        ];
        assert_eq!(
            shapes, expected,
            "the fold keeps only the lookahead past 28"
        );
        assert_eq!(folds, 1, "the fold is counted");
        let jobs: Vec<Demand> = (0..24)
            .map(|t| {
                let lookahead = vec![t + 1, t + 2, t + 15, t + 16, t + 29, t + 30];
                vec![(0u8, vec![t, t + 14, t + 28], lookahead)]
            })
            .collect();
        let mut readers = Model::new(8).with_budget(1_000 * F);
        let seen = drive_jobs(&mut readers, &jobs);
        let counted = (seen.merges, seen.folds);
        assert_eq!(
            counted,
            (0, 24),
            "each job's fold is counted, no merge: {seen:?}"
        );
        bounded(&seen, readers.merged_rewinds);
    }

    /// Source 0's reader refilled [36, 39] (C = 20f): 39 is converted and
    /// it keeps 36–38 decoded. Returns its id.
    fn keeping_36_to_38(readers: &mut Model) -> u64 {
        paused_step(readers, 40, 36, 0);
        let ready = post_paused(readers, &[(0, 39, 36)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = (readers.slots.iter().find(|slot| slot.key == 0)).map(|slot| slot.id);
        let id = id.expect("source 0's reader");
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(readers, id)
            {
                break (at, version, bytes);
            }
        };
        assert_eq!(refill.0, 39, "the refill's t");
        deliver_ok(readers, id, 0, refill);
        assert_eq!(
            readers.slot(id).expect("it").retained,
            BTreeSet::from([36, 37, 38])
        );
        id
    }

    /// Playback of source 0's `regions` (required, lookahead), G = 0, as
    /// the preview posts it (no window held; `kept`, max(f, d)).
    fn post_playback(
        readers: &mut Model,
        regions: &[(&[i64], &[i64])],
        kept: usize,
    ) -> Posted<u8, Fr> {
        let regions = (regions.iter())
            .map(|(required, lookahead)| {
                let region = Region {
                    required: required.to_vec(),
                    lookahead: lookahead.to_vec(),
                    merged: false,
                };
                (0u8, region)
            })
            .collect();
        readers.hold(HashMap::new(), HashMap::from([(0u8, kept)]));
        let posted = readers.post(regions, (HashMap::from([(0u8, F)]), 0), Duration::ZERO);
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        posted
    }

    #[test]
    fn playback_continues_past_cached_frames_while_the_other_reader_prerolls() {
        for in_flight in [false, true] {
            let mut readers = Model::new(8).with_budget(20 * F);
            let posted = post_playback(&mut readers, &[(&[0], &[1, 2]), (&[3], &[])], F);
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            let (early, late) = (posted.spawn[0].0, posted.spawn[1].0);
            assert_eq!(walk(&mut readers, early, 0), [0, 1, 2]);
            assert!(matches!(step_reader(&mut readers, late), Next::Open { .. }));
            let Next::Decode {
                at: 3,
                version,
                bytes,
                ..
            } = step_reader(&mut readers, late)
            else {
                panic!("the second playhead needs frame 3");
            };
            if !in_flight {
                deliver_ok(&mut readers, late, 0, (3, version, bytes));
            }
            post_playback(&mut readers, &[(&[1], &[2, 3, 4]), (&[], &[20])], F);
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            if in_flight {
                deliver_ok(&mut readers, late, 0, (3, version, bytes));
            }
            assert_eq!(walk(&mut readers, early, 0), [20], "in flight: {in_flight}");
            assert_eq!(walk(&mut readers, late, 0), [4]);
        }
    }

    #[test]
    fn playback_keeps_the_nearby_reader_when_the_clock_passes_its_decode() {
        let (mut readers, distant, nearby, decode) = open_two_playheads(499, 10);
        post_playback(&mut readers, &[(&[12], &[13, 14])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        deliver_ok(&mut readers, nearby, 0, decode);
        assert_eq!(walk(&mut readers, nearby, 0), [12, 13, 14]);
        assert!(walk(&mut readers, distant, 0).is_empty());
    }

    #[test]
    fn playback_prefers_a_ready_reader_to_one_still_decoding_the_previous_frame() {
        let (mut readers, ready, behind, decode) = open_two_playheads(11, 10);
        post_playback(&mut readers, &[(&[10], &[])], F);
        deliver_ok(&mut readers, behind, 0, decode);
        post_playback(&mut readers, &[(&[11], &[12])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let Next::Decode {
            at: 11,
            version,
            bytes,
            ..
        } = step_reader(&mut readers, behind)
        else {
            panic!("the second reader must start frame 11");
        };
        post_playback(&mut readers, &[(&[12], &[13, 14])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, ready, 0), [12, 13, 14]);
        deliver_ok(&mut readers, behind, 0, (11, version, bytes));
        assert!(walk(&mut readers, behind, 0).is_empty());
    }

    #[test]
    fn playback_reserves_the_only_live_reader_for_the_cut() {
        let (mut readers, detached) = detach(8, 20 * F, &[0, 1], &[0]);
        let first = plan_regions(&[(0, vec![100], vec![101])], readers.limit()).unwrap();
        assert!(!readers.detained(&detached, &first, F));
        let issued = readers.post_planned(
            first,
            (HashMap::from([(0, F)]), 0),
            &detached,
            Duration::ZERO,
            |_| false,
        );
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let id = issued.spawn[0].0;
        assert!(matches!(step_reader(&mut readers, id), Next::Open { .. }));
        let Next::Decode {
            at: 100,
            version,
            bytes,
            ..
        } = step_reader(&mut readers, id)
        else {
            panic!("the remaining reader must start frame 100");
        };
        let changed =
            plan_regions(&[(0, vec![50], vec![51, 52, 100, 101])], readers.limit()).unwrap();
        assert!(!readers.detained(&detached, &changed, F));
        readers.post_planned(
            changed,
            (HashMap::from([(0, F)]), 0),
            &detached,
            Duration::ZERO,
            |_| false,
        );
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        deliver_ok(&mut readers, id, 0, (100, version, bytes));
        assert_eq!(walk(&mut readers, id, 0), [50, 51, 52]);
    }

    #[test]
    fn playback_leaves_a_ready_reader_at_the_next_cut() {
        let (mut readers, ready, other, decode) = open_two_playheads(99, 210);
        deliver_ok(&mut readers, other, 0, decode);
        post_playback(&mut readers, &[(&[50], &[51]), (&[], &[100, 101])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, other, 0), [50, 51]);
        assert_eq!(walk(&mut readers, ready, 0), [100, 101]);
    }

    #[test]
    fn playback_finishes_a_backward_run_on_the_current_frame() {
        let (mut readers, idle, busy, decode) = open_two_playheads(100, 10);
        post_playback(&mut readers, &[(&[11], &[]), (&[], &[10])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        deliver_ok(&mut readers, busy, 0, decode);
        assert_eq!(walk(&mut readers, busy, 0), [11]);
        assert!(walk(&mut readers, idle, 0).is_empty());
    }

    #[test]
    fn playback_grows_a_partial_grant_after_the_other_reader_shrinks() {
        let mut readers = Model::new(20).with_budget(20 * F);
        let first = post_playback(&mut readers, &[(&[0], &[1])], F).spawn[0].0;
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, first, 0), [0, 1]);
        assert_eq!(readers.slot(first).unwrap().threads, 16);

        let split = post_playback(&mut readers, &[(&[0], &[1]), (&[], &[10, 11])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let second = split.spawn[0].0;
        assert_eq!(
            readers.next(second, Duration::ZERO, false),
            Next::Open { want: 10 }
        );
        readers.granted(second, Some(4), Duration::ZERO);
        assert_eq!(walk(&mut readers, second, 0), [10, 11]);
        assert_eq!(step_reader(&mut readers, first), Next::Close);
        assert_eq!(step_reader(&mut readers, second), Next::Close);
    }

    #[test]
    fn playback_keeps_a_warm_decoder_when_the_previous_cut_releases_threads() {
        let mut world = World::new(8);
        for (frame, ahead) in [(0, [1, 2]), (1, [2, 8]), (2, [8, 9]), (8, [9, 10])] {
            world.post(&[(0, vec![frame], ahead.to_vec())], 0);
            world.settle();
        }
        let reader = world
            .readers
            .slots
            .iter()
            .find(|s| s.cursor == Some(11))
            .unwrap()
            .id;
        assert_eq!(world.slot(reader).threads, 4);
        world.post(&[(0, vec![9], vec![10, 11])], 0);
        world.settle();
        assert_eq!(world.slot(reader).cursor, Some(12));

        world.post(&[(0, vec![50], vec![])], 0);
        world.settle();
        world.post(&[(0, vec![51], vec![])], 0);
        world.settle();
        assert_eq!(world.decodes.last(), Some(&(0, 8)));
    }

    fn open_two_playheads(start: i64, next: i64) -> (Model, u64, u64, (i64, u64, usize)) {
        let mut readers = Model::new(8).with_budget(20 * F);
        let posted = post_playback(&mut readers, &[(&[start], &[]), (&[], &[next])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let (idle, busy) = (posted.spawn[0].0, posted.spawn[1].0);
        assert_eq!(walk(&mut readers, idle, 0), [start]);
        assert!(matches!(step_reader(&mut readers, busy), Next::Open { .. }));
        let Next::Decode {
            at, version, bytes, ..
        } = step_reader(&mut readers, busy)
        else {
            panic!("the second reader must start decoding");
        };
        assert_eq!(at, next);
        (readers, idle, busy, (at, version, bytes))
    }

    #[test]
    fn playback_delivers_the_cut_while_a_different_region_prerolls() {
        for (previous, started, remaining) in [
            (199, 100, [101, 102]),
            (199, 101, [100, 102]),
            (99, 102, [100, 101]),
        ] {
            let (mut readers, idle, busy, decode) = open_two_playheads(previous, started);
            post_playback(
                &mut readers,
                &[(&[50], &[51, 52]), (&[], &[100, 101, 102])],
                F,
            );
            assert!(matches!(readers.admit(0), Admission::Ready { .. }));
            assert_eq!(walk(&mut readers, idle, 0), [50, 51, 52], "at {started}");
            deliver_ok(&mut readers, busy, 0, decode);
            assert_eq!(walk(&mut readers, busy, 0), remaining);
        }
    }

    #[test]
    fn playback_keeps_the_next_decoder_when_the_first_region_is_cached() {
        let (mut readers, idle, busy, decode) = open_two_playheads(2, 12);
        deliver_ok(&mut readers, busy, 0, decode);
        post_playback(&mut readers, &[(&[12], &[13, 14]), (&[], &[20, 21])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, busy, 0), [13, 14]);
        post_playback(&mut readers, &[(&[12], &[13, 14]), (&[], &[20, 21])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, idle, 0), [20, 21]);
        assert!(walk(&mut readers, busy, 0).is_empty());
        post_playback(&mut readers, &[(&[13], &[14, 15]), (&[], &[21, 22])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, busy, 0), [15]);
        assert_eq!(walk(&mut readers, idle, 0), [22]);
    }

    #[test]
    fn playback_continues_at_the_frame_after_the_decode_in_progress() {
        let (mut readers, idle, busy, decode) = open_two_playheads(11, 10);
        post_playback(&mut readers, &[(&[10], &[])], F);
        post_playback(&mut readers, &[(&[11], &[]), (&[], &[8, 9, 10])], F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, idle, 0), [8, 9]);
        deliver_ok(&mut readers, busy, 0, decode);
        assert_eq!(walk(&mut readers, busy, 0), [11]);
    }

    #[test]
    fn playback_reissues_a_withdrawn_decode_on_the_ready_reader() {
        let (mut readers, idle, busy, (_, _, bytes)) = open_two_playheads(18, 20);
        post_playback(&mut readers, &[], F);
        let post_while_stop_is_set = |readers: &mut Model, next| {
            let planned = plan_regions(&[(0, vec![20], vec![next])], readers.limit()).unwrap();
            let posted = readers.post_planned(
                planned,
                (HashMap::from([(0, F)]), 0),
                &[],
                Duration::ZERO,
                |id| id == busy,
            );
            readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        };
        post_while_stop_is_set(&mut readers, 21);
        readers.stopped(busy, Duration::ZERO);
        readers.release(bytes);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, idle, 0), [20, 21]);
        assert!(walk(&mut readers, busy, 0).is_empty());

        post_while_stop_is_set(&mut readers, 22);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(walk(&mut readers, idle, 0), [22]);
        assert!(walk(&mut readers, busy, 0).is_empty());
    }

    /// Amendment R64 [S2c] (F8, keeper affinity; seed 16102's shape):
    /// source 0's reader keeps 36–38 decoded. Playback requires 25 and 37,
    /// two regions, 25's first. 37's region goes to the reader that keeps
    /// 37 (it converts it); 25's takes a new reader. Before the fix 25's
    /// region took the only free reader, and a new one decoded 37 again
    /// while the first kept it, its reservation consumed (K-1).
    #[test]
    fn a_region_goes_to_the_reader_that_keeps_its_times() {
        let mut readers = Model::new(20).with_budget(20 * F);
        let id = keeping_36_to_38(&mut readers);
        let posted = post_playback(&mut readers, &[(&[25], &[26, 27]), (&[37], &[38])], F);
        let keeper = readers.slot(id).expect("the keeper");
        assert_eq!(
            (keeper.plan.required.clone(), keeper.plan.lookahead.clone()),
            (vec![37], vec![38]),
            "37's region goes to its keeper"
        );
        assert_eq!(keeper.discard, None, "it keeps 37 and 38");
        assert_eq!(posted.spawn.len(), 1, "25's region takes a new reader");
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let next = step_reader(&mut readers, id);
        assert!(
            matches!(
                next,
                Next::Decode {
                    at: 37,
                    from: None,
                    ..
                }
            ),
            "{next:?}"
        );
        assert!(readers.slot(id).expect("it").converting, "a conversion");
        let new = posted.spawn[0].0;
        step_reader(&mut readers, new);
        let next = step_reader(&mut readers, new);
        assert!(matches!(next, Next::Decode { at: 25, .. }), "{next:?}");
        assert_eq!(readers.kept_handoffs, 0, "nothing decoded again");
    }

    /// Amendment R64 [S2c] (F8, B: the fallback): source 0's reader keeps
    /// 36–38 decoded. Playback requires 36 and 38, two regions; the keeper
    /// takes one (36's, the first of equals). Its kept times outside its
    /// new plan (37, 38) go out through a discard, 38's reservation riding
    /// it (K-1); 38 is then missing, admission reserves it for the new
    /// reader, which decodes it again: counted once.
    #[test]
    fn a_kept_time_its_keeper_cannot_take_is_discarded_and_counted() {
        let mut readers = Model::new(20).with_budget(20 * F);
        let id = keeping_36_to_38(&mut readers);
        let reserved = |readers: &Model, at: i64| readers.reserved.get(&0, at).copied();
        let charge = reserved(&readers, 38).expect("38 reserved");
        let posted = post_playback(&mut readers, &[(&[36], &[]), (&[38], &[])], F);
        let keeper = readers.slot(id).expect("the keeper");
        assert_eq!(keeper.plan.required, [36], "the keeper's own region");
        assert_eq!(keeper.retained, BTreeSet::from([36]));
        assert_eq!(keeper.discard, Some((36, 36)), "37 and 38 go out");
        assert_eq!(keeper.discarding, charge, "38's charge rides the discard");
        assert_eq!(reserved(&readers, 38), None, "38 is missing");
        assert_eq!(posted.spawn.len(), 1, "38's region takes a new reader");
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        assert_eq!(
            reserved(&readers, 38),
            Some(F),
            "reserved for the new reader"
        );
        let own = reserved(&readers, 36).expect("36 reserved");
        let next = step_reader(&mut readers, id);
        let Next::Decode {
            at, discard, bytes, ..
        } = next
        else {
            panic!("{next:?}");
        };
        assert_eq!(
            (at, discard),
            (36, Some((36, 36))),
            "36 converts, the discard rides"
        );
        assert_eq!(bytes, own + charge, "36's charge and 38's");
        let new = posted.spawn[0].0;
        step_reader(&mut readers, new);
        let next = step_reader(&mut readers, new);
        assert!(
            matches!(
                next,
                Next::Decode {
                    at: 38,
                    from: None,
                    ..
                }
            ),
            "{next:?}"
        );
        assert_eq!(readers.kept_handoffs, 1, "38 decoded again, counted");
    }

    /// Step reader `id` once as its thread would, granting in full;
    /// returns what it was told.
    fn step_reader(readers: &mut Model, id: u64) -> Next {
        let next = readers.next(id, Duration::ZERO, false);
        match next {
            Next::Open { want } => readers.granted(id, Some(want), Duration::ZERO),
            Next::Close => readers.closed(id),
            Next::Discard { bytes, .. } => readers.release(bytes),
            Next::Retire => readers.exited(id),
            Next::Decode { .. } | Next::Wait { .. } => {}
        }
        next
    }

    /// Deliver reader `id`'s decode of `at` as a frame.
    fn deliver_ok(readers: &mut Model, id: u64, key: u8, (at, version, bytes): (i64, u64, usize)) {
        let value = frame(key, at);
        let fr = Fr {
            value,
            bytes,
            pinned: false,
        };
        let (back, _) = readers.deliver(id, at, version, Ok(fr), Duration::ZERO);
        readers.release(back.map_or(0, |back| back.bytes));
    }

    /// Step `id` until it waits, delivering each decode as a frame; the
    /// times it decoded.
    fn walk(readers: &mut Model, id: u64, key: u8) -> Vec<i64> {
        let mut times = Vec::new();
        for _ in 0..BUDGET {
            match step_reader(readers, id) {
                Next::Decode {
                    at, version, bytes, ..
                } => {
                    times.push(at);
                    deliver_ok(readers, id, key, (at, version, bytes));
                }
                Next::Wait { .. } | Next::Retire => return times,
                Next::Open { .. } | Next::Close | Next::Discard { .. } => {}
            }
        }
        panic!("reader {id} did not settle within {BUDGET} steps");
    }

    /// Amendment R43 (re-review R41 BF3-2, Astra's counterexample): A's
    /// readers are at 4 and decoding 14 when a replan, posted mid-job,
    /// merges A to required 0 and 14 (lookahead 15, 16) beside B's 7 at
    /// P = 2. The merged reader rewinds 4 → 0 once. It does not pass 14,
    /// which the other reader's older decode holds: it waits. That decode
    /// fails (stale, dropped), 14 is admitted again, and the merged reader
    /// continues forward: 0, 14, 15, 16, one rewind counted. (Before R43 it
    /// read 0, 15, 16, then 14: a second rewind in one job.)
    #[test]
    fn a_mid_job_replan_with_a_failing_decode_rewinds_once() {
        let mut readers = Model::new(2).with_budget(1_000 * F);
        let first = plan_regions(&[(0u8, vec![4, 14], vec![])], readers.limit());
        let first = first.expect("two readers").regions;
        readers.post(first, (HashMap::from([(0, F)]), 0), Duration::ZERO);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let (near, far) = (readers.slots[0].id, readers.slots[1].id);
        assert_eq!(walk(&mut readers, near, 0), [4], "the near reader is at 4");
        assert!(matches!(step_reader(&mut readers, far), Next::Open { .. }));
        let Next::Decode {
            at: 14,
            version,
            bytes,
            ..
        } = step_reader(&mut readers, far)
        else {
            panic!("the far reader decodes 14");
        };
        // The replan arrives while 14 is in flight.
        let demand = [(0u8, vec![0, 14], vec![15, 16]), (1, vec![7], vec![])];
        let planned = plan_regions(&demand, readers.limit()).expect("two readers");
        assert_eq!(planned.merged, 1, "A's playheads merge");
        let sizes = HashMap::from([(0, F), (1, F)]);
        let posted = readers.post_planned(planned, (sizes, 0), &[], Duration::ZERO, |_| false);
        readers.release(posted.dropped.0.iter().map(|fr| fr.bytes).sum());
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let merged = readers.slots.iter().find(|slot| slot.id == near);
        let plan = merged
            .map(|slot| slot.plan.clone())
            .expect("the near reader");
        assert!(plan.merged, "the near reader takes the merged region");
        assert_eq!((plan.required, plan.lookahead), (vec![0, 14], vec![15, 16]));
        let mut decoded = walk(&mut readers, near, 0);
        assert_eq!(decoded, [0], "it rewinds to 0, then waits at 14");
        // The older decode of 14 fails: dropped, and owed again (H-3).
        let error = MediaError::Backend("decode 0@14: injected".into());
        let (_, dropped) = readers.deliver(far, 14, version, Err(error), Duration::ZERO);
        assert!(dropped.is_some(), "a stale failure is dropped");
        readers.release(bytes);
        assert!(readers.unreserved(), "14 is owed again");
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        decoded.extend(walk(&mut readers, near, 0));
        assert_eq!(decoded, [0, 14, 15, 16], "forward after its one rewind");
        assert_eq!(readers.merged_rewinds, 1, "one rewind, counted");
        // The far reader leaves; B's reader starts and the job resolves.
        assert_eq!(step_reader(&mut readers, far), Next::Retire);
        let spawned = readers.assign(Duration::ZERO).spawn;
        assert_eq!(spawned.len(), 1, "B's reader starts");
        assert_eq!(walk(&mut readers, spawned[0].0, 1), [7]);
        assert!(readers.resolve(&[(0, 0), (0, 14), (1, 7)]).is_some());
    }

    /// Amendment R43: lookahead evicted behind a reader within a job (the
    /// preview admits again for G owed, drains, and K-5 evicts the farthest)
    /// is not read again in that job: the reader continues past its
    /// position.
    #[test]
    fn evicted_lookahead_behind_a_reader_is_not_read_again_within_the_job() {
        let mut readers = Model::new(20).with_budget(10 * F);
        let demand = [(0u8, vec![0], vec![1, 2, 3])];
        let regions = plan_regions(&demand, readers.limit()).expect("a reader");
        let sizes = HashMap::from([(0, F)]);
        readers.post(regions.regions, (sizes, 0), Duration::ZERO);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let id = readers.slots[0].id;
        let mut decoded = Vec::new();
        while decoded.len() < 3 {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                decoded.push(at);
                deliver_ok(&mut readers, id, 0, (at, version, bytes));
            }
        }
        assert_eq!(decoded, [0, 1, 2]);
        // 8f of G owed again do not fit beside 3f: 1f of lookahead goes.
        let Admission::Wait { evicted, .. } = readers.admit(8 * F) else {
            panic!("admission drains");
        };
        let values: Vec<u32> = evicted.iter().map(|fr| fr.value).collect();
        assert_eq!(values, [frame(0, 2)], "the farthest lookahead is evicted");
        readers.release(evicted.iter().map(|fr| fr.bytes).sum());
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        decoded.extend(walk(&mut readers, id, 0));
        assert_eq!(decoded, [0, 1, 2, 3], "2 is behind it: not read again");
    }

    /// Amendment R43: a lookahead decode K-2 stops leaves its reader just
    /// before that time. Once admission is ready again the merged reader
    /// decodes it again, and that is no rewind.
    #[test]
    fn a_stopped_lookahead_decode_is_decoded_again_without_a_rewind() {
        let mut readers = Model::new(2).with_budget(10 * F);
        let demand = [(0u8, vec![0, 14], vec![15, 16]), (1, vec![7], vec![])];
        let planned = plan_regions(&demand, readers.limit()).expect("two readers");
        let sizes = HashMap::from([(0, F), (1, F)]);
        readers.post_planned(planned, (sizes, 0), &[], Duration::ZERO, |_| false);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        let merged = readers.slots.iter().find(|slot| slot.plan.merged);
        let id = merged.expect("A's merged reader").id;
        let mut decoded = Vec::new();
        loop {
            match step_reader(&mut readers, id) {
                Next::Decode { at: 15, .. } => {
                    decoded.push(15);
                    break;
                }
                Next::Decode {
                    at, version, bytes, ..
                } => {
                    decoded.push(at);
                    deliver_ok(&mut readers, id, 0, (at, version, bytes));
                }
                Next::Open { .. } => {}
                next => panic!("the merged reader walks to 15: {next:?}"),
            }
        }
        // 7f of G do not fit beside 4f live: its lookahead decode stops.
        let Admission::Wait { stop, .. } = readers.admit(7 * F) else {
            panic!("admission drains");
        };
        assert_eq!(stop, [id], "the lookahead decode stops");
        readers.stopped(id, Duration::ZERO);
        readers.release(F);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        decoded.extend(walk(&mut readers, id, 0));
        assert_eq!(decoded, [0, 14, 15, 15, 16], "15 is decoded again");
        assert_eq!(readers.merged_rewinds, 0, "and that is no rewind");
    }

    /// Amendment R43 (re-review R41 blocker 4): a reader is granted, then
    /// retires and exits (`forget`) before the preview applies the cancel
    /// it decided while the reader still waited: nothing stays. A cancel
    /// that precedes its reader's ticket still cancels it. Repeated, the
    /// book stays empty; cancels of live readers stop at the cap.
    #[test]
    fn a_cancel_after_its_reader_exited_leaves_nothing() {
        let mut book = PermitBook::new(4);
        book.join(1);
        book.enqueue(1, 2);
        assert_eq!(book.poll(1), Poll::Granted(2));
        book.forget(1);
        book.cancel(1);
        assert!(
            book.cancelled.is_empty(),
            "a tombstone of a departed reader"
        );
        book.join(2);
        book.cancel(2);
        book.enqueue(2, 1);
        assert_eq!(book.poll(2), Poll::Cancelled, "a cancel before the ticket");
        book.forget(2);
        for id in 3..1_000 {
            book.join(id);
            book.enqueue(id, 1);
            assert_eq!(book.poll(id), Poll::Granted(1));
            book.forget(id);
            book.cancel(id);
        }
        assert!(book.cancelled.is_empty() && book.live.is_empty());
        assert_eq!(book.in_use(), 0);
        let live = u64::try_from(CANCELLED_CAP).expect("cap") + 10;
        for id in 1_000..1_000 + live {
            book.join(id);
            book.cancel(id);
        }
        assert_eq!(book.cancelled.len(), CANCELLED_CAP, "capped");
        assert_eq!(
            book.cancelled.first(),
            Some(&1_010),
            "the lowest went first"
        );
    }

    /// Amendment R43: replans posted mid-job at random, between reader
    /// steps, decodes that succeed or fail (stale ones included), stops and
    /// admissions, at P = 2 (A's playheads merge every job) and P = 3.
    /// Every decode is checked in [`World::step`]: after its first decode
    /// in a plan version, a reader only moves past its position.
    #[test]
    fn mid_job_replans_rewind_at_most_once_per_job() {
        let (mut merged, mut stale_failures, mut rewinds, mut decodes) = (0, 0, 0, 0);
        for seed in 1..=300u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut below = |bound: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                usize::try_from(state % bound as u64).expect("index")
            };
            let mut world = World::new([2, 3][below(2)]);
            let mut t = 0;
            for _ in 0..64 {
                let posts = world.render.is_none() && (world.job.is_none() || below(5) == 0);
                if posts {
                    t += i64::try_from(below(3)).expect("small");
                    let lookahead = vec![t + 1, t + 2, t + 15, t + 16];
                    let demand = [(0u8, vec![t, t + 14], lookahead), (1, vec![t + 7], vec![])];
                    world.post(&demand, 0);
                    merged += (world.readers.slots.iter())
                        .filter(|slot| slot.plan.merged)
                        .count();
                } else {
                    let events: Vec<Event> = (world.events().into_iter())
                        .filter(|event| !matches!(event, Event::Post(_) | Event::Shutdown))
                        .collect();
                    let label = world.apply(events[below(events.len())]);
                    stale_failures += usize::from(label.starts_with("finish-err×stale-required"));
                }
                world.check();
            }
            world.check_live();
            rewinds += world.readers.merged_rewinds;
            decodes += world.decodes.len();
        }
        let seen = format!(
            "{decodes} decodes, {merged} merged regions, {stale_failures} stale required \
             failures, {rewinds} merged rewinds"
        );
        eprintln!("{seen}");
        assert!(decodes > 500 && merged > 100, "{seen}");
        assert!(stale_failures > 10 && rewinds > 10, "{seen}");
    }

    /// Amendment R47: at P = `pool` and C = `budget`, one reader per
    /// source in `sources` (each required at 0) opened and decoding, f in
    /// flight; then the sources in `gone` leave the document. Returns the
    /// retired readers (still alive: as if detached at the deadline).
    fn detach(pool: usize, budget: usize, sources: &[u8], gone: &[u8]) -> (Model, Vec<u64>) {
        let mut readers = Model::new(pool).with_budget(budget);
        let demand: Vec<(u8, Vec<i64>, Vec<i64>)> =
            sources.iter().map(|key| (*key, vec![0], vec![])).collect();
        let planned = plan_regions(&demand, readers.limit()).expect("one reader each");
        let sizes = sources.iter().map(|key| (*key, F)).collect();
        let posted = readers.post_planned(planned, (sizes, 0), &[], Duration::ZERO, |_| false);
        assert!(matches!(readers.admit(0), Admission::Ready { .. }));
        for (id, _) in &posted.spawn {
            assert!(matches!(step_reader(&mut readers, *id), Next::Open { .. }));
            assert!(matches!(
                step_reader(&mut readers, *id),
                Next::Decode { .. }
            ));
        }
        let (retired, _) = readers.forget(|key| !gone.contains(key));
        assert_eq!(retired.len(), gone.len(), "one reader per source gone");
        (readers, retired)
    }

    /// Amendment R47: a plan is detained by detached readers exactly when
    /// what they keep leaves it short: slots (R), H-1's readers of a
    /// source, the whole permit pool, or C beside their bytes in flight.
    /// Each case is short of one resource only, and a plan within all four
    /// (or with no detached reader) is not detained.
    #[test]
    fn detached_readers_detain_a_plan_by_what_they_keep() {
        let plan = |readers: &Model, demand: &[(u8, Vec<i64>, Vec<i64>)]| {
            plan_regions(demand, readers.limit()).expect("within R")
        };
        let at = |key: u8, times: &[i64]| vec![(key, times.to_vec(), Vec::new())];
        // Slots: at P = 9 (R = 8), eight detached readers of one permit each.
        let all: Vec<u8> = (0..8).collect();
        let (readers, detached) = detach(9, 100 * F, &all, &all);
        let threads: usize = readers.slots.iter().map(|slot| slot.threads).sum();
        assert_eq!(threads, 8, "a permit is free");
        let one = plan(&readers, &at(9, &[0]));
        assert!(readers.detained(&detached, &one, F), "no slot is free");
        assert!(!readers.detained(&[], &one, F), "nothing detached");
        let none = plan(&readers, &[]);
        assert!(!readers.detained(&detached, &none, 0), "no reader needed");
        // H-1: source 0's detached reader, and a plan of two regions of 0.
        let (readers, detached) = detach(4, 100 * F, &[0, 1], &[0]);
        let two = plan(&readers, &at(0, &[0, 1000]));
        assert_eq!(two.regions.len(), 2, "two regions of source 0");
        assert!(
            readers.detained(&detached, &two, 2 * F),
            "a third reader of 0"
        );
        let one = plan(&readers, &at(0, &[0]));
        assert!(!readers.detained(&detached, &one, F), "within H-1");
        // Permits: at P = 2 the detached reader holds the pool; R has room.
        let (readers, detached) = detach(2, 100 * F, &[0], &[0]);
        let one = plan(&readers, &at(1, &[0]));
        assert!(readers.detained(&detached, &one, F), "no permit is free");
        // Bytes: C = 3 f − 1 and a detached decode of f in flight.
        let (readers, detached) = detach(4, 3 * F - 1, &[0, 1], &[0]);
        let two = plan(&readers, &at(1, &[0, 1]));
        assert!(readers.fits(2 * F), "the set alone fits in C");
        assert!(readers.detained(&detached, &two, 2 * F), "not beside f");
        let one = plan(&readers, &at(1, &[0]));
        assert!(!readers.detained(&detached, &one, F), "f fits beside it");
        // Once a detached reader exits it detains nothing.
        let mut readers = readers;
        readers.exited(detached[0]);
        assert!(!readers.detained(&detached, &two, 2 * F), "it exited");
    }

    /// Amendment R61 [S2c] (review A2b): C = 20f. Source 0's reader keeps
    /// a refill's frames (4–18 of [4, 19]); a step to 10 discards 11–18,
    /// their 8f charged to it until its decoder drops them. Source 0 then
    /// leaves the document, and the reader, retired, stays alive (detached)
    /// with nothing in flight. A plan of 13 of source 1's frames fits C
    /// alone but not beside the 8f: it is detained (K-3's fallback), not
    /// posted to wait on that reader; 12 frames fit beside it.
    #[test]
    fn a_detached_reader_detains_a_plan_by_its_discards() {
        let mut readers = Model::new(20).with_budget(20 * F);
        paused_step(&mut readers, 20, 0, 0);
        let ready = post_paused(&mut readers, &[(0, 19, 0)], HashMap::new());
        assert!(matches!(ready, Admission::Ready { .. }), "the window fits");
        let id = readers.slots[0].id;
        let refill = loop {
            if let Next::Decode {
                at, version, bytes, ..
            } = step_reader(&mut readers, id)
            {
                break (at, version, bytes);
            }
        };
        readers.refilled(id, (refill.0, refill.1), Some(4));
        deliver_ok(&mut readers, id, 0, refill);
        post_paused(&mut readers, &[(0, 10, 0)], HashMap::new());
        let slot = &readers.slots[0];
        assert_eq!((slot.discarding, slot.flight), (8 * F, 0), "8f discarded");
        let (detached, posted) = readers.forget(|key| *key != 0);
        readers.release(posted.dropped.0.iter().map(Fr::bytes).sum());
        assert_eq!(detached, [id], "the reader is retired, still alive");
        let plan = |n: i64| {
            plan_regions(&[(1u8, (0..n).collect(), Vec::new())], readers.limit()).expect("R")
        };
        assert!(readers.fits(13 * F), "13f fits C alone");
        assert!(
            readers.detained(&detached, &plan(13), 13 * F),
            "not beside the 8f it holds"
        );
        assert!(
            !readers.detained(&detached, &plan(12), 12 * F),
            "12f fits beside it"
        );
    }

    /// H-5 at P = 20: one source decodes on 16 threads, two on 10 + 10
    /// after one reopen each, three on 6 + 6 + 6, four on 5 × 4, and a
    /// same-source jump on 10 + 10; each shape reached from the last.
    #[test]
    fn permits_split_the_pool_by_the_plan() {
        let mut world = World::new(20);
        let shapes: [(&[u8], &[usize]); 6] = [
            (&[0], &[16]),
            (&[0, 1], &[10, 10]),
            (&[0, 1, 2], &[6, 6, 6]),
            (&[0, 1, 2, 3], &[5, 5, 5, 5]),
            (&[0, 0], &[10, 10]),
            (&[1], &[16]),
        ];
        let mut base = 0;
        for (sources, expected) in shapes {
            // The first post rebalances; the second is fresh work.
            for _ in 0..2 {
                base += 1000;
                let demand: Vec<(u8, Vec<i64>, Vec<i64>)> = if sources == [0, 0] {
                    vec![(0, vec![base, base + 100], vec![])]
                } else {
                    (sources.iter())
                        .map(|key| (*key, vec![base + i64::from(*key)], vec![]))
                        .collect()
                };
                world.decodes.clear();
                world.post(&demand, 0);
                world.settle();
                world.check();
            }
            let mut threads: Vec<usize> = world.decodes.iter().map(|(_, t)| *t).collect();
            threads.sort_unstable();
            assert_eq!(threads, expected, "{sources:?}");
            assert!(world.book.in_use() <= 20);
        }
        world.check_live();
    }

    /// H-2 `FrameWait`: every predicate view, against the table's rules.
    #[test]
    fn frame_wait_steps_follow_the_table() {
        for bits in 0u8..128 {
            let bit = |n: u8| bits & (1 << n) != 0;
            let view = WaitView {
                shutdown: bit(0),
                superseded: bit(1),
                resolved: bit(2),
                playback: bit(3),
                agent_waiting: bit(4),
                expired: bit(5),
                agent_due: bit(6),
            };
            let step = wait_step(view);
            let expected = if view.shutdown {
                WaitStep::Shutdown
            } else if view.superseded {
                WaitStep::Superseded
            } else if view.resolved {
                WaitStep::Ready
            } else if !view.playback {
                // Paused: untimed (R49: but for a drag's deadline); only
                // an agent push suspends it (R-4).
                if view.agent_waiting {
                    WaitStep::Suspend
                } else {
                    WaitStep::Wait
                }
            } else if view.expired {
                WaitStep::Held { agent: false }
            } else if view.agent_waiting && view.agent_due {
                WaitStep::Held { agent: true }
            } else {
                WaitStep::Wait
            };
            assert_eq!(step, expected, "{view:?}");
        }
    }

    // Amendment R49's model (witness 4): events, state and the preview.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum DragEvent {
        Frame,
        Seek,
        Pause,
        Document,
        Play,
        Shutdown,
        Tick,
        Finish,
    }
    const DRAG_EVENTS: [DragEvent; 8] = [
        DragEvent::Frame,
        DragEvent::Seek,
        DragEvent::Pause,
        DragEvent::Document,
        DragEvent::Play,
        DragEvent::Shutdown,
        DragEvent::Tick,
        DragEvent::Finish,
    ];
    /// (paused, epoch, version) jobs; the wait's age in ticks.
    #[derive(Clone, Default)]
    struct DragModel {
        epoch: u64,
        version: u64,
        played: u64,
        shutdown: bool,
        slot: Option<(bool, u64, u64)>,
        wait: Option<(u64, u64, u8)>,
        shown: Option<u64>,
        newest: Option<u64>,
    }
    fn drag_step(m: &mut DragModel, ev: DragEvent, cells: &mut BTreeSet<&'static str>) {
        let post = |m: &mut DragModel, paused: bool| {
            m.version += 1;
            m.slot = Some((paused, m.epoch, m.version));
            m.newest = paused.then_some(m.version);
        };
        match ev {
            DragEvent::Frame => post(m, true),
            DragEvent::Seek | DragEvent::Pause | DragEvent::Document => {
                if ev != DragEvent::Seek {
                    (m.version, m.slot) = (m.version + 1, None);
                }
                m.epoch += 1;
                post(m, true);
            }
            DragEvent::Play => {
                m.epoch += 1;
                m.played = m.epoch;
                post(m, false);
            }
            DragEvent::Shutdown => m.shutdown = true,
            DragEvent::Tick => m.wait.iter_mut().for_each(|wait| wait.2 += 1),
            DragEvent::Finish => m.shown = m.wait.take().map(|wait| wait.1).or(m.shown),
        }
        if let Some((epoch, version, age)) = m.wait {
            let view = PausedView {
                newer: m.version != version,
                played: m.played > epoch,
                drag: m.slot.is_some_and(|job| job.0 && job.1 == epoch),
                young: age < 2,
            };
            if m.shutdown || paused_superseded(view) {
                let lawful = m.shutdown || m.epoch != epoch || age >= 2;
                assert!(lawful, "a drag abandoned a young wait ({ev:?})");
                cells.insert(if age >= 2 && m.epoch == epoch && !m.shutdown {
                    "deadline"
                } else {
                    "at once"
                });
                m.wait = None;
            } else {
                let control = !matches!(ev, DragEvent::Frame | DragEvent::Tick | DragEvent::Finish);
                assert!(!control, "{ev:?} did not abandon the wait at once");
                assert!(!view.newer || age < 2, "kept past the deadline");
                if view.newer {
                    cells.insert("kept");
                }
            }
        }
        // Idle, the preview takes a paused job a `play` did not precede.
        if let (None, Some((true, epoch, version))) = (m.wait, m.slot)
            && !m.shutdown
            && m.played <= epoch
        {
            (m.wait, m.slot) = (Some((epoch, version, 0)), None);
        }
    }
    fn drag_explore(m: &DragModel, depth: usize, cells: &mut BTreeSet<&'static str>) {
        if depth == 0 {
            // Drained: the newest paused target is the one shown.
            let mut m = m.clone();
            for _ in 0..3 {
                drag_step(&mut m, DragEvent::Finish, cells);
            }
            if !m.shutdown && m.slot.is_none_or(|job| job.0) {
                assert_eq!(m.shown, m.newest.or(m.shown), "S-1/L-6");
            }
            return;
        }
        for ev in DRAG_EVENTS {
            let mut next = m.clone();
            drag_step(&mut next, ev, cells);
            drag_explore(&next, depth - 1, cells);
        }
    }
    /// Amendment R49 [S2c] (H-8's `FrameWait`, witness 4): every sequence of
    /// six events over the transport slot and one paused wait, decided by
    /// `paused_superseded`, then drained. A newer same-epoch paused job (a
    /// drag) never abandons a wait younger than the deadline (two ticks
    /// here); at the deadline it does; a seek, pause, new document, `play`
    /// or shutdown abandons it at once (L-6); the newest target renders.
    #[test]
    fn a_drag_never_abandons_a_young_paused_wait() {
        let mut cells = BTreeSet::new();
        drag_explore(&DragModel::default(), 6, &mut cells);
        assert_eq!(cells.len(), 3, "the model is vacuous: {cells:?}");
    }
}
