//! The title's waits and signals on the host's synchronisation objects, for
//! the frame chain panel (`larp_gpu::overlay::chain`, F6): with
//! `LARP_FRAME_CHAIN=1` or `LARP_CHAIN_PANEL=1` at the start, the title's
//! imports of them are bound to wrappers here ([`bound`]), which call the
//! host's function and, while the panel shows, note the wait (its start,
//! its end, the object it ended on) or the signal on the calling thread.
//! Without the switch the imports are the host's, as before.
//!
//! Locks are noted only where they must wait: a critical section or an
//! exclusive slim lock is tried first, and only a try that fails is a wait
//! (a critical section's with the thread that held it); a slim lock's
//! release is a signal only when its word says a thread waits for it. A
//! runtime mutex (`_Mtx_lock`) is a wait when it took 20 microseconds or
//! more, with nothing to say who let it go.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use larp_gpu::overlay::chain::{self, signal_kind as sk, wait_kind as wk};

/// The host's functions the wrappers call, by [`F`].
static REAL: [AtomicUsize; F::COUNT] = [const { AtomicUsize::new(0) }; F::COUNT];

#[derive(Clone, Copy)]
#[repr(usize)]
enum F {
    WaitOne,
    WaitOneEx,
    WaitMany,
    WaitManyEx,
    SleepCvSrw,
    SleepCvCs,
    WakeCv,
    WakeAllCv,
    SetEvent,
    ReleaseSemaphore,
    ReleaseMutex,
    EnterCs,
    AcquireSrw,
    ReleaseSrw,
    WaitOnAddress,
    WakeAddressSingle,
    WakeAddressAll,
    MtxLock,
}

impl F {
    const COUNT: usize = F::MtxLock as usize + 1;
}

const F_NAMES: [&str; F::COUNT] = [
    "WaitForSingleObject",
    "WaitForSingleObjectEx",
    "WaitForMultipleObjects",
    "WaitForMultipleObjectsEx",
    "SleepConditionVariableSRW",
    "SleepConditionVariableCS",
    "WakeConditionVariable",
    "WakeAllConditionVariable",
    "SetEvent",
    "ReleaseSemaphore",
    "ReleaseMutex",
    "EnterCriticalSection",
    "AcquireSRWLockExclusive",
    "ReleaseSRWLockExclusive",
    "WaitOnAddress",
    "WakeByAddressSingle",
    "WakeByAddressAll",
    "_Mtx_lock",
];

/// bandaid (`LARP_SYNC_COUNT=1`, a measuring switch): the title's synchronisation imports are
/// wrapped (as for the chain panel) and counted: per function and the calling thread's role (resets lists,
/// executes or presents, other), calls, those that returned within 5 microseconds and those that took longer,
/// and the time inside; the objects most waited on or signalled. One line every five seconds.
fn counting() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SYNC_COUNT").is_ok_and(|v| v.trim() == "1");
        if on {
            start_report();
            tracing::info!("larp-Tepes synchronisation counts (LARP_SYNC_COUNT=1): the title's waits and signals are counted");
        }
        on
    })
}

fn start_report() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("larp-sync-count".into()).spawn(count_report);
    });
}

// ---- bandaid `LARP_SYNC=spin[:<us>]` (off by default)
//
// A title thread about to block in `WaitForSingleObject(Ex)` on an event or semaphore the title signals (one this
// module has seen `SetEvent` / `ReleaseSemaphore` on) first watches, for at most `<us>` microseconds (20 by default),
// a counter of the signals sent to that handle; then it makes the host's wait as asked, which returns at once if the
// signal came meanwhile. The host's wait decides every outcome, so the semantics are the host's (a signal another
// waiter takes leaves this one blocking as before); the watch only spares the sleep and the wake when the signal is
// a few microseconds away. It is not done on the host's slower cores (`placement::slow_processors`), for a wait of
// no time, or on a handle whose recent waits lasted much longer than the watch (a running average per handle,
// let down a little at each skipped watch so that a handle gets watched again).

