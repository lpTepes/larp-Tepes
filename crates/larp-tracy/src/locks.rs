//! larp-Tepes: the layer's older locks, counted where a thread takes them (`LARP_PAR_WAITS=1`; off:
//! one relaxed load a take, then the plain lock).
//!
//! Why: a kernel trace of a run with deferred lists (K) had the title's recording threads waiting
//! on one another 34 to 38 ms a frame summed, 34 to 35 wakes a frame, about 1.8 of 8 threads
//! waiting at any moment from the 5th to the 20th millisecond of the frame. The deferral path's
//! own locks are counted (`larp_gpu`'s `defer.rs`, "locks found held") and stand for 0.003 to 0.06
//! ms a frame, so the wait is not there. What is left is the locks the layer had before, taken on
//! the title's threads in hooks and at draws, and the title's own job waits. This counts the
//! first: per lock and per kind of thread the takes, the takes that found the lock held, and the
//! time stood for it. If these sum to little, the wait is the title's own and not the layer's.
//!
//! The count tries the lock first, so the free case costs a try and one counter; the time is read
//! only when the lock was held. It lives here because the hooks (`apps/larp`), the HLE modules
//! and the GPU layer all use this crate.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Instant;

/// The locks (their numbers are what a taker passes).
pub const TABLE_ONE: usize = 0;
pub const TABLE_BLOCK: usize = 1;
pub const FEED: usize = 2;
pub const HEAP_MARKS: usize = 3;
pub const HEAP_KEPT: usize = 4;
pub const SETTERS: usize = 5;
pub const SETTERS_WAIT: usize = 6;
pub const STAGE_SETS: usize = 7;
pub const STAGE_SET: usize = 8;
pub const STAGE_ORDER: usize = 9;
pub const STAGE_CHANGES: usize = 10;
pub const STAGE_RANGED: usize = 11;
pub const STAGE_NAMED: usize = 12;
pub const STAGE_SHARED: usize = 13;
pub const STAGE_KEPT: usize = 14;
pub const STAGE_FREE: usize = 15;
pub const STAGE_MINE: usize = 16;
pub const TEX_QUEUE: usize = 17;
pub const TEX_EVENT: usize = 18;
pub const FEED_TAKING: usize = 19;
pub const MADE: usize = 20;
pub const LOCKS: usize = 21;
pub const NAMES: [&str; LOCKS] = [
    "hooks.rs global_table_bound, the one lock",
    "hooks.rs global_table_bound, a block's lock (LARP_TABLE_LOCKS=block)",
    "heapfeed.rs FEED (the fed heap's state: written_back, enqueueing_lists, drawpacket_built and the draws' reads)",
    "heap_events.rs the write-back marks",
    "heap_events.rs LAST_KEPT",
    "heap_events.rs the setters' list",
    "heap_events.rs a bind's wait for a setter of its material (a wait, not a lock)",
    "stage.rs OPEN_SETS",
    "stage.rs a frame set's slots",
    "stage.rs ORDER",
    "stage.rs CHANGES",
    "stage.rs the ranged maps (RANGED, RANGED_ENTRIES, RANGED_PLACED)",
    "stage.rs NAMED",
    "stage.rs a shard of the shared map",
    "stage.rs an entry's kept view",
    "stage.rs a heap's free list",
    "stage.rs the threads' own lists (MINES, a thread's)",
    "texevents.rs QUEUE",
    "texevents.rs EVENT (one event at a time)",
    "heapfeed.rs a send's wait for announcements still taking their bytes (LARP_FEED_COPY=unlocked; a wait, not a lock)",
    "descriptor/host.rs a host heap's made (held by every making of a slot from its record)",
];

/// The kinds of thread: what a thread last said of itself ([`group`]).
pub const OTHER: u8 = 0;
pub const RECORDING: u8 = 1;
pub const TRANSLATING: u8 = 2;
const GROUPS: usize = 3;
const GROUP_NAMES: [&str; GROUPS] = ["other threads", "recording threads", "translating threads"];

thread_local! {
    static GROUP: Cell<u8> = const { Cell::new(OTHER) };
}

/// This thread records the title's lists ([`RECORDING`], said at each list reset) or translates
/// them ([`TRANSLATING`], said once; it stays that).
#[inline]
pub fn group(kind: u8) {
    if GROUP.get() != TRANSLATING {
        GROUP.set(kind);
    }
}

