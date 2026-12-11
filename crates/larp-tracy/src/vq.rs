//! larp-Tepes: every `VirtualQuery` the layer makes, timed by the place that makes it
//! (`LARP_PAR_VQ=1`; off: one relaxed load a call).
//!
//! Why: about one frame in seven is 40 ms or more, and in those a thread of the title's runs
//! some 12 ms longer; samples of one run put the extra in `ZwQueryVirtualMemory` on that thread
//! (9.6 ms a frame in the slow frames against 0.96 in the others), with exception dispatch on
//! the thread. The caller was inferred, not known. This names it: per place the calls, their
//! time and the longest one with the address asked about and the size of the region the host
//! answered with; per thread the same sums; and per frame what `crate`'s users write beside the
//! frame's time (`larp_gpu`'s frame file).
//!
//! It lives here because this is the one crate the loader, the HLE modules and the GPU layer
//! all use. One of the places is inside the loader's exception handler, so nothing here locks
//! or allocates: counters only, and a thread's slot found through a thread-local number.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// The places (their numbers are what a caller passes).
pub const WATCH_COMMITTED: usize = 0;
pub const WATCH_BLOCK: usize = 1;
pub const WATCH_ACCESSIBLE: usize = 2;
pub const WATCH_WRITABLE: usize = 3;
pub const HOST_COPY: usize = 4;
pub const COPYSTAT_WALK: usize = 5;
pub const COPYSTAT_KIND: usize = 6;
pub const XMEM_TITLE: usize = 7;
pub const XMEM_PAGE: usize = 8;
pub const INSN_REGION: usize = 9;
pub const CRASH: usize = 10;
pub const NOTEPROBE: usize = 11;
pub const SITES: usize = 12;
pub const NAMES: [&str; SITES] = [
    "watch.rs committed (the query at 644)",
    "watch.rs block (838)",
    "watch.rs accessible (from on_gap)",
    "watch.rs writable",
    "host.rs the copy's pages (11263)",
    "copystat.rs walk (548)",
    "copystat.rs kind (1467)",
    "xmem.rs XMemVirtualQuery (the title's own call)",
    "xmem.rs page (416)",
    "console_insn.rs query (a region not remembered)",
    "crash.rs",
    "noteprobe.rs",
];

/// Whether the calls are timed (`LARP_PAR_VQ=1`).
#[inline]
pub fn on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => first(&ON),
    }
}

#[cold]
fn first(on: &AtomicU8) -> bool {
    // (Not from inside the exception handler for the first time, where the environment's lock
    // may be held by the thread: `larp_gpu` asks at its start.)
    let is = std::env::var("LARP_PAR_VQ").is_ok_and(|v| v.trim() == "1");
    on.store(if is { 2 } else { 1 }, Relaxed);
    is
}

/// The most threads counted each on its own; later ones share the last slot.
const THREADS: usize = 128;

struct Slot {
    id: AtomicU32,
    /// The frame under way: calls, nanoseconds.
    frame: [AtomicU64; 2],
    /// Since the last report, per place: calls, nanoseconds.
    sites: [[AtomicU64; 2]; SITES],
}

static SLOTS: [Slot; THREADS] = [const {
    Slot {
        id: AtomicU32::new(0),
        frame: [const { AtomicU64::new(0) }; 2],
        sites: [const { [const { AtomicU64::new(0) }; 2] }; SITES],
    }
}; THREADS];
static TAKEN: AtomicUsize = AtomicUsize::new(0);
/// The frame under way, per place: nanoseconds.
static FRAME_SITE_NS: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
/// Since the last report, per place: the longest call's nanoseconds, the address it asked
/// about and the size of the region answered.
static LONGEST: [[AtomicU64; 3]; SITES] = [const { [const { AtomicU64::new(0) }; 3] }; SITES];

thread_local! {
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

fn slot() -> &'static Slot {
    let mut i = MINE.try_with(Cell::get).unwrap_or(THREADS - 1);
    if i == usize::MAX {
        i = TAKEN.fetch_add(1, Relaxed).min(THREADS - 1);
        let _ = MINE.try_with(|m| m.set(i));
        #[cfg(windows)]
        // SAFETY: no arguments.
        SLOTS[i].id.store(unsafe { GetCurrentThreadId() }, Relaxed);
    }
    &SLOTS[i]
}

/// Before a query: the time, if the calls are timed.
#[inline]
pub fn begin() -> Option<Instant> {
    if on() { Some(Instant::now()) } else { None }
}

/// After the query [`begin`] gave `began` for, made at place `site` about `address`; `region`:
/// the size of the region the host answered with (0: none).
#[inline]
pub fn end(began: Option<Instant>, site: usize, address: usize, region: usize) {
    if let Some(began) = began {
        ended(began, site.min(SITES - 1), address, region);
    }
}