/// Signals sent per handle slot (`SetEvent`, `ReleaseSemaphore`); a slot never signalled is 0.
const SLOTS: usize = 1 << 14;
static SIGNALS: [std::sync::atomic::AtomicU32; SLOTS] = [const { std::sync::atomic::AtomicU32::new(0) }; SLOTS];
/// Per handle slot: the recent waits' length, microseconds (running average, 1/8 weight).
static RECENT_US: [std::sync::atomic::AtomicU32; SLOTS] = [const { std::sync::atomic::AtomicU32::new(0) }; SLOTS];
/// Per handle slot: the performance counter at its last signal (for the counts' wake latency).
static LAST_SIGNAL: [std::sync::atomic::AtomicU64; SLOTS] = [const { std::sync::atomic::AtomicU64::new(0) }; SLOTS];

#[inline]
fn slot_of(h: *mut c_void) -> usize {
    ((h as usize) >> 2) & (SLOTS - 1)
}

/// The watch's limit in microseconds (0: off).
fn spin_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let v = std::env::var("LARP_SYNC").unwrap_or_default();
        let v = v.trim();
        let us = match v.strip_prefix("spin") {
            Some("") => 20,
            Some(rest) => rest.trim_start_matches(':').parse::<u32>().unwrap_or(20).clamp(1, 500),
            None => 0,
        };
        if us > 0 {
            start_report();
            tracing::info!(
                us,
                slow = format_args!("{:#x}", super::placement::slow_processors()),
                "larp-Tepes synchronisation (LARP_SYNC=spin): a title wait on an event or semaphore the title signals \
                 watches its signals for at most this long before the host's wait (not on the slower cores)"
            );
        }
        us
    })
}

/// Spin counts: watches, signals caught in them, watches that ran out, waits not watched (long lately, a slower
/// core), ticks spent watching.
static SPIN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// A signal was sent to `h` (after the host's call).
#[inline]
fn signalled(h: *mut c_void) {
    use std::sync::atomic::Ordering::{Relaxed, Release};
    if spin_limit() == 0 && !counting() {
        return;
    }
    let s = slot_of(h);
    SIGNALS[s].fetch_add(1, Release);
    if counting() {
        LAST_SIGNAL[s].store(chain::now(), Relaxed);
    }
}

/// Before the host's wait on `h` for `ms`: the watch, where it is worth it. Returns the counter at the wait's start.
#[inline]
fn watch(h: *mut c_void, ms: u32) -> u64 {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    let t0 = chain::now();
    let limit = spin_limit();
    if limit == 0 || ms == 0 {
        return t0;
    }
    let s = slot_of(h);
    let before = SIGNALS[s].load(Acquire);
    if before == 0 {
        return t0;
    }
    let recent = RECENT_US[s].load(Relaxed);
    let slow = super::placement::slow_processors();
    // SAFETY: plain query.
    let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() };
    if recent > 4 * limit || (cpu < 64 && slow & (1u64 << cpu) != 0) {
        // (let down so that the handle is watched again some time)
        RECENT_US[s].store(recent - recent / 16, Relaxed);
        SPIN[3].fetch_add(1, Relaxed);
        return t0;
    }
    SPIN[0].fetch_add(1, Relaxed);
    let end = t0 + u64::from(limit) * chain::frequency() / 1_000_000;
    loop {
        for _ in 0..16 {
            std::hint::spin_loop();
        }
        if SIGNALS[s].load(Acquire) != before {
            SPIN[1].fetch_add(1, Relaxed);
            break;
        }
        if chain::now() >= end {
            SPIN[2].fetch_add(1, Relaxed);
            break;
        }
    }
    SPIN[4].fetch_add(chain::now().saturating_sub(t0), Relaxed);
    t0
}

