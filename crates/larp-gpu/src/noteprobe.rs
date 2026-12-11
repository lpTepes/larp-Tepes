//! larp-Tepes, stage 0: a probe for taking list translation off the title's
//! recording threads (`LARP_NOTE_PROBE=1`, off by default). It changes
//! nothing of what is recorded or sent.
//!
//! What it measures, per title list from its reset to its close and summed
//! with the frame line:
//!
//! - the list's calls, its draw-class calls (draws, dispatches, indirect
//!   executes, mesh dispatches) and the bytes a note of each call would
//!   take (the call's arguments and what they point to, as
//!   `crate::defer` writes them down);
//! - the time the thread spent inside the layer's methods of the list
//!   that do the translation (draws, dispatches, indirect executes,
//!   barriers, targets, clears, copies, reset, close): what a worker would
//!   have to do for the list. Setters are counted, not timed;
//! - on one list in [`SAMPLE`]: every range of title memory the
//!   translation read at the call (table records, layout words, slot
//!   records), with a hash. When the title executes the list the ranges are
//!   hashed again: a difference is bytes a translation deferred until then
//!   would have read otherwise than the call did. A 32-byte record is
//!   hashed as its title part (bytes 0..12) and the layer's own part
//!   (12..32, `crate::descriptor` `Record`) apart.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

/// One list in this many has its reads logged.
const SAMPLE: u64 = 8;

/// The kinds of a logged read.
pub(crate) const TABLE_TITLE: u8 = 0;
pub(crate) const TABLE_LAYER: u8 = 1;
pub(crate) const LAYOUT: u8 = 2;
pub(crate) const RECORD_TITLE: u8 = 3;
pub(crate) const RECORD_LAYER: u8 = 4;
pub(crate) const TARGET_VIEW: u8 = 5;
const KINDS: usize = 6;
const KIND_NAMES: [&str; KINDS] = [
    "table record, title words",
    "table record, layer words",
    "layout words",
    "slot record, title words",
    "slot record, layer words",
    "target or depth view record",
];

static ON: AtomicU8 = AtomicU8::new(0);

/// Whether the probe is on.
#[inline]
pub(crate) fn on() -> bool {
    match ON.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var("LARP_NOTE_PROBE").is_ok_and(|v| v.trim() == "1");
            ON.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            if on {
                tracing::info!("note probe: on (LARP_NOTE_PROBE=1); one list in {SAMPLE} has its reads of title memory logged");
            }
            on
        }
    }
}

struct Read {
    at: usize,
    len: u16,
    kind: u8,
    hash: u64,
}

struct Probe {
    list: usize,
    calls: u32,
    draws: u32,
    bytes: u64,
    ns: u64,
    began: std::time::Instant,
    log: Option<Vec<Read>>,
}

thread_local! {
    /// The lists this thread records.
    static OPEN: RefCell<Vec<Probe>> = const { RefCell::new(Vec::new()) };
    /// Inside a timed call of a list whose reads are logged: its place in
    /// [`OPEN`] plus one.
    static LOGGING: Cell<usize> = const { Cell::new(0) };
}

/// Lists begun, for the sampling.
static BEGUN: AtomicU64 = AtomicU64::new(0);

fn probe(open: &mut Vec<Probe>, list: usize) -> usize {
    if let Some(i) = open.iter().position(|p| p.list == list) {
        return i;
    }
    if open.len() >= 16 {
        open.remove(0);
    }
    let sampled = BEGUN.fetch_add(1, Ordering::Relaxed).is_multiple_of(SAMPLE);
    open.push(Probe {
        list,
        calls: 0,
        draws: 0,
        bytes: 0,
        ns: 0,
        began: std::time::Instant::now(),
        log: sampled.then(Vec::new),
    });
    open.len() - 1
}

/// The list is reset: what was counted for it without a close goes.
pub(crate) fn begin(list: usize) {
    OPEN.with(|o| o.borrow_mut().retain(|p| p.list != list));
}

/// A call of `list` whose note would take `bytes`, not timed.
#[inline]
pub(crate) fn call(list: usize, bytes: usize) {
    if !on() {
        return;
    }
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let i = probe(&mut o, list);
        o[i].calls += 1;
        o[i].bytes += bytes as u64;
    });
}

/// A timed call ([`timed`]) until it is dropped.
pub(crate) struct Timed {
    list: usize,
    since: std::time::Instant,
    logging: usize,
}

/// A call of `list` whose note would take `bytes`, timed until the value
/// is dropped; `draw`: a draw-class call. None with the probe off.
#[inline]
pub(crate) fn timed(list: usize, bytes: usize, draw: bool) -> Option<Timed> {
    if !on() {
        return None;
    }
    let logging = LOGGING.get();
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let i = probe(&mut o, list);
        o[i].calls += 1;
        o[i].draws += u32::from(draw);
        o[i].bytes += bytes as u64;
        LOGGING.set(if o[i].log.is_some() { i + 1 } else { 0 });
    });
    Some(Timed { list, since: std::time::Instant::now(), logging })
}

