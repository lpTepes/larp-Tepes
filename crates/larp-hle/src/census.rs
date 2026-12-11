//! larp-Tepes, `LARP_HLE_CENSUS=1` (a measuring switch, off by default): the title's calls into the
//! system layer counted by import. Every import of the title's that resolves to code (ours, `registry`, or the
//! host's, `HostPolicy`) is bound to a small stub of its own that adds one to the import's count (one locked add,
//! nothing else: no register, stack or return address is touched) and jumps on to the code. One line every five
//! seconds: calls a frame, the 25 most called imports. Time inside is not measured here: a stub that timed the return
//! would have to stand in the stack, where the unwinder looks for the callers of a host function; the processor
//! time below each import is what a kernel trace's stacks say.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, VirtualAlloc, VirtualQuery,
};

/// Stubs of 32 bytes: `lock inc qword [rip+16]`, `jmp [rip]`, the target, the count.
const SLOT: usize = 32;
const SLOTS: usize = 1 << 15;

struct Stubs {
    base: usize,
    used: AtomicUsize,
    names: Mutex<Vec<String>>,
}

static STUBS: std::sync::OnceLock<Option<Stubs>> = std::sync::OnceLock::new();

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_HLE_CENSUS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("larp-Tepes hle calls (LARP_HLE_CENSUS=1): the title's imports are counted, a stub each");
        }
        on
    })
}

fn stubs() -> Option<&'static Stubs> {
    STUBS
        .get_or_init(|| {
            // SAFETY: a fresh region of our own, executable and writable (the counts live beside the stubs).
            let base = unsafe {
                VirtualAlloc(std::ptr::null(), SLOT * SLOTS, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE)
            } as usize;
            if base == 0 {
                tracing::warn!("larp-Tepes hle calls: no memory for the stubs; nothing is counted");
                return None;
            }
            let _ = std::thread::Builder::new().name("larp-hle-census".into()).spawn(report);
            Some(Stubs { base, used: AtomicUsize::new(0), names: Mutex::new(Vec::new()) })
        })
        .as_ref()
}

/// Whether `address` is in code (an executable page).
fn is_code(address: usize) -> bool {
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own process's memory into a buffer of the documented size.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    n != 0
        && info.State == MEM_COMMIT
        && matches!(info.Protect & 0xFF, PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}

/// What the title's import `dll!name` is bound to: a counting stub in front of `address` when counting and the
/// address is code, else `address`.
pub(crate) fn bound(dll: &str, name: &str, address: usize) -> usize {
    if !on() || address == 0 || !is_code(address) {
        return address;
    }
    let Some(s) = stubs() else { return address };
    let i = s.used.fetch_add(1, Relaxed);
    if i >= SLOTS {
        return address;
    }
    let at = s.base + i * SLOT;
    let mut code = [0u8; SLOT];
    code[..8].copy_from_slice(&[0xF0, 0x48, 0xFF, 0x05, 16, 0, 0, 0]);
    code[8..14].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code[14..22].copy_from_slice(&(address as u64).to_le_bytes());
    // SAFETY: our own region, this slot taken by this call alone; no thread runs it before it is returned.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, SLOT) };
    let mut names = s.names.lock().unwrap_or_else(|e| e.into_inner());
    if names.len() <= i {
        names.resize(i + 1, String::new());
    }
    names[i] = format!("{dll}!{name}");
    at
}

fn report() {
    let mut before: Vec<u64> = Vec::new();
    let mut frames_before = larp_gpu::frame::current();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let Some(s) = STUBS.get().and_then(Option::as_ref) else { return };
        let now_frames = larp_gpu::frame::current();
        let frames = now_frames.saturating_sub(frames_before) as f64;
        frames_before = now_frames;
        let n = s.used.load(Relaxed).min(SLOTS);
        // SAFETY: the counts of the slots handed out, read as they are written (a racy read of a count is fine).
        let counts: Vec<u64> = (0..n).map(|i| unsafe { std::ptr::read_volatile((s.base + i * SLOT + 24) as *const u64) }).collect();
        before.resize(n, 0);
        let delta: Vec<u64> = counts.iter().zip(&before).map(|(a, b)| a.wrapping_sub(*b)).collect();
        before = counts;
        if frames < 1.0 {
            continue;
        }
        let names = s.names.lock().unwrap_or_else(|e| e.into_inner());
        // (The same function under several names is one entry.)
        let mut by: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
        for (i, d) in delta.iter().enumerate() {
            if *d > 0 {
                *by.entry(names.get(i).map_or("?", String::as_str)).or_default() += d;
            }
        }
        let all: u64 = by.values().sum();
        let mut top: Vec<(&str, u64)> = by.into_iter().collect();
        top.sort_by_key(|t| std::cmp::Reverse(t.1));
        let said: Vec<String> = top.iter().take(25).map(|(k, v)| format!("{k} {:.1}", *v as f64 / frames)).collect();
        tracing::info!(
            "larp-Tepes hle calls (LARP_HLE_CENSUS=1), a frame over {frames:.0} frames: {:.0} calls into the system layer by {} \
             imports bound; the most called: {}",
            all as f64 / frames,
            n,
            said.join("; ")
        );
    }
}