/// After the host's wait on `h` that began at `t0`: the handle's recent length, and the counts' wake latency.
#[inline]
fn waited(h: *mut c_void, t0: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if spin_limit() == 0 && !counting() {
        return;
    }
    let now = chain::now();
    let f = chain::frequency();
    let us = (now.saturating_sub(t0) * 1_000_000 / f).min(1 << 20) as u32;
    let s = slot_of(h);
    let recent = RECENT_US[s].load(Relaxed);
    RECENT_US[s].store(recent - recent / 8 + us / 8, Relaxed);
    if counting() && SIGNALS[s].load(Relaxed) != 0 {
        WAIT_US[bucket(u64::from(us))].fetch_add(1, Relaxed);
        let at = LAST_SIGNAL[s].load(Relaxed);
        if at > t0 && us >= 5 {
            WAKE_US[bucket(now.saturating_sub(at) * 1_000_000 / f)].fetch_add(1, Relaxed);
        }
    }
}

/// Microsecond buckets: under 5, 20, 50, 200, 1000, longer.
const BUCKETS: [u64; 5] = [5, 20, 50, 200, 1000];
fn bucket(us: u64) -> usize {
    BUCKETS.iter().position(|&b| us < b).unwrap_or(BUCKETS.len())
}
/// The single-object waits on signalled handles by their length, and those that blocked by the time from the
/// handle's last signal to the wait's return (wake to running).
static WAIT_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
static WAKE_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Per function, per role (0 other, 1 resets lists, 2 executes or presents): calls, quick, slow, ticks inside.
static COUNTS: [[[std::sync::atomic::AtomicU64; 4]; 3]; F::COUNT] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 4] }; 3] }; F::COUNT];
/// Per (function, object): calls, slow ones, ticks inside.
static OBJECTS: std::sync::Mutex<Option<std::collections::HashMap<(usize, u64), [u64; 3]>>> = std::sync::Mutex::new(None);

#[inline]
fn role_index() -> usize {
    let r = larp_gpu::thread_role();
    if r & 2 != 0 {
        2
    } else if r & 1 != 0 {
        1
    } else {
        0
    }
}

/// Counts a call of `f` on `object` that took `ticks`.
fn note_call(f: F, object: u64, ticks: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let slow = ticks * 1_000_000 >= 5 * chain::frequency();
    let c = &COUNTS[f as usize][role_index()];
    c[0].fetch_add(1, Relaxed);
    c[if slow { 2 } else { 1 }].fetch_add(1, Relaxed);
    c[3].fetch_add(ticks, Relaxed);
    if object != 0 {
        let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        let e = objects.get_or_insert_with(Default::default).entry((f as usize, object)).or_default();
        e[0] += 1;
        e[1] += u64::from(slow);
        e[2] += ticks;
    }
}

/// Runs `call` (the host's `f` on `object`), counted when counting.
#[inline]
fn counted<R>(f: F, object: u64, call: impl FnOnce() -> R) -> R {
    if !counting() {
        return call();
    }
    let t0 = chain::now();
    let r = call();
    note_call(f, object, chain::now().saturating_sub(t0));
    r
}

