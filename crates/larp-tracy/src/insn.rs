//! larp-Tepes: the console instructions the loader's exception handler does in software,
//! counted (`LARP_PAR_INSN=1`; off: one relaxed load an exception).
//!
//! Why: on a host without `clzero` every zeroing loop of the title's is an exception. This
//! says how many a frame, the time inside the handler per thread (the kernel's dispatch of the
//! exception before the handler and its return after it are not in it: the loader times a
//! round trip of its own at the start, `larp_loader`'s `console_insn::round_trip`), the bytes
//! zeroed, and the instruction addresses that fault with their counts: whether the faults come
//! from a handful of places that could be rewritten into a jump to code that does not fault.
//!
//! The counts are taken inside an exception handler: no lock, no allocation.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// Whether the exceptions are counted (`LARP_PAR_INSN=1`).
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
    // (Asked first where the handlers are installed, outside any of them.)
    let is = std::env::var("LARP_PAR_INSN").is_ok_and(|v| v.trim() == "1");
    on.store(if is { 2 } else { 1 }, Relaxed);
    is
}

/// The most instruction addresses and threads counted each on its own; later ones share the
/// last slot.
const PLACES: usize = 256;
const THREADS: usize = 128;
/// The kinds of instruction counted each on its own: the loader's (`console_insn`'s `Op::kind`
/// bits, in their order), then its older path, then a fault at a zeroing loop that another
/// thread had replaced meanwhile, then a loop replaced at this fault.
pub const KIND_NAMES: [&str; 13] = [
    "clzero", "clzero loop", "rdpru", "rdpid", "monitorx", "mwaitx", "clwb", "extrq", "insertq", "replaced clwb", "older path",
    "loop replaced meanwhile", "loop replaced now",
];
pub const KIND_OLDER: usize = 10;
pub const KIND_LATE: usize = 11;
pub const KIND_PATCHED: usize = 12;

/// Per address: the address, exceptions, nanoseconds, bytes zeroed (since the last report).
static PLACE: [[AtomicU64; 4]; PLACES] = [const { [const { AtomicU64::new(0) }; 4] }; PLACES];
/// Addresses that found no slot of their own, ever.
static CROWDED: AtomicU64 = AtomicU64::new(0);
/// Per thread: exceptions, nanoseconds (since the last report); and its id.
static THREAD: [[AtomicU64; 2]; THREADS] = [const { [const { AtomicU64::new(0) }; 2] }; THREADS];
static THREAD_ID: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
static TAKEN: AtomicUsize = AtomicUsize::new(0);
/// Since the start: exceptions, nanoseconds.
static EVER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Since the last report: exceptions by kind ([`KIND_NAMES`]).
static KIND: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