impl Drop for Timed {
    fn drop(&mut self) {
        let ns = self.since.elapsed().as_nanos() as u64;
        LOGGING.set(self.logging);
        OPEN.with(|o| {
            if let Some(p) = o.borrow_mut().iter_mut().find(|p| p.list == self.list) {
                p.ns += ns;
            }
        });
    }
}

fn hash(at: usize, len: usize) -> u64 {
    // SAFETY: the caller's range, readable (it was just read, or checked).
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The translation reads `len` bytes of title memory at `at` now.
#[inline]
pub(crate) fn read(kind: u8, at: usize, len: usize) {
    let logging = LOGGING.get();
    if logging == 0 {
        return;
    }
    OPEN.with(|o| {
        if let Some(log) = o.borrow_mut().get_mut(logging - 1).and_then(|p| p.log.as_mut())
            && log.len() < 200_000
        {
            log.push(Read { at, len: len as u16, kind, hash: hash(at, len) });
        }
    });
}

/// The translation reads a 32-byte record at `at` now (`table`: through a
/// table's entry; otherwise a slot the bind names itself).
#[inline]
pub(crate) fn read_record(table: bool, at: usize, len: usize) {
    if LOGGING.get() == 0 {
        return;
    }
    let (title, layer) = if table { (TABLE_TITLE, TABLE_LAYER) } else { (RECORD_TITLE, RECORD_LAYER) };
    read(title, at, len.min(12));
    if len > 12 {
        read(layer, at + 12, len - 12);
    }
}

const CALL_BUCKETS: [u32; 7] = [16, 64, 128, 256, 512, 1024, u32::MAX];
const MS_BUCKETS: [f64; 7] = [0.25, 0.5, 1.0, 2.0, 3.0, 5.0, f64::MAX];

#[derive(Default)]
struct Sums {
    lists: u64,
    calls: u64,
    draws: u64,
    bytes: u64,
    ns: u64,
    span_ns: u64,
    by_calls: [u64; 7],
    by_ms: [u64; 7],
    /// The list with the longest translation: ms, calls, draws, span ms.
    longest: (f64, u32, u32, f64),
    most_calls: u32,
    /// Logged lists closed, executed; ranges and bytes hashed again; per
    /// kind ranges compared and ranges that differed; ranges not readable.
    logged: u64,
    executed: u64,
    again: [u64; KINDS],
    differed: [u64; KINDS],
    gone: u64,
    /// ms from a logged list's close to its execute: sum and most.
    waited_ns: u64,
    waited_most: u64,
    /// Examples of differences, a few.
    said: u64,
}

static SUMS: Mutex<Option<Sums>> = Mutex::new(None);
/// Logged lists closed and not yet executed: the list, its log, when closed.
static LOGS: Mutex<Vec<(usize, Vec<Read>, std::time::Instant)>> = Mutex::new(Vec::new());

fn sums() -> std::sync::MutexGuard<'static, Option<Sums>> {
    SUMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The list is closed: its counts join the sums, its log waits for its
/// execute.
pub(crate) fn end(list: usize) {
    let Some(p) = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.iter().position(|p| p.list == list).map(|i| o.remove(i))
    }) else {
        return;
    };
    LOGGING.set(0);
    let ms = p.ns as f64 / 1e6;
    let span = p.began.elapsed();
    {
        let mut sums = sums();
        let s = sums.get_or_insert_with(Sums::default);
        s.lists += 1;
        s.calls += u64::from(p.calls);
        s.draws += u64::from(p.draws);
        s.bytes += p.bytes;
        s.ns += p.ns;
        s.span_ns += span.as_nanos() as u64;
        s.by_calls[CALL_BUCKETS.iter().position(|&b| p.calls <= b).unwrap_or(6)] += 1;
        s.by_ms[MS_BUCKETS.iter().position(|&b| ms < b).unwrap_or(6)] += 1;
        if ms > s.longest.0 {
            s.longest = (ms, p.calls, p.draws, span.as_secs_f64() * 1e3);
        }
        s.most_calls = s.most_calls.max(p.calls);
        s.logged += u64::from(p.log.is_some());
    }
    if let Some(log) = p.log {
        let mut logs = LOGS.lock().unwrap_or_else(|e| e.into_inner());
        logs.retain(|l| l.0 != list);
        if logs.len() < 4096 {
            logs.push((list, log, std::time::Instant::now()));
        }
    }
}

/// `MEMORY_BASIC_INFORMATION` (the `windows` crate's memory module is not
/// among this crate's features).
#[repr(C)]
#[derive(Default)]
struct Region {
    base: usize,
    allocation_base: usize,
    allocation_protect: u32,
    partition: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualQuery(address: *const std::ffi::c_void, info: *mut Region, len: usize) -> usize;
}