/// The counting thread: one line every five seconds, per frame.
fn count_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let mut frames_before = larp_gpu::frame::current();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let now = larp_gpu::frame::current();
        let frames = now.saturating_sub(frames_before) as f64;
        frames_before = now;
        let ms = |ticks: u64| ticks as f64 * 1000.0 / chain::frequency() as f64;
        let mut parts = Vec::new();
        for (i, per_role) in COUNTS.iter().enumerate() {
            let v: Vec<[u64; 4]> = per_role.iter().map(|c| std::array::from_fn(|k| c[k].swap(0, Relaxed))).collect();
            let calls: u64 = v.iter().map(|c| c[0]).sum();
            if calls == 0 || frames < 1.0 {
                continue;
            }
            let sum = |k: usize| v.iter().map(|c| c[k]).sum::<u64>();
            parts.push(format!(
                "{} {:.1} (resets lists {:.1}, submits {:.1}, other {:.1}; under 5 us {:.1}, longer {:.1}; {:.2} ms inside: \
                 {:.2} / {:.2} / {:.2})",
                F_NAMES[i],
                calls as f64 / frames,
                v[1][0] as f64 / frames,
                v[2][0] as f64 / frames,
                v[0][0] as f64 / frames,
                sum(1) as f64 / frames,
                sum(2) as f64 / frames,
                ms(sum(3)) / frames,
                ms(v[1][3]) / frames,
                ms(v[2][3]) / frames,
                ms(v[0][3]) / frames,
            ));
        }
        let mut objects: Vec<((usize, u64), [u64; 3])> =
            OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().map(|m| m.into_iter().collect()).unwrap_or_default();
        if frames < 1.0 {
            continue;
        }
        objects.sort_by_key(|o| std::cmp::Reverse(o.1[0]));
        let top: Vec<String> = objects
            .iter()
            .take(16)
            .map(|((f, o), [n, slow, t])| {
                format!("{} {o:#x} {:.1} ({:.1} longer, {:.2} ms)", F_NAMES[*f], *n as f64 / frames, *slow as f64 / frames, ms(*t) / frames)
            })
            .collect();
        if counting() {
            let hist = |h: &[std::sync::atomic::AtomicU64; 6]| {
                h.iter().map(|b| format!("{:.1}", b.swap(0, Relaxed) as f64 / frames)).collect::<Vec<_>>().join(" ")
            };
            tracing::info!(
                "larp-Tepes synchronisation (LARP_SYNC_COUNT=1), the title's calls a frame over {frames:.0} frames: {}; the \
                 objects called on most: {}; single-object waits on signalled handles by length (us: <5 <20 <50 <200 \
                 <1000 more): {}; of those that blocked, from the handle's last signal to the wait's return: {}",
                parts.join("; "),
                top.join("; "),
                hist(&WAIT_US),
                hist(&WAKE_US),
            );
        }
        if spin_limit() > 0 {
            let v: Vec<f64> = SPIN.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
            tracing::info!(
                "larp-Tepes synchronisation (LARP_SYNC=spin:{}), a frame: {:.1} waits watched, {:.1} signals caught in the \
                 watch, {:.1} watches ran out, {:.1} waits not watched (long lately, or a slower core); {:.2} ms watching",
                spin_limit(),
                v[0],
                v[1],
                v[2],
                v[3],
                v[4] * 1000.0 / chain::frequency() as f64,
            );
        }
    }
}

/// The host's function `f`, as type `T` (a function pointer).
fn real<T: Copy>(f: F) -> T {
    let a = REAL[f as usize].load(Relaxed);
    // SAFETY: stored by `bound` from the host's export of that name, whose
    // type `T` is.
    unsafe { std::mem::transmute_copy(&a) }
}

/// What the title's import `name` (of `dll`) is bound to when the host's
/// `address` answers it: a wrapper here while the chain is installed, else
/// `address`.
pub(crate) fn bound(dll: &str, name: &str, address: usize) -> usize {
    if !chain::installed() && !counting() && spin_limit() == 0 {
        return address;
    }
    let (f, wrapper) = match name {
        "WaitForSingleObject" => (F::WaitOne, WaitForSingleObject as *const () as usize),
        "WaitForSingleObjectEx" => (F::WaitOneEx, WaitForSingleObjectEx as *const () as usize),
        "WaitForMultipleObjects" => (F::WaitMany, WaitForMultipleObjects as *const () as usize),
        "WaitForMultipleObjectsEx" => (F::WaitManyEx, WaitForMultipleObjectsEx as *const () as usize),
        "SleepConditionVariableSRW" => (F::SleepCvSrw, SleepConditionVariableSRW as *const () as usize),
        "SleepConditionVariableCS" => (F::SleepCvCs, SleepConditionVariableCS as *const () as usize),
        "WakeConditionVariable" => (F::WakeCv, WakeConditionVariable as *const () as usize),
        "WakeAllConditionVariable" => (F::WakeAllCv, WakeAllConditionVariable as *const () as usize),
        "SetEvent" => (F::SetEvent, SetEvent as *const () as usize),
        "ReleaseSemaphore" => (F::ReleaseSemaphore, ReleaseSemaphore as *const () as usize),
        "ReleaseMutex" => (F::ReleaseMutex, ReleaseMutex as *const () as usize),
        "EnterCriticalSection" => (F::EnterCs, EnterCriticalSection as *const () as usize),
        "AcquireSRWLockExclusive" => (F::AcquireSrw, AcquireSRWLockExclusive as *const () as usize),
        "ReleaseSRWLockExclusive" => (F::ReleaseSrw, ReleaseSRWLockExclusive as *const () as usize),
        "WaitOnAddress" => (F::WaitOnAddress, WaitOnAddress as *const () as usize),
        "WakeByAddressSingle" => (F::WakeAddressSingle, WakeByAddressSingle as *const () as usize),
        "WakeByAddressAll" => (F::WakeAddressAll, WakeByAddressAll as *const () as usize),
        "_Mtx_lock" => (F::MtxLock, _Mtx_lock as *const () as usize),
        _ => return address,
    };
    // The same function under several DLLs' names (KERNEL32's forwards to
    // the API sets'): the first answer is called for all.
    let _ = REAL[f as usize].compare_exchange(0, address, Relaxed, Relaxed);
    tracing::debug!(dll, name, "frame chain: the title's import wrapped");
    wrapper
}