thread_local! {
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

/// Before an illegal-instruction exception is looked at: the time, if they are counted.
#[inline]
pub fn begin() -> Option<Instant> {
    if on() { Some(Instant::now()) } else { None }
}

/// The exception [`begin`] gave `began` for was handled: the instruction at `rip` done in
/// software, `zeroed` bytes zeroed; `kind`: an index of [`KIND_NAMES`].
#[inline]
pub fn end(began: Option<Instant>, rip: u64, zeroed: u64, kind: usize) {
    if let Some(began) = began {
        ended(began, rip, zeroed, kind);
    }
}

#[cold]
fn ended(began: Instant, rip: u64, zeroed: u64, kind: usize) {
    let ns = began.elapsed().as_nanos() as u64;
    EVER[0].fetch_add(1, Relaxed);
    EVER[1].fetch_add(ns, Relaxed);
    if let Some(k) = KIND.get(kind) {
        k.fetch_add(1, Relaxed);
    }
    // The address's slot: looked for from a place its bits name, so that an address met late is
    // found as fast as one met early; the table full, the last slot is shared.
    let from = (rip.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize % PLACES;
    let mut place = PLACES - 1;
    let mut found = false;
    for step in 0..PLACES {
        let i = (from + step) % PLACES;
        let Some(slot) = PLACE.get(i) else { break };
        let at = slot[0].load(Relaxed);
        if at == rip || (at == 0 && slot[0].compare_exchange(0, rip, Relaxed, Relaxed).map_or_else(|now| now == rip, |_| true)) {
            place = i;
            found = true;
            break;
        }
    }
    if !found {
        CROWDED.fetch_add(1, Relaxed);
    }
    PLACE[place][1].fetch_add(1, Relaxed);
    PLACE[place][2].fetch_add(ns, Relaxed);
    PLACE[place][3].fetch_add(zeroed, Relaxed);
    let mut thread = MINE.try_with(Cell::get).unwrap_or(THREADS - 1);
    if thread == usize::MAX {
        thread = TAKEN.fetch_add(1, Relaxed).min(THREADS - 1);
        let _ = MINE.try_with(|m| m.set(thread));
        #[cfg(windows)]
        // SAFETY: no arguments.
        THREAD_ID[thread].store(unsafe { GetCurrentThreadId() }, Relaxed);
    }
    THREAD[thread][0].fetch_add(1, Relaxed);
    THREAD[thread][1].fetch_add(ns, Relaxed);
}

/// Since the start: exceptions handled and the nanoseconds inside the handler.
pub fn ever() -> (u64, u64) {
    (EVER[0].load(Relaxed), EVER[1].load(Relaxed))
}

/// Since the last report, over `frames` frames, as a line's text (`None`: not counted).
pub fn report(frames: f64) -> Option<String> {
    if !on() || frames <= 0.0 {
        return None;
    }
    // Per address: address, exceptions, ns, bytes.
    let mut places: Vec<[u64; 4]> = PLACE
        .iter()
        .map(|p| [p[0].load(Relaxed), p[1].swap(0, Relaxed), p[2].swap(0, Relaxed), p[3].swap(0, Relaxed)])
        .filter(|p| p[1] > 0)
        .collect();
    let known = PLACE.iter().filter(|p| p[0].load(Relaxed) != 0).count();
    let taken = TAKEN.load(Relaxed).min(THREADS);
    let mut threads: Vec<(u32, u64, u64)> = (0..taken)
        .map(|i| (THREAD_ID[i].load(Relaxed), THREAD[i][0].swap(0, Relaxed), THREAD[i][1].swap(0, Relaxed)))
        .filter(|t| t.1 > 0)
        .collect();
    let all: u64 = places.iter().map(|p| p[1]).sum();
    if all == 0 {
        return Some("no console instruction was done in software".to_owned());
    }
    let ns: u64 = places.iter().map(|p| p[2]).sum();
    let bytes: u64 = places.iter().map(|p| p[3]).sum();
    places.sort_by_key(|p| std::cmp::Reverse(p[1]));
    threads.sort_by_key(|t| std::cmp::Reverse(t.2));
    // The share of the exceptions the busiest places have.
    let top = |n: usize| 100.0 * places.iter().take(n).map(|p| p[1]).sum::<u64>() as f64 / all as f64;
    let by_place: Vec<String> = places
        .iter()
        .take(12)
        .map(|p| format!("{:#x} {:.1} ({:.3} ms, {:.0} KiB)", p[0], p[1] as f64 / frames, p[2] as f64 / 1e6 / frames, p[3] as f64 / 1024.0 / frames))
        .collect();
    let by_thread: Vec<String> =
        threads.iter().take(10).map(|t| format!("{} {:.1} ({:.3} ms)", t.0, t.1 as f64 / frames, t.2 as f64 / 1e6 / frames)).collect();
    let kinds: Vec<u64> = KIND.iter().map(|k| k.swap(0, Relaxed)).collect();
    let by_kind: Vec<String> = kinds
        .iter()
        .zip(KIND_NAMES)
        .filter(|(n, _)| **n > 0)
        .map(|(n, name)| format!("{name} {:.2}", *n as f64 / frames))
        .collect();
    Some(format!(
        "{:.1} exceptions a frame done in software (by kind, a frame: {}), {:.3} ms a frame inside the handler \
         ({:.2} us each; the kernel's dispatch and return are not in it) on {} threads, {:.2} MiB zeroed a frame; {} instruction \
         addresses in this window, {known} since the start ({} exceptions at addresses past the table's {PLACES}); the busiest 4 \
         addresses have {:.0} % of the exceptions, 8 have {:.0} %, 16 have {:.0} %; by address, exceptions a frame (ms inside, \
         zeroed): {}; by thread: {}",
        all as f64 / frames,
        by_kind.join(", "),
        ns as f64 / 1e6 / frames,
        ns as f64 / 1e3 / all as f64,
        threads.len(),
        bytes as f64 / 1048576.0 / frames,
        places.len(),
        CROWDED.load(Relaxed),
        top(4),
        top(8),
        top(16),
        by_place.join("; "),
        by_thread.join("; "),
    ))
}

/// The zeroing loops replaced in the title's code (`LARP_PATCH_CLZERO=1`, the loader's
/// `console_insn`): told here from inside the exception handler (no lock, no allocation, no
/// logging there) and said by the report's thread.
const LOOPS: usize = 512;
/// Why a loop was not replaced, by the number the loader gives.
pub const REFUSALS: [&str; 8] = [
    "",
    "the loop is not in the twelve-byte form (clzero / add rax, 40h / cmp rax, register / jb)",
    "the limit is the stack pointer",
    "the five bytes cross a 16-byte word (or an 8-byte word on a processor without cmpxchg16b)",
    "no room for the stub within 2 GB of the loop",
    "the table of replaced loops is full",
    "the code's page could not be made writable",
    "the bytes changed while they were being replaced",
];
/// Replaced: the loop's address and its stub's. Appended by the one thread replacing.
static LOOP: [[AtomicU64; 2]; LOOPS] = [const { [const { AtomicU64::new(0) }; 2] }; LOOPS];
static LOOP_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Refused: the loop's address and the reason's number.
static REFUSED: [[AtomicU64; 2]; 64] = [const { [const { AtomicU64::new(0) }; 2] }; 64];
static REFUSED_COUNT: AtomicUsize = AtomicUsize::new(0);
/// How many of each the report has said.
static SAID: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// Since the start: faults at a loop replaced meanwhile; iterations done through a fault of the
/// line's own (a line that may not be written, with the replacing on).
static LOOP_LATE: AtomicU64 = AtomicU64::new(0);
static LOOP_THROUGH: AtomicU64 = AtomicU64::new(0);

/// A loop at `at` was replaced by a jump to `stub`. Called by the one thread replacing (the
/// loader's flag), so the append needs no more than its two stores, the count last.
pub fn loop_replaced(at: u64, stub: u64) -> bool {
    let n = LOOP_COUNT.load(Relaxed);
    let Some(slot) = LOOP.get(n) else { return false };
    slot[1].store(stub, Relaxed);
    slot[0].store(at, Relaxed);
    LOOP_COUNT.store(n + 1, std::sync::atomic::Ordering::Release);
    true
}

/// Whether there is room to note one more replaced loop.
pub fn loop_room() -> bool {
    LOOP_COUNT.load(Relaxed) < LOOPS
}

/// Whether the loop at `at` was replaced.
pub fn loop_is_replaced(at: u64) -> bool {
    let n = LOOP_COUNT.load(std::sync::atomic::Ordering::Acquire).min(LOOPS);
    LOOP.iter().take(n).any(|l| l[0].load(Relaxed) == at)
}

/// The loop at `at` is not replaced, for the reason of this number ([`REFUSALS`]). Any thread:
/// a slot is claimed by its address.
pub fn loop_refused(at: u64, reason: u64) {
    for slot in &REFUSED {
        let now = slot[0].load(Relaxed);
        if now == at {
            return;
        }
        if now == 0 && slot[0].compare_exchange(0, at, Relaxed, Relaxed).map_or_else(|n| n == at, |_| true) {
            slot[1].store(reason, Relaxed);
            REFUSED_COUNT.fetch_add(1, Relaxed);
            return;
        }
    }
}

/// Whether the loop at `at` was refused before. With the table of refusals full every further
/// loop counts as refused (it is not known, and asking again at each of its faults costs).
pub fn loop_is_refused(at: u64) -> bool {
    REFUSED.iter().all(|l| l[0].load(Relaxed) != 0) || REFUSED.iter().any(|l| l[0].load(Relaxed) == at)
}

/// A thread faulted at a loop replaced meanwhile and goes on at the jump.
pub fn loop_late() {
    LOOP_LATE.fetch_add(1, Relaxed);
}

/// One iteration was done through the line's own fault.
pub fn loop_through() {
    LOOP_THROUGH.fetch_add(1, Relaxed);
}

/// The replaced and refused loops as a line's text (`None`: none of either yet). Those not said
/// before are listed with their addresses.
pub fn loops_report() -> Option<String> {
    let replaced = LOOP_COUNT.load(std::sync::atomic::Ordering::Acquire).min(LOOPS);
    let refused = REFUSED_COUNT.load(Relaxed).min(REFUSED.len());
    if replaced == 0 && refused == 0 {
        return None;
    }
    let said = [SAID[0].swap(replaced, Relaxed), SAID[1].swap(refused, Relaxed)];
    let new: Vec<String> = LOOP
        .iter()
        .take(replaced)
        .skip(said[0])
        .take(24)
        .map(|l| format!("{:#x} (stub {:#x})", l[0].load(Relaxed), l[1].load(Relaxed)))
        .collect();
    let no: Vec<String> = REFUSED
        .iter()
        .filter(|l| l[0].load(Relaxed) != 0)
        .skip(said[1])
        .take(24)
        .map(|l| format!("{:#x}: {}", l[0].load(Relaxed), REFUSALS.get(l[1].load(Relaxed) as usize).copied().unwrap_or("?")))
        .collect();
    Some(format!(
        "{replaced} zeroing loops replaced in the title's code since the start (each ran into one exception, none after), {refused} \
         refused (those go on as before); {} faults at a loop replaced meanwhile, {} iterations through a line's own fault; newly \
         replaced: {}; newly refused: {}",
        LOOP_LATE.load(Relaxed),
        LOOP_THROUGH.load(Relaxed),
        if new.is_empty() { "none".to_owned() } else { new.join(", ") },
        if no.is_empty() { "none".to_owned() } else { no.join("; ") },
    ))
}