/// Per lock and kind of thread: takes, takes that found it held, nanoseconds stood.
static COUNT: [[[AtomicU64; 3]; GROUPS]; LOCKS] = [const { [const { [const { AtomicU64::new(0) }; 3] }; GROUPS] }; LOCKS];

/// Whether the locks are counted (`LARP_PAR_WAITS=1`).
#[inline]
pub fn on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var("LARP_PAR_WAITS").is_ok_and(|v| v.trim() == "1");
            ON.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// A mutex taken with the count: `lock.lock_par(which)` in place of
/// `lock.lock().unwrap_or_else(|e| e.into_inner())`.
pub trait Counted<T> {
    fn lock_par(&self, which: usize) -> MutexGuard<'_, T>;
}

impl<T> Counted<T> for Mutex<T> {
    #[inline]
    fn lock_par(&self, which: usize) -> MutexGuard<'_, T> {
        if !on() {
            return self.lock().unwrap_or_else(|e| e.into_inner());
        }
        counted(self, which)
    }
}

fn counted<T>(lock: &Mutex<T>, which: usize) -> MutexGuard<'_, T> {
    let count = &COUNT[which][usize::from(GROUP.get())];
    count[0].fetch_add(1, Relaxed);
    match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let since = Instant::now();
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            count[1].fetch_add(1, Relaxed);
            count[2].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
            guard
        }
    }
}

/// For a place that tries its lock itself: a take of `which`.
#[inline]
pub fn called(which: usize) {
    if on() {
        COUNT[which][usize::from(GROUP.get())][0].fetch_add(1, Relaxed);
    }
}