const WAIT_OBJECT_0: u32 = 0;
const WAIT_ABANDONED_0: u32 = 0x80;

/// The first handle of a multiple wait (0: none), for the counts.
fn first_handle(count: u32, handles: *const *mut c_void) -> u64 {
    if count == 0 || handles.is_null() {
        return 0;
    }
    // SAFETY: the title's array of `count` handles.
    unsafe { *handles as u64 }
}

/// The object a multiple wait ended on (0: none).
fn ended_on(result: u32, count: u32, handles: *const *mut c_void) -> u64 {
    let i = if result < count { Some(result) } else { result.checked_sub(WAIT_ABANDONED_0).filter(|&i| i < count) };
    match i {
        // SAFETY: the title's array of `count` handles.
        Some(i) if !handles.is_null() => unsafe { *handles.add(i as usize) as u64 },
        _ => 0,
    }
}

extern "system" fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32 {
    let f: extern "system" fn(*mut c_void, u32) -> u32 = real(F::WaitOne);
    if !chain::on() {
        let t0 = watch(h, ms);
        let r = counted(F::WaitOne, h as u64, || f(h, ms));
        waited(h, t0);
        return r;
    }
    let t0 = chain::now();
    let r = f(h, ms);
    chain::wait(t0, if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED_0 { h as u64 } else { 0 }, wk::OBJECT, 0);
    r
}

extern "system" fn WaitForSingleObjectEx(h: *mut c_void, ms: u32, alertable: i32) -> u32 {
    let f: extern "system" fn(*mut c_void, u32, i32) -> u32 = real(F::WaitOneEx);
    if !chain::on() {
        let t0 = watch(h, ms);
        let r = counted(F::WaitOneEx, h as u64, || f(h, ms, alertable));
        waited(h, t0);
        return r;
    }
    let t0 = chain::now();
    let r = f(h, ms, alertable);
    chain::wait(t0, if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED_0 { h as u64 } else { 0 }, wk::OBJECT, 0);
    r
}

extern "system" fn WaitForMultipleObjects(n: u32, hs: *const *mut c_void, all: i32, ms: u32) -> u32 {
    let f: extern "system" fn(u32, *const *mut c_void, i32, u32) -> u32 = real(F::WaitMany);
    if !chain::on() {
        return counted(F::WaitMany, first_handle(n, hs), || f(n, hs, all, ms));
    }
    let t0 = chain::now();
    let r = f(n, hs, all, ms);
    chain::wait(t0, if all != 0 { 0 } else { ended_on(r, n, hs) }, wk::OBJECT, 0);
    r
}