#[cold]
fn ended(began: Instant, site: usize, address: usize, region: usize) {
    let ns = began.elapsed().as_nanos() as u64;
    let slot = slot();
    slot.frame[0].fetch_add(1, Relaxed);
    slot.frame[1].fetch_add(ns, Relaxed);
    slot.sites[site][0].fetch_add(1, Relaxed);
    slot.sites[site][1].fetch_add(ns, Relaxed);
    FRAME_SITE_NS[site].fetch_add(ns, Relaxed);
    if LONGEST[site][0].fetch_max(ns, Relaxed) < ns {
        LONGEST[site][1].store(address as u64, Relaxed);
        LONGEST[site][2].store(region as u64, Relaxed);
    }
}

/// What a frame's queries were ([`frame`]).
pub struct Frame {
    pub calls: u64,
    pub us: u64,
    /// The thread with the most time in them: its id and its microseconds.
    pub thread: u32,
    pub thread_us: u64,
    /// The place with the most time: its number and its microseconds.
    pub site: usize,
    pub site_us: u64,
}

/// A frame ended: its queries, and the counts of the frame begin again.
pub fn frame() -> Frame {
    let mut f = Frame { calls: 0, us: 0, thread: 0, thread_us: 0, site: 0, site_us: 0 };
    if !on() {
        return f;
    }
    let taken = TAKEN.load(Relaxed).min(THREADS);
    let (mut ns, mut most) = (0u64, 0u64);
    for slot in &SLOTS[..taken] {
        f.calls += slot.frame[0].swap(0, Relaxed);
        let n = slot.frame[1].swap(0, Relaxed);
        ns += n;
        if n > most {
            most = n;
            f.thread = slot.id.load(Relaxed);
        }
    }
    f.us = ns / 1000;
    f.thread_us = most / 1000;
    let mut top = 0u64;
    for (i, site) in FRAME_SITE_NS.iter().enumerate() {
        let n = site.swap(0, Relaxed);
        if n > top {
            top = n;
            f.site = i;
        }
    }
    f.site_us = top / 1000;
    f
}

/// Since the last report, over `frames` frames: the places and the threads, as a line's text
/// (`None`: not timed, or no query was made).
pub fn report(frames: f64) -> Option<String> {
    if !on() || frames <= 0.0 {
        return None;
    }
    let taken = TAKEN.load(Relaxed).min(THREADS);
    let mut sites = [[0u64; 2]; SITES];
    // Per thread: its id, calls, nanoseconds, the place with the most of them.
    let mut threads: Vec<(u32, u64, u64, usize)> = Vec::new();
    for slot in &SLOTS[..taken] {
        let (mut calls, mut ns, mut top, mut top_ns) = (0u64, 0u64, 0usize, 0u64);
        for (i, site) in slot.sites.iter().enumerate() {
            let (c, n) = (site[0].swap(0, Relaxed), site[1].swap(0, Relaxed));
            sites[i][0] += c;
            sites[i][1] += n;
            calls += c;
            ns += n;
            if n > top_ns {
                (top, top_ns) = (i, n);
            }
        }
        if calls > 0 {
            threads.push((slot.id.load(Relaxed), calls, ns, top));
        }
    }
    let all: u64 = sites.iter().map(|s| s[0]).sum();
    if all == 0 {
        return Some("no VirtualQuery was made".to_owned());
    }
    let ms = |ns: u64| ns as f64 / 1e6;
    let by_site: Vec<String> = (0..SITES)
        .filter(|&i| sites[i][0] > 0)
        .map(|i| {
            let longest = [0, 1, 2].map(|k| LONGEST[i][k].swap(0, Relaxed));
            format!(
                "{}: {:.1} calls a frame, {:.3} ms a frame, the longest {:.3} ms (about {:#x}, the region answered {:#x} bytes)",
                NAMES[i],
                sites[i][0] as f64 / frames,
                ms(sites[i][1]) / frames,
                ms(longest[0]),
                longest[1],
                longest[2],
            )
        })
        .collect();
    threads.sort_by_key(|t| std::cmp::Reverse(t.2));
    let by_thread: Vec<String> = threads
        .iter()
        .take(8)
        .map(|&(id, calls, ns, top)| {
            format!("thread {id}: {:.1} calls a frame, {:.3} ms a frame, most at {}", calls as f64 / frames, ms(ns) / frames, NAMES[top])
        })
        .collect();
    Some(format!(
        "{:.1} calls a frame, {:.3} ms a frame on {} threads; by place: {}; by thread: {}",
        all as f64 / frames,
        ms(sites.iter().map(|s| s[1]).sum()) / frames,
        threads.len(),
        by_site.join("; "),
        by_thread.join("; "),
    ))
}