/// For a place that tries its lock itself: the lock (or the wait) `which` was not free, and the
/// thread stood for it since `since`.
pub fn stood(which: usize, since: Instant) {
    if on() {
        let count = &COUNT[which][usize::from(GROUP.get())];
        count[1].fetch_add(1, Relaxed);
        count[2].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// The table-bind lock's holds (`hooks.rs` `global_table_bound`, the one lock or a block's), by
/// the block bound (blocks past the table share its last slot): holds, nanoseconds held, and
/// nanoseconds other threads stood for the lock while a bind of this block held it (as each found
/// it at the start of its wait). It says which bind a standing thread stands behind and for how
/// long that bind holds the lock, which the takes and the time stood cannot.
const TABLE_SLOTS: usize = 129;
static TABLE: [[AtomicU64; 3]; TABLE_SLOTS] = [const { [const { AtomicU64::new(0) }; 3] }; TABLE_SLOTS];
/// By the bind's kind (graphics, compute): holds and nanoseconds held.
static TABLE_KIND: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
/// The longest hold since the last report, nanoseconds, and holds of 1 ms or more.
static TABLE_LONG: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The block whose bind holds the one lock now, plus one (0: none or not counted). Written by the
/// holder under the lock, read by a thread that found the lock held: a hint for the count only.
static TABLE_HOLDER: AtomicU64 = AtomicU64::new(0);
/// Announcements to the fed heap made by a thread inside its hold of the table-bind lock
/// (`larp_gpu` `heapfeed::written`): how many, and their nanoseconds (the wait for the feed's lock
/// and the copy). It says how much of a hold is the layer's own work under the title's bind.
static TABLE_INSIDE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

thread_local! {
    /// This thread holds the table-bind lock and the hold is counted.
    static IN_HOLD: Cell<bool> = const { Cell::new(false) };
}

/// For work done under a title bind: the time now if this thread is inside a counted hold of the
/// table-bind lock (one thread-local read otherwise).
#[inline]
pub fn in_table_hold() -> Option<Instant> {
    if IN_HOLD.get() { Some(Instant::now()) } else { None }
}

/// The work begun at `since` ([`in_table_hold`]) is done.
#[inline]
pub fn table_inside(since: Option<Instant>) {
    if let Some(since) = since {
        TABLE_INSIDE[0].fetch_add(1, Relaxed);
        TABLE_INSIDE[1].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// A bind of `block` has the table-bind lock from now (`None`: not counted).
#[inline]
pub fn table_taken(block: usize) -> Option<Instant> {
    if !on() {
        return None;
    }
    TABLE_HOLDER.store(block.min(TABLE_SLOTS - 1) as u64 + 1, Relaxed);
    IN_HOLD.set(true);
    Some(Instant::now())
}

/// The bind of `block` (`compute`: the compute bind, else the graphics one) lets the lock go,
/// which it has had since `since` ([`table_taken`]). Called before the lock is let go.
#[inline]
pub fn table_let_go(block: usize, compute: bool, since: Option<Instant>) {
    let Some(since) = since else { return };
    IN_HOLD.set(false);
    let ns = since.elapsed().as_nanos() as u64;
    let slot = &TABLE[block.min(TABLE_SLOTS - 1)];
    slot[0].fetch_add(1, Relaxed);
    slot[1].fetch_add(ns, Relaxed);
    let kind = &TABLE_KIND[usize::from(compute)];
    kind[0].fetch_add(1, Relaxed);
    kind[1].fetch_add(ns, Relaxed);
    TABLE_LONG[0].fetch_max(ns, Relaxed);
    if ns >= 1_000_000 {
        TABLE_LONG[1].fetch_add(1, Relaxed);
    }
    TABLE_HOLDER.store(0, Relaxed);
}

/// The block whose bind holds the table-bind lock now, for a thread that just found it held
/// (`None`: not counted, or the holder let go meanwhile).
#[inline]
pub fn table_holder() -> Option<usize> {
    if !on() {
        return None;
    }
    match TABLE_HOLDER.load(Relaxed) {
        0 => None,
        n => Some(n as usize - 1),
    }
}

/// A thread stood for the table-bind lock since `since` behind a bind of `holder`
/// ([`table_holder`], read when it found the lock held).
pub fn table_stood_behind(holder: Option<usize>, since: Instant) {
    if let Some(block) = holder {
        TABLE[block.min(TABLE_SLOTS - 1)][2].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// The table-bind lock's holds since the last report as text, over `frames` frames. `None`: no
/// hold was counted.
fn table_report(frames: f64) -> Option<String> {
    let slots: Vec<[f64; 3]> = TABLE.iter().map(|s| std::array::from_fn(|k| s[k].swap(0, Relaxed) as f64)).collect();
    let kinds: [[f64; 2]; 2] = std::array::from_fn(|i| std::array::from_fn(|k| TABLE_KIND[i][k].swap(0, Relaxed) as f64));
    let longest = TABLE_LONG[0].swap(0, Relaxed) as f64;
    let long = TABLE_LONG[1].swap(0, Relaxed) as f64;
    let inside: [f64; 2] = std::array::from_fn(|k| TABLE_INSIDE[k].swap(0, Relaxed) as f64);
    let holds: f64 = slots.iter().map(|s| s[0]).sum();
    if holds == 0.0 {
        return None;
    }
    let held: f64 = slots.iter().map(|s| s[1]).sum();
    let mut order: Vec<usize> = (0..TABLE_SLOTS).filter(|&i| slots[i][0] > 0.0).collect();
    let blocks = order.len();
    order.sort_by(|&a, &b| slots[b][1].total_cmp(&slots[a][1]));
    let each: Vec<String> = order
        .iter()
        .take(8)
        .map(|&i| {
            let [n, ns, behind] = slots[i];
            format!(
                "block {i}{} {:.2} holds, {:.1} us each, {:.3} ms held, {:.3} ms stood behind it",
                if i == TABLE_SLOTS - 1 { " and past" } else { "" },
                n / frames,
                ns / n / 1e3,
                ns / 1e6 / frames,
                behind / 1e6 / frames
            )
        })
        .collect();
    Some(format!(
        "the table-bind lock's holds, a frame: {:.1} holds, {:.3} ms held in all ({:.1} us a hold; graphics binds {:.1} holds {:.3} ms, \
         compute binds {:.1} holds {:.3} ms), {:.2} holds of 1 ms or more, the longest in this window {:.2} ms; of the time held {:.3} ms \
         in {:.1} announcements to the fed heap made inside the holds (heapfeed.rs written: its lock and its copy); {blocks} blocks \
         bound, those held longest: {}",
        holds / frames,
        held / 1e6 / frames,
        held / holds / 1e3,
        kinds[0][0] / frames,
        kinds[0][1] / 1e6 / frames,
        kinds[1][0] / frames,
        kinds[1][1] / 1e6 / frames,
        long / frames,
        longest / 1e6,
        inside[1] / 1e6 / frames,
        inside[0] / frames,
        each.join("; ")
    ))
}

/// A host heap's `made` lock (`larp_gpu`'s `descriptor/host.rs`: every making of a slot holds it from
/// its read of the record to the end of its judgement), counted by where the taker and the holder
/// are. Why: a kernel trace of the heavy scene had the threads that hold the table-bind lock waiting
/// mostly for this lock, let go by the heap pass and by `Host::submit`, which make slot after slot.
/// Each of them takes the lock anew for every slot, but a thread that lets a lock go and takes it
/// again at once usually gets it before a thread that was asleep for it has woken.
///
/// The places: a thread's kind ([`group`]) unless it said it is in the heap pass or in a submission
/// ([`site`]).
pub const SITE_PASS: u8 = 1;
pub const SITE_SUBMIT: u8 = 2;
const SITES: usize = 5;
const SITE_NAMES: [&str; SITES + 1] =
    ["another thread", "a recording thread", "a translating thread", "the heap pass", "a submission", "a holder not counted or gone when asked"];

thread_local! {
    /// 0, or [`SITE_PASS`] / [`SITE_SUBMIT`] while this thread is in the heap pass or in a submission.
    static SITE: Cell<u8> = const { Cell::new(0) };
}

/// Puts this thread's place back when dropped ([`site`]).
pub struct Site(u8);

impl Drop for Site {
    fn drop(&mut self) {
        SITE.set(self.0);
    }
}

/// This thread is in the heap pass ([`SITE_PASS`]) or in a submission ([`SITE_SUBMIT`]) until what
/// is returned is dropped.
#[inline]
pub fn site(which: u8) -> Site {
    Site(SITE.replace(which))
}

/// Whether this thread is in the heap pass now ([`SITE_PASS`]).
#[inline]
pub fn in_pass() -> bool {
    SITE.get() == SITE_PASS
}

#[inline]
fn site_now() -> usize {
    match SITE.get() {
        SITE_PASS => 3,
        SITE_SUBMIT => 4,
        _ => usize::from(GROUP.get()),
    }
}

/// The place of the thread that holds `made` now, plus one; 0: nobody, or not counted.
static MADE_HOLDER: AtomicU8 = AtomicU8::new(0);
/// Threads asleep for `made` now.
static MADE_WAITING: AtomicU32 = AtomicU32::new(0);
/// By the taker's place and the holder's as the taker found it: waits, nanoseconds stood.
static MADE_BY: [[[AtomicU64; 2]; SITES + 1]; SITES] = [const { [const { [const { AtomicU64::new(0) }; 2] }; SITES + 1] }; SITES];
/// By the holder's place: holds, nanoseconds held.
static MADE_HELD: [[AtomicU64; 2]; SITES] = [const { [const { AtomicU64::new(0) }; 2] }; SITES];
/// [`made_handover`]: times a thread stood aside, nanoseconds it did.
static MADE_ASIDE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `LARP_MADE_YIELD=1` (off by default): the heap pass and a submission, which make slot after slot,
/// stand aside after a making while another thread is asleep for `made` ([`made_handover`]).
#[inline]
pub fn made_yield() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var("LARP_MADE_YIELD").is_ok_and(|v| v.trim() == "1");
            ON.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// A hold of `made` ([`made_lock`]): counted when dropped, which must be before the lock is let go
/// (declare it after the guard).
pub struct MadeHold(Option<Instant>, usize, Option<&'static Holder>);

impl Drop for MadeHold {
    fn drop(&mut self) {
        if let Some(h) = self.2 {
            letting_go(h, BOOST_MADE);
        }
        if let Some(since) = self.0 {
            MADE_HELD[self.1][0].fetch_add(1, Relaxed);
            MADE_HELD[self.1][1].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
            MADE_HOLDER.store(0, Relaxed);
        }
    }
}

/// Takes `made` with the count: the guard and the hold, in that order (the hold is dropped first).
/// With neither `LARP_PAR_WAITS=1` nor `LARP_MADE_YIELD=1` it is the plain lock.
#[inline]
pub fn made_lock<T>(lock: &Mutex<T>) -> (MutexGuard<'_, T>, MadeHold) {
    let count = on();
    if !count && !made_yield() && !boost_on() {
        return (lock.lock().unwrap_or_else(|e| e.into_inner()), MadeHold(None, 0, None));
    }
    made_counted(lock, count)
}

/// [`LARP_LOCK_BOOST`](boost_on): the holders of the `made` locks, by the lock's address.
static MADE_HOLDERS: [Holder; 64] = [const { Holder::new() }; 64];

fn made_counted<T>(lock: &Mutex<T>, count: bool) -> (MutexGuard<'_, T>, MadeHold) {
    let place = site_now();
    let boost = boost_on().then(|| &MADE_HOLDERS[(std::ptr::from_ref(lock) as usize >> 6) % 64]);
    let guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            if let Some(h) = boost {
                contended(h, BOOST_MADE);
            }
            let holder = usize::from(MADE_HOLDER.load(Relaxed));
            MADE_WAITING.fetch_add(1, Relaxed);
            let since = Instant::now();
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            MADE_WAITING.fetch_sub(1, Relaxed);
            if count {
                let ns = since.elapsed().as_nanos() as u64;
                let all = &COUNT[MADE][usize::from(GROUP.get())];
                all[1].fetch_add(1, Relaxed);
                all[2].fetch_add(ns, Relaxed);
                let by = &MADE_BY[place][if holder == 0 { SITES } else { holder - 1 }];
                by[0].fetch_add(1, Relaxed);
                by[1].fetch_add(ns, Relaxed);
            }
            guard
        }
    };
    if let Some(h) = boost {
        held(h);
    }
    if !count {
        return (guard, MadeHold(None, place, boost));
    }
    COUNT[MADE][usize::from(GROUP.get())][0].fetch_add(1, Relaxed);
    MADE_HOLDER.store(place as u8 + 1, Relaxed);
    (guard, MadeHold(Some(Instant::now()), place, boost))
}

/// After a making by the heap pass or by a submission, its lock let go ([`made_yield`]): while
/// another thread is asleep for `made`, this one stands aside (it gives its processor up, at most
/// 100 microseconds in all), so that the sleeper has the lock before this thread's next making takes
/// it again. Nothing on any other thread, or with the switch off.
#[inline]
pub fn made_handover() {
    if SITE.get() == 0 || MADE_WAITING.load(Relaxed) == 0 || !made_yield() {
        return;
    }
    let since = Instant::now();
    while MADE_WAITING.load(Relaxed) != 0 && since.elapsed().as_micros() < 100 {
        std::thread::yield_now();
    }
    MADE_ASIDE[0].fetch_add(1, Relaxed);
    MADE_ASIDE[1].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
}

/// The `made` lock's counts since the last report as text. `None`: no hold was counted.
fn made_report(frames: f64) -> Option<String> {
    let held: Vec<[f64; 2]> = MADE_HELD.iter().map(|s| std::array::from_fn(|k| s[k].swap(0, Relaxed) as f64)).collect();
    let by: Vec<Vec<[f64; 2]>> =
        MADE_BY.iter().map(|t| t.iter().map(|h| std::array::from_fn(|k| h[k].swap(0, Relaxed) as f64)).collect()).collect();
    let aside: [f64; 2] = std::array::from_fn(|k| MADE_ASIDE[k].swap(0, Relaxed) as f64);
    if held.iter().all(|h| h[0] == 0.0) {
        return None;
    }
    let holds: Vec<String> = (0..SITES)
        .filter(|&i| held[i][0] > 0.0)
        .map(|i| format!("{} {:.1} holds, {:.3} ms held ({:.2} us each)", SITE_NAMES[i], held[i][0] / frames, held[i][1] / 1e6 / frames, held[i][1] / held[i][0] / 1e3))
        .collect();
    let mut waits: Vec<(f64, String)> = Vec::new();
    for (taker, row) in by.iter().enumerate() {
        for (holder, &[n, ns]) in row.iter().enumerate() {
            if n > 0.0 {
                waits.push((ns, format!("{} behind {} {:.2} waits, {:.3} ms stood", SITE_NAMES[taker], SITE_NAMES[holder], n / frames, ns / 1e6 / frames)));
            }
        }
    }
    waits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let waits: Vec<String> = waits.into_iter().map(|w| w.1).collect();
    Some(format!(
        "the made lock (a host heap's makings), a frame: by who held it: {}; by who stood behind whom: {}; stood aside for a sleeper (LARP_MADE_YIELD=1) {:.1} times, {:.3} ms",
        holds.join(", "),
        if waits.is_empty() { "nobody".to_string() } else { waits.join(", ") },
        aside[0] / frames,
        aside[1] / 1e6 / frames
    ))
}

/// The counts since the last report as text, over `frames` frames: the sums by kind of thread,
/// then every lock taken, the one stood for longest first. `None`: nothing was taken.
pub fn report(frames: f64) -> Option<String> {
    if !on() || frames <= 0.0 {
        return None;
    }
    let taken: Vec<[[f64; 3]; GROUPS]> =
        COUNT.iter().map(|lock| std::array::from_fn(|g| std::array::from_fn(|k| lock[g][k].swap(0, Relaxed) as f64))).collect();
    let stood_ms = |lock: &[[f64; 3]; GROUPS]| lock.iter().map(|g| g[2]).sum::<f64>() / 1e6 / frames;
    let mut order: Vec<usize> = (0..LOCKS).filter(|&i| taken[i].iter().any(|g| g[0] > 0.0 || g[1] > 0.0)).collect();
    if order.is_empty() {
        return None;
    }
    order.sort_by(|&a, &b| stood_ms(&taken[b]).total_cmp(&stood_ms(&taken[a])));
    let sums: Vec<String> = (0..GROUPS)
        .map(|g| {
            format!(
                "{} {:.3} ms stood in {:.1} of {:.0} takes",
                GROUP_NAMES[g],
                taken.iter().map(|l| l[g][2]).sum::<f64>() / 1e6 / frames,
                taken.iter().map(|l| l[g][1]).sum::<f64>() / frames,
                taken.iter().map(|l| l[g][0]).sum::<f64>() / frames,
            )
        })
        .collect();
    let each: Vec<String> = order
        .iter()
        .map(|&i| {
            let groups: Vec<String> = (0..GROUPS)
                .filter(|&g| taken[i][g][0] > 0.0 || taken[i][g][1] > 0.0)
                .map(|g| {
                    let [takes, held, ns] = taken[i][g];
                    format!("{} {:.1} takes, {:.2} found held, {:.3} ms stood", GROUP_NAMES[g], takes / frames, held / frames, ns / 1e6 / frames)
                })
                .collect();
            format!("{}: {}", NAMES[i], groups.join(", "))
        })
        .collect();
    let table = table_report(frames).map(|t| format!("; {t}")).unwrap_or_default();
    let made = made_report(frames).map(|t| format!("; {t}")).unwrap_or_default();
    Some(format!("in all: {}; by lock: {}{table}{made}", sums.join(", "), each.join("; ")))
}

// ---------------------------------------------------------------- bandaid: LARP_LOCK_BOOST
//
// In a traced heavy scene the game thread that makes larp's pieces runs at the title's priority 7 and holds the
// pieces' lock and a host heap's `made` lock while preempted by the title's workers at 10 (its holds of the pieces'
// lock off-core 64 % of the time waited for, of `made` 40 %), and the present thread (15), the heap pass and the
// recording threads wait behind it. `LARP_LOCK_BOOST=1` (off by default): priority inheritance for those locks. A
// holder notes its thread (a handle opened once per thread) when it takes the lock; a taker that finds the lock
// held raises the holder to the boost level (the title's top worker level, told by `larp_gpu`'s `front`, never
// above it) when the holder runs lower, and the holder puts its own priority back when it lets go. The free path
// costs two atomic stores; off, one relaxed load.

/// A lock's holder for [`LARP_LOCK_BOOST`](boost_on): its thread's handle (0: none), and its priority before a boost
/// plus 100 (0: not boosted).
pub struct Holder {
    handle: std::sync::atomic::AtomicIsize,
    /// The thread raised now (its handle; 0: none) and its priority before, plus 100.
    boosted: std::sync::atomic::AtomicIsize,
    saved: std::sync::atomic::AtomicI32,
}

impl Holder {
    pub const fn new() -> Holder {
        Holder {
            handle: std::sync::atomic::AtomicIsize::new(0),
            boosted: std::sync::atomic::AtomicIsize::new(0),
            saved: std::sync::atomic::AtomicI32::new(0),
        }
    }
}

impl Default for Holder {
    fn default() -> Holder {
        Holder::new()
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetCurrentThreadId() -> u32;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> isize;
    fn GetThreadPriority(thread: isize) -> i32;
    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
}

/// `LARP_LOCK_BOOST=1`, read once.
#[inline]
pub fn boost_on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = cfg!(windows) && std::env::var("LARP_LOCK_BOOST").is_ok_and(|v| v.trim() == "1");
            ON.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// The level a holder is raised to (a relative thread priority; [`set_boost_level`]).
static LEVEL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The title's top worker level, as `larp_gpu` finds it: what a boosted holder runs at.
pub fn set_boost_level(level: i32) {
    LEVEL.store(level, Relaxed);
}

/// Per lock kind ([`BOOST_PIECES`], [`BOOST_MADE`]): boosts made, holders already at the level or higher, boosts
/// put back by the holder.
pub const BOOST_PIECES: usize = 0;
pub const BOOST_MADE: usize = 1;
static BOOSTS: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

thread_local! {
    /// This thread's handle with the rights to query and set its priority (0: not opened yet; -1: refused).
    static MINE: Cell<isize> = const { Cell::new(0) };
}

#[cfg(windows)]
fn my_handle() -> isize {
    let h = MINE.get();
    if h != 0 {
        return h;
    }
    // THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION.
    // SAFETY: a plain call for this thread; the handle lives as long as the process.
    let h = unsafe { OpenThread(0x0060, 0, GetCurrentThreadId()) };
    let h = if h == 0 { -1 } else { h };
    MINE.set(h);
    h
}

/// The lock of `h` was taken by this thread.
#[inline]
pub fn held(h: &Holder) {
    #[cfg(windows)]
    if boost_on() {
        let me = my_handle();
        if me > 0 {
            h.handle.store(me, Relaxed);
        }
    }
    #[cfg(not(windows))]
    let _ = h;
}

/// This thread lets the lock of `h` go: its own priority back if a taker raised it.
#[inline]
pub fn letting_go(h: &Holder, kind: usize) {
    #[cfg(windows)]
    if boost_on() {
        h.handle.store(0, Relaxed);
        let me = MINE.get();
        if me > 0 && h.boosted.load(Relaxed) == me && h.boosted.compare_exchange(me, 0, Relaxed, Relaxed).is_ok() {
            let saved = h.saved.load(Relaxed);
            // SAFETY: this thread's pseudo handle and the priority it had.
            unsafe { SetThreadPriority(GetCurrentThread(), saved - 100) };
            BOOSTS[kind][2].fetch_add(1, Relaxed);
        }
    }
    #[cfg(not(windows))]
    let _ = (h, kind);
}

/// This thread found the lock of `h` held: its holder raised to the boost level if it runs lower.
pub fn contended(h: &Holder, kind: usize) {
    #[cfg(windows)]
    if boost_on() {
        let holder = h.handle.load(Relaxed);
        if holder <= 0 {
            return;
        }
        let level = LEVEL.load(Relaxed);
        // SAFETY: a handle opened by the holder's thread for this, which lives as long as the process.
        let now = unsafe { GetThreadPriority(holder) };
        if now == 0x7fff_ffff || now >= level {
            BOOSTS[kind][1].fetch_add(1, Relaxed);
            return;
        }
        if h.boosted.load(Relaxed) != 0 {
            return;
        }
        h.saved.store(now + 100, Relaxed);
        if h.boosted.compare_exchange(0, holder, Relaxed, Relaxed).is_ok() {
            // SAFETY: as above, a documented priority.
            unsafe { SetThreadPriority(holder, level) };
            BOOSTS[kind][0].fetch_add(1, Relaxed);
            // The holder may have let go meanwhile without seeing the boost: then its priority is put back here.
            if h.handle.load(Relaxed) != holder && h.boosted.compare_exchange(holder, 0, Relaxed, Relaxed).is_ok() {
                // SAFETY: as above.
                unsafe { SetThreadPriority(holder, now) };
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (h, kind);
}

/// The boosts since the last call as text, over `frames` frames (`None`: off).
pub fn boost_report(frames: f64) -> Option<String> {
    if !boost_on() || frames <= 0.0 {
        return None;
    }
    let names = ["the pieces' lock", "a host heap's made"];
    let each: Vec<String> = (0..2)
        .map(|k| {
            let n: [f64; 3] = std::array::from_fn(|i| BOOSTS[k][i].swap(0, Relaxed) as f64 / frames);
            format!("{}: {:.1} holders raised, {:.1} found at the level or higher, {:.1} put back", names[k], n[0], n[1], n[2])
        })
        .collect();
    Some(format!("level {}; {}", LEVEL.load(Relaxed), each.join("; ")))
}