extern "system" fn WaitForMultipleObjectsEx(n: u32, hs: *const *mut c_void, all: i32, ms: u32, alertable: i32) -> u32 {
    let f: extern "system" fn(u32, *const *mut c_void, i32, u32, i32) -> u32 = real(F::WaitManyEx);
    if !chain::on() {
        return counted(F::WaitManyEx, first_handle(n, hs), || f(n, hs, all, ms, alertable));
    }
    let t0 = chain::now();
    let r = f(n, hs, all, ms, alertable);
    chain::wait(t0, if all != 0 { 0 } else { ended_on(r, n, hs) }, wk::OBJECT, 0);
    r
}

extern "system" fn SleepConditionVariableSRW(cv: *mut c_void, lock: *mut c_void, ms: u32, flags: u32) -> i32 {
    let f: extern "system" fn(*mut c_void, *mut c_void, u32, u32) -> i32 = real(F::SleepCvSrw);
    if !chain::on() {
        return counted(F::SleepCvSrw, cv as u64, || f(cv, lock, ms, flags));
    }
    let t0 = chain::now();
    let r = f(cv, lock, ms, flags);
    chain::wait(t0, if r != 0 { cv as u64 } else { 0 }, wk::CONDITION, 0);
    r
}

extern "system" fn SleepConditionVariableCS(cv: *mut c_void, cs: *mut c_void, ms: u32) -> i32 {
    let f: extern "system" fn(*mut c_void, *mut c_void, u32) -> i32 = real(F::SleepCvCs);
    if !chain::on() {
        return counted(F::SleepCvCs, cv as u64, || f(cv, cs, ms));
    }
    let t0 = chain::now();
    let r = f(cv, cs, ms);
    chain::wait(t0, if r != 0 { cv as u64 } else { 0 }, wk::CONDITION, 0);
    r
}

extern "system" fn WakeConditionVariable(cv: *mut c_void) {
    if chain::on() {
        chain::signal(cv as u64, sk::WAKE);
    }
    counted(F::WakeCv, cv as u64, || real::<extern "system" fn(*mut c_void)>(F::WakeCv)(cv))
}

extern "system" fn WakeAllConditionVariable(cv: *mut c_void) {
    if chain::on() {
        chain::signal(cv as u64, sk::WAKE_ALL);
    }
    counted(F::WakeAllCv, cv as u64, || real::<extern "system" fn(*mut c_void)>(F::WakeAllCv)(cv))
}

extern "system" fn SetEvent(h: *mut c_void) -> i32 {
    if chain::on() {
        chain::signal(h as u64, sk::SET_EVENT);
    }
    let r = counted(F::SetEvent, h as u64, || real::<extern "system" fn(*mut c_void) -> i32>(F::SetEvent)(h));
    signalled(h);
    r
}

extern "system" fn ReleaseSemaphore(h: *mut c_void, count: i32, previous: *mut i32) -> i32 {
    if chain::on() {
        chain::signal(h as u64, sk::RELEASE_SEMAPHORE);
    }
    let r = counted(F::ReleaseSemaphore, h as u64, || {
        real::<extern "system" fn(*mut c_void, i32, *mut i32) -> i32>(F::ReleaseSemaphore)(h, count, previous)
    });
    signalled(h);
    r
}

extern "system" fn ReleaseMutex(h: *mut c_void) -> i32 {
    if chain::on() {
        chain::signal(h as u64, sk::RELEASE_MUTEX);
    }
    counted(F::ReleaseMutex, h as u64, || real::<extern "system" fn(*mut c_void) -> i32>(F::ReleaseMutex)(h))
}

extern "system" fn EnterCriticalSection(cs: *mut windows_sys::Win32::System::Threading::CRITICAL_SECTION) {
    let f: extern "system" fn(*mut windows_sys::Win32::System::Threading::CRITICAL_SECTION) = real(F::EnterCs);
    if !chain::on() {
        if !counting() {
            return f(cs);
        }
        // Counted: a free section as a quick call (no object noted), a held one timed.
        // SAFETY: the title's own section, as it passed it.
        if unsafe { windows_sys::Win32::System::Threading::TryEnterCriticalSection(cs) } != 0 {
            note_call(F::EnterCs, 0, 0);
            return;
        }
        return counted(F::EnterCs, cs as u64, || f(cs));
    }
    // SAFETY: the title's own section, as it passed it.
    if unsafe { windows_sys::Win32::System::Threading::TryEnterCriticalSection(cs) } != 0 {
        return;
    }
    // SAFETY: as above; a racy read of who holds it, for the panel only.
    let owner = unsafe { std::ptr::read_volatile(std::ptr::addr_of!((*cs).OwningThread)) } as usize as u32;
    let t0 = chain::now();
    f(cs);
    chain::wait(t0, cs as u64, wk::SECTION, owner);
}