/// Whether `[at, at + len)` is committed memory that can be read.
fn readable(at: usize, len: usize, known: &mut (usize, usize)) -> bool {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_GUARD: u32 = 0x100;
    if at >= known.0 && at + len <= known.1 {
        return true;
    }
    let mut info = Region::default();
    // SAFETY: a query of an address, into our own structure.
    let vq = larp_tracy::vq::begin();
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<Region>()) };
    larp_tracy::vq::end(vq, larp_tracy::vq::NOTEPROBE, at as usize, 0);
    if got == 0 || info.state != MEM_COMMIT || info.protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || info.protect == 0 {
        return false;
    }
    *known = (info.base, info.base + info.region_size);
    at + len <= known.1
}

/// The title executes `lists`: the logged ones' ranges are hashed again.
pub(crate) fn executed(lists: &[crate::object::This]) {
    if !on() {
        return;
    }
    let mut taken = Vec::new();
    {
        let mut logs = LOGS.lock().unwrap_or_else(|e| e.into_inner());
        if logs.is_empty() {
            return;
        }
        for &l in lists {
            if let Some(i) = logs.iter().position(|x| x.0 == l as usize) {
                taken.push(logs.swap_remove(i));
            }
        }
    }
    if taken.is_empty() {
        return;
    }
    let mut again = [0u64; KINDS];
    let mut differed = [0u64; KINDS];
    let mut gone = 0;
    let mut examples = Vec::new();
    let mut waited = (0u64, 0u64);
    let mut known = (0, 0);
    for (list, log, closed) in &taken {
        let w = closed.elapsed().as_nanos() as u64;
        waited = (waited.0 + w, waited.1.max(w));
        for r in log {
            if !readable(r.at, r.len as usize, &mut known) {
                gone += 1;
                continue;
            }
            let k = r.kind as usize;
            again[k] += 1;
            if hash(r.at, r.len as usize) != r.hash {
                differed[k] += 1;
                if examples.len() < 2 {
                    examples.push((*list, r.at, r.len, k, log.len()));
                }
            }
        }
    }
    let mut sums = sums();
    let s = sums.get_or_insert_with(Sums::default);
    s.executed += taken.len() as u64;
    for k in 0..KINDS {
        s.again[k] += again[k];
        s.differed[k] += differed[k];
    }
    s.gone += gone;
    s.waited_ns += waited.0;
    s.waited_most = s.waited_most.max(waited.1);
    for (list, at, len, k, n) in examples {
        if s.said < 40 {
            s.said += 1;
            tracing::info!(
                "note probe: list {list:#x}: {len} bytes at {at:#x} ({}) differ at the execute from what the call read \
                 (the list logged {n} reads)",
                KIND_NAMES[k]
            );
        }
    }
}

/// With the frame line: the sums since the last, over `frames` frames.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let Some(s) = sums().take() else {
        return;
    };
    if s.lists == 0 || frames <= 0.0 {
        return;
    }
    let lists = s.lists as f64;
    tracing::info!(
        "note probe: a frame: {:.1} lists, {:.0} calls ({:.0} draw-class), note {:.1} KiB ({:.1} B a call, {:.0} B a \
         draw-class call with its setters); translation {:.2} ms summed ({:.3} ms a list; the lists' reset-to-close \
         spans {:.2} ms summed); lists by calls <=16/64/128/256/512/1024/more: {:?} (most {}); by translation ms \
         <0.25/0.5/1/2/3/5/more: {:?}; longest translation of a list {:.2} ms ({} calls, {} draw-class, {:.2} ms from \
         reset to close)",
        lists / frames,
        s.calls as f64 / frames,
        s.draws as f64 / frames,
        s.bytes as f64 / frames / 1024.0,
        s.bytes as f64 / s.calls.max(1) as f64,
        s.bytes as f64 / s.draws.max(1) as f64,
        s.ns as f64 / 1e6 / frames,
        s.ns as f64 / 1e6 / lists,
        s.span_ns as f64 / 1e6 / frames,
        s.by_calls.map(|n| (n as f64 / frames * 10.0).round() / 10.0),
        s.most_calls,
        s.by_ms.map(|n| (n as f64 / frames * 10.0).round() / 10.0),
        s.longest.0,
        s.longest.1,
        s.longest.2,
        s.longest.3,
    );
    let per_kind: Vec<String> = (0..KINDS)
        .map(|k| format!("{}: {} of {}", KIND_NAMES[k], s.differed[k], s.again[k]))
        .collect();
    tracing::info!(
        "note probe: late reads: {} lists logged, {} executed; ranges that differ at the execute from the call's read: \
         {}; not readable any more {}; from close to execute {:.2} ms on average, {:.2} at most",
        s.logged,
        s.executed,
        per_kind.join("; "),
        s.gone,
        s.waited_ns as f64 / 1e6 / s.executed.max(1) as f64,
        s.waited_most as f64 / 1e6,
    );
}