extern "system" fn AcquireSRWLockExclusive(lock: *mut windows_sys::Win32::System::Threading::SRWLOCK) {
    let f: extern "system" fn(*mut windows_sys::Win32::System::Threading::SRWLOCK) = real(F::AcquireSrw);
    if !chain::on() {
        if !counting() {
            return f(lock);
        }
        // SAFETY: the title's own lock.
        if unsafe { windows_sys::Win32::System::Threading::TryAcquireSRWLockExclusive(lock) } {
            note_call(F::AcquireSrw, 0, 0);
            return;
        }
        return counted(F::AcquireSrw, lock as u64, || f(lock));
    }
    // SAFETY: the title's own lock.
    if unsafe { windows_sys::Win32::System::Threading::TryAcquireSRWLockExclusive(lock) } {
        return;
    }
    let t0 = chain::now();
    f(lock);
    chain::wait(t0, lock as u64, wk::SLIM_LOCK, 0);
}

extern "system" fn ReleaseSRWLockExclusive(lock: *mut windows_sys::Win32::System::Threading::SRWLOCK) {
    if chain::on() {
        // The lock's word: bit 1 set while a thread waits for it.
        // SAFETY: the title's own lock, a pointer-sized word.
        let word = unsafe { std::ptr::read_volatile(lock.cast::<usize>()) };
        if word & 2 != 0 {
            chain::signal(lock as u64, sk::RELEASE_SLIM_LOCK);
        }
    }
    counted(F::ReleaseSrw, 0, || real::<extern "system" fn(*mut windows_sys::Win32::System::Threading::SRWLOCK)>(F::ReleaseSrw)(lock))
}

extern "system" fn WaitOnAddress(address: *mut c_void, compare: *mut c_void, size: usize, ms: u32) -> i32 {
    let f: extern "system" fn(*mut c_void, *mut c_void, usize, u32) -> i32 = real(F::WaitOnAddress);
    if !chain::on() {
        return counted(F::WaitOnAddress, address as u64, || f(address, compare, size, ms));
    }
    let t0 = chain::now();
    let r = f(address, compare, size, ms);
    chain::wait(t0, if r != 0 { address as u64 } else { 0 }, wk::ADDRESS, 0);
    r
}

extern "system" fn WakeByAddressSingle(address: *mut c_void) {
    if chain::on() {
        chain::signal(address as u64, sk::WAKE_ADDRESS);
    }
    counted(F::WakeAddressSingle, address as u64, || real::<extern "system" fn(*mut c_void)>(F::WakeAddressSingle)(address))
}

extern "system" fn WakeByAddressAll(address: *mut c_void) {
    if chain::on() {
        chain::signal(address as u64, sk::WAKE_ADDRESS);
    }
    counted(F::WakeAddressAll, address as u64, || real::<extern "system" fn(*mut c_void)>(F::WakeAddressAll)(address))
}

extern "C" fn _Mtx_lock(mtx: *mut c_void) -> i32 {
    let f: extern "C" fn(*mut c_void) -> i32 = real(F::MtxLock);
    if !chain::on() {
        return counted(F::MtxLock, mtx as u64, || f(mtx));
    }
    let t0 = chain::now();
    let r = f(mtx);
    if chain::now().saturating_sub(t0) * 1_000_000 >= 20 * chain::frequency() {
        chain::wait(t0, mtx as u64, wk::RUNTIME_MUTEX, 0);
    }
    r
}
