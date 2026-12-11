//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualAlloc, VirtualProtect, VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        _ => None,
    };
    Decoded { op, next, short }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); 4],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); 4],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, at: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(start, end, uses)| *uses > 0 && *start <= at && at < *end)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|s| s.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end, REGION_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, and whether that page is readable.
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [Option<(u64, bool)>; 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [None; 4],
        next: 0,
    };

    fn get(&self, at: u64) -> Option<bool> {
        self.slots
            .iter()
            .flatten()
            .find(|(a, _)| *a == at)
            .map(|(_, readable)| *readable)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = Some((at, readable));
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(windows)]
thread_local! {
    /// bandaid: the bytes the thread's last exception zeroed (`larp_tracy::insn`).
    static ZEROED_LAST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// bandaid: the kind of the thread's last exception, an index of `larp_tracy::insn::KIND_NAMES`.
    static KIND_LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
}

/// Exceptions handled (diagnostics).
#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A thread is replacing a `clwb` (see [`jump_over`]).
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(windows)]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let mut bytes = [0u8; WINDOW];
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from.
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), room) };
    // bandaid (`LARP_PATCH_CLZERO=1`): a jump where a `clzero` faulted: another thread replaced
    // the loop after this one's processor had taken the old instruction. The thread goes on at
    // the same address, into the jump.
    if bytes[0] == 0xe9 && patches() && larp_tracy::insn::loop_is_replaced(rip) {
        larp_tracy::insn::loop_late();
        let _ = KIND_LAST.try_with(|k| k.set(larp_tracy::insn::KIND_LATE));
        return -1;
    }
    // DILIH (larp-dilih 1.1, `LARP_PATCH_WAITS=1`): a wait another thread replaced after this one's processor had
    // taken the old instruction: the thread goes on at the same address, into the replacement.
    if room >= 3 && is_wait_patch(&bytes) && patches_waits() {
        let _ = KIND_LAST.try_with(|k| k.set(larp_tracy::insn::KIND_LATE));
        return -1;
    }
    let mut decoded = classify(bytes.get(..room).unwrap_or(&[]), rip);
    if decoded.short && room < WINDOW && next_page_readable(rip) {
        // SAFETY: the rest of the window lies in the page after `Rip`'s,
        // which Windows said is readable.
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&bytes, rip);
    }
    let Some(op) = decoded.op else { return 0 };
    // DILIH (larp-dilih 1.1, `LARP_PATCH_WAITS=1`): a `monitorx` or `mwaitx` without a prefix is replaced in the
    // title's code at its first fault ([`wait_patch`]); the thread then runs the same address again, now the
    // replacement. One not replaced is emulated this once.
    if let Some((old, new)) = wait_patch(op)
        && patches_waits()
        && bytes[..3] == old
        // SAFETY: `rip` is the title's code, where the instruction just faulted.
        && unsafe { patch_wait(rip, old, new) }
    {
        let (name, bit) = op.kind();
        let _ = KIND_LAST.try_with(|k| k.set(bit.trailing_zeros() as usize));
        static TOLD: AtomicU32 = AtomicU32::new(0);
        if TOLD.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!(
                at = format_args!("{rip:#x}"),
                "console instruction: {name} replaced in the title's code (LARP_PATCH_WAITS=1, logged once)"
            );
        }
        return -1;
    }
    // bandaid (`LARP_PATCH_CLZERO=1`): the zeroing loop is replaced in the title's code at its
    // first fault, before anything is done in software: the thread then runs the same address
    // again, now the jump to the loop's stub, with its context as it was. A loop refused stays
    // and is done in software as before; one not replaced because another thread is replacing
    // just now is done in software this once.
    if let Op::ZeroLoop { limit } = op
        && patches()
        && !larp_tracy::insn::loop_is_refused(rip)
    {
        // SAFETY: `rip` is the title's code, the twelve bytes of the loop decoded from it.
        match unsafe { patch_loop(rip, &bytes, limit, decoded.next) } {
            Ok(()) => {
                let _ = KIND_LAST.try_with(|k| k.set(larp_tracy::insn::KIND_PATCHED));
                return -1;
            }
            Err(BUSY) => {}
            Err(reason) => larp_tracy::insn::loop_refused(rip, reason),
        }
    }
    // SAFETY: forwarded from the caller.
    if !unsafe { apply(ctx, op, decoded.next) } {
        return 0;
    }
    let (name, bit) = op.kind();
    let _ = KIND_LAST.try_with(|k| k.set(bit.trailing_zeros() as usize));
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::debug!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        tracing::debug!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
    }
    -1
}

/// Does `op`'s work on `ctx`, `next` the address after it. False when it
/// cannot be done (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
            let _ = ZEROED_LAST.try_with(|z| z.set(LINE));
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            // SAFETY: forwarded from the caller.
            return unsafe { zero(ctx, limit, next) };
        }
        Op::Rdpru => {
            // MPERF and APERF; any other register reads as zero.
            let value = if ctx.Rcx as u32 <= 1 {
                let mut count = 0i64;
                // SAFETY: writes the counter to a local.
                unsafe { QueryPerformanceCounter(&mut count) };
                count as u64
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx => {}
        Op::Mwaitx => std::hint::spin_loop(),
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(src) => match xmm.get(src) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            // SAFETY: as above.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    ctx.Rip = next;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else {
        if !patches() {
            return false;
        }
        // bandaid (`LARP_PATCH_CLZERO=1`): the first line may not be written as Windows or the
        // record say it (a page the layer watches, or one committed at its first touch). The
        // caller's older path would zero it through the page's own fault and leave the thread
        // after the `clzero`, at the loop's `add`: inside the five bytes another thread may
        // replace meanwhile. So the same write is made here and the whole iteration finished:
        // the thread goes on at the `clzero` or after the loop, never between.
        let line = ctx.Rax & !(LINE - 1);
        // SAFETY: as the older path's write: the line the title's instruction would zero; a page
        // that may not be written raises its own fault here, which the handlers of the layer
        // that protect pages answer as they answer the title's own writes, or none does and the
        // title's write would have failed the same.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        let run = zero_loop_run(ctx.Rax, limit, 1);
        ZEROED.fetch_add(LINE, Relaxed);
        let _ = ZEROED_LAST.try_with(|z| z.set(LINE));
        larp_tracy::insn::loop_through();
        ctx.Rax = run.rax;
        ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | run.flags;
        if !run.more {
            ctx.Rip = end;
        }
        return true;
    };
    ZEROED.fetch_add(zeroed, Relaxed);
    let _ = ZEROED_LAST.try_with(|z| z.set(zeroed));
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(windows)]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

/// bandaid: the bytes the calling thread's last [`emulate`] zeroed, taken (`larp_tracy::insn`).
#[cfg(windows)]
pub(crate) fn zeroed_last() -> u64 {
    ZEROED_LAST.try_with(|z| z.replace(0)).unwrap_or(0)
}

/// bandaid: the kind of the calling thread's last [`emulate`], an index of
/// `larp_tracy::insn::KIND_NAMES`.
#[cfg(windows)]
pub(crate) fn kind_last() -> usize {
    KIND_LAST.try_with(std::cell::Cell::get).unwrap_or(0)
}

/// bandaid: `clzero` on the line at `at`, at one address of ours (so that the counts by address
/// hold one for it).
///
/// # Safety
/// The 64-byte line that holds `at` is the caller's to zero.
#[cfg(windows)]
#[inline(never)]
unsafe fn clzero_once(at: *mut u8) {
    // SAFETY: `clzero` zeroes the 64-byte line at RAX, which is the caller's; where the processor
    // lacks it the handler installed before does the same.
    unsafe { std::arch::asm!(".byte 0x0f, 0x01, 0xfc", in("rax") at, options(nostack, preserves_flags)) };
}

/// bandaid (`LARP_PAR_INSN=1`): what one exception costs on this host, measured on a line of our
/// own before the title runs: `clzero` run a few thousand times, the time of each from the
/// instruction to the one after it. On a host that has the instruction that is nanoseconds; on
/// one that lacks it, it is the kernel's dispatch, the handler and the return, and the part
/// inside the handler is known (`larp_tracy::insn::ever`), so the rest is the kernel's.
#[cfg(windows)]
pub(crate) fn round_trip() {
    // (The switches of this file are read here first, outside any exception handler.)
    // DILIH (larp-dilih 1.1): `monitorx` / `mwaitx` replaced at their first fault (LARP_PATCH_WAITS=1).
    if patches_waits() {
        tracing::info!(
            "larp-Tepes: the title's monitorx and mwaitx are replaced in its code at their first fault by a 3-byte no-op and \
             pause (LARP_PATCH_WAITS=1, from DILIH); only a processor without them ever gets there"
        );
    }
    if patches() {
        tracing::info!(
            "larp-Tepes: the title's zeroing loops (clzero / add rax, 40h / cmp rax, register / jb) are replaced in its code at \
             their first fault by a jump to a stub that zeroes with plain stores (LARP_PATCH_CLZERO=1; 16-byte compare-exchange {}); \
             only a processor without clzero ever gets there",
            if std::is_x86_feature_detected!("cmpxchg16b") { "there" } else { "not there: only loops inside one 8-byte word" }
        );
    }
    if !larp_tracy::insn::on() {
        return;
    }
    #[repr(align(64))]
    struct Lines([u8; 128]);
    let mut lines = Lines([0xff; 128]);
    let at = lines.0.as_mut_ptr();
    let run = |n: u32| {
        let began = std::time::Instant::now();
        for _ in 0..n {
            // SAFETY: the line is ours.
            unsafe { clzero_once(at) };
        }
        began.elapsed().as_nanos() as f64 / f64::from(n)
    };
    run(64);
    let before = larp_tracy::insn::ever();
    const N: u32 = 4096;
    let each = run(N);
    let after = larp_tracy::insn::ever();
    let faults = after.0 - before.0;
    if faults == 0 {
        tracing::info!("larp-Tepes console instructions (LARP_PAR_INSN=1): this processor has clzero ({each:.1} ns each): no exception, nothing done in software for it");
        return;
    }
    let inside = (after.1 - before.1) as f64 / faults as f64;
    tracing::info!(
        "larp-Tepes console instructions (LARP_PAR_INSN=1): this processor lacks clzero; one exception for it, from the instruction \
         to the one after it, takes {:.2} us here ({N} of them on a line of ours), {:.2} us of that inside the handler and {:.2} \
         in the kernel's dispatch and return",
        each / 1000.0,
        inside / 1000.0,
        (each - inside) / 1000.0,
    );
}

/// What Windows says of the region that holds `at`.
#[cfg(windows)]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    let vq = larp_tracy::vq::begin();
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size) };
    larp_tracy::vq::end(vq, larp_tracy::vq::INSN_REGION, at as usize, info.RegionSize);
    (got != 0).then_some(info)
}

/// The end of the writable region that holds `at`, or None if `at` may not
/// be written. Writable: committed, read-write or execute-read-write (a
/// caching modifier aside; a guard page is not). Asks Windows only when the
/// thread remembers no such region.
#[cfg(windows)]
fn writable_end(at: u64) -> Option<u64> {
    // bandaid: the process's record of writable title memory first (`LARP_INSN_RECORD=1`; off:
    // `Outside`, and all below is as it was). In a reservation the record speaks for, the thread's
    // own memory is not used: the record is cut by the call that ends a span, the thread's memory
    // only runs out.
    let recorded = match larp_tracy::writable::end_of(at) {
        larp_tracy::writable::Answer::Writable(end) => return Some(end),
        larp_tracy::writable::Answer::NotSaid => true,
        larp_tracy::writable::Answer::Outside => false,
    };
    if recorded {
        let asked = larp_tracy::writable::asked();
        let info = query(at)?;
        let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
        if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE) {
            return None;
        }
        let start = info.BaseAddress as u64;
        let end = start.saturating_add(info.RegionSize as u64);
        larp_tracy::writable::learned(start, end, asked);
        return Some(end);
    }
    let remembered = REGIONS.try_with(|r| {
        let mut regions = r.get();
        let end = regions.find(at);
        r.set(regions);
        end
    });
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(start, end);
        r.set(regions);
    });
    Some(end)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    if let Ok(Some(readable)) = ANSWERS.try_with(|a| a.get().get(rip)) {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|info| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && readable.contains(&(info.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]); that
/// needs them inside one aligned 8-byte word, as they are at seven addresses
/// of eight. One thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(windows)]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    let word = at & !7;
    let shift = 8 * (at - word);
    // `EB rel8`: the displacement counts from the jump's end.
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if shift > 48 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let jump = (0xeb | u64::from(displacement as u8) << 8) << shift;
    let mask = 0xffff << shift;
    let mut old = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the store is atomic, so a thread running
    // the code sees the old instruction or the jump.
    let replaced = unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | jump));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, 2);
        }
        writable
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

// ---- bandaid: the zeroing loop replaced in the title's code (`LARP_PATCH_CLZERO=1`) ----
//
// The idea and its shape are darner's (`darner-loader`'s `console_insn.rs`: `patch_clzero`,
// `clzero_stub`, `near`, `patch`): a jump over the loop's first five bytes to a stub near the code, put there with one
// compare-exchange, and a table that lets a thread which faulted before the jump landed go on.
// The code below is written for larp: its stub, its checks, `jump_over`'s flag.
//
// What makes it safe while other threads run the same code:
//   - The five bytes change in one atomic store (an aligned 8-byte word, or a 16-byte one with
//     `cmpxchg16b`), so a processor takes the old `clzero` or the jump whole; a loop whose five
//     bytes cross such a word is refused.
//   - A thread that had taken the old `clzero` faults, finds the jump at its address and the
//     address in the table, and goes on into the jump ([`emulate`]).
//   - A thread inside the loop is at its `cmp` or `jb`, whose bytes do not change, or at the
//     `clzero`. It is never at the `add` (whose first two bytes are under the jump): this
//     processor cannot run a `clzero`, so a thread gets past one only through [`emulate`], which
//     with the switch on leaves it at the `clzero` or after the loop ([`zero`]). The one
//     assumption: no other code of the title's jumps to the loop's `add`.
//   - One thread replaces at a time ([`REPLACING`], shared with [`jump_over`]), so each gives a
//     page back the protection it found, and the stub is whole before the jump points at it.
//
// The stub's stores are the title's own writes as far as the layer's page handlers go: they key
// on the address written, not on the instruction's (`larp-gpu`'s `watch.rs` and `wcdemand.rs`).
// The stub pushes one register: an exception inside it that no vectored handler answers finds no
// unwind data for it, as for any code the title made itself.

/// [`patch_loop`]'s answer when another thread is replacing just now: not a refusal.
#[cfg(any(windows, test))]
const BUSY: u64 = 0;
/// The bytes of the loop.
const LOOP_LEN: usize = 12;
/// A stub's room, and its code's length.
const STUB_ROOM: u64 = 128;
const STUB_LEN: usize = 86;
/// A region of stubs, and how many regions (one serves the code within 2 GB of it).
#[cfg(windows)]
const STUB_REGION: u64 = 0x1_0000;
#[cfg(windows)]
const STUB_REGIONS: usize = 8;
/// How far a jump of 32 bits reaches, with room to spare for the stub's and the loop's lengths.
const REACH: u64 = 0x7fff_0000;

/// The regions of stubs: base, stubs used. Written by the thread that holds [`REPLACING`].
#[cfg(windows)]
static STUBS: [[AtomicU64; 2]; STUB_REGIONS] = [const { [const { AtomicU64::new(0) }; 2] }; STUB_REGIONS];

/// Whether the title's zeroing loops are replaced in its code (`LARP_PATCH_CLZERO=1`). Read first
/// by [`round_trip`], outside any exception handler.
#[cfg(windows)]
fn patches() -> bool {
    static ON: AtomicU32 = AtomicU32::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let is = std::env::var("LARP_PATCH_CLZERO").is_ok_and(|v| v.trim() == "1");
            ON.store(if is { 2 } else { 1 }, Relaxed);
            is
        }
    }
}

/// Whether the twelve bytes are the loop in the one form replaced: `0f 01 fc` (`clzero`),
/// `48 83 c0 40` (`add rax, 40h`), a `cmp` of RAX with another register in three bytes, `72 f4`
/// (`jb` back to the `clzero`). The `cmp`'s three bytes, or None.
fn loop_form(bytes: &[u8]) -> Option<[u8; 3]> {
    let bytes = bytes.get(..LOOP_LEN)?;
    if bytes.get(..7)? != [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40] || bytes.get(10..)? != [0x72, 0xf4] {
        return None;
    }
    let cmp: [u8; 3] = bytes.get(7..10)?.try_into().ok()?;
    // REX.W with at most one of R and B, `cmp r/m64, r64` or `cmp r64, r/m64`, register to register.
    let form = cmp[0] & 0xf8 == 0x48 && cmp[0] & 0x02 == 0 && matches!(cmp[1], 0x39 | 0x3b) && cmp[2] & 0xc0 == 0xc0;
    form.then_some(cmp)
}

/// The stub for the loop at `at` whose `cmp` is these three bytes and whose limit is the general
/// register of number `limit`, as it stands at `stub`: what the loop does from its `clzero` on,
/// without the instruction.
///
/// ```text
///         push S              ; S: rcx, or rdx where the limit is rcx
/// again:  mov  S, rax
///         and  S, -64         ; the line RAX lies in, as clzero takes it
///         mov  qword [S], 0   ; ... eight stores, the line
///         add  rax, 40h
///         cmp  rax, limit     ; the title's own bytes
///         jb   again
///         pop  S              ; (leaves the flags of the cmp, as the loop does)
///         jmp  at + 12
/// ```
///
/// None where it cannot stand: the limit is the stack pointer (the push would move it under the
/// `cmp`), or the stub is out of a jump's reach.
fn stub_code(at: u64, stub: u64, cmp: [u8; 3], limit: usize) -> Option<[u8; STUB_LEN]> {
    if limit == 4 || limit > 15 || at.abs_diff(stub) > REACH {
        return None;
    }
    let s: u8 = if limit == 1 { 2 } else { 1 };
    let mut code = [0u8; STUB_LEN];
    let mut n = 0;
    let mut put = |bytes: &[u8]| {
        for &b in bytes {
            if let Some(slot) = code.get_mut(n) {
                *slot = b;
            }
            n += 1;
        }
    };
    put(&[0x50 + s]);
    put(&[0x48, 0x89, 0xc0 | s]);
    put(&[0x48, 0x83, 0xe0 | s, 0xc0]);
    put(&[0x48, 0xc7, s, 0, 0, 0, 0]);
    for k in 1..8u8 {
        put(&[0x48, 0xc7, 0x40 | s, 8 * k, 0, 0, 0, 0]);
    }
    put(&[0x48, 0x83, 0xc0, 0x40]);
    put(&cmp);
    // `jb again`: from the end of these two bytes back to offset 1.
    let back = 1i64 - (3 + 4 + 7 + 7 * 8 + 4 + 3 + 2 + 1);
    put(&[0x72, back as i8 as u8]);
    put(&[0x58 + s]);
    // `jmp` to the address after the loop, from the end of the stub.
    let to = (at.wrapping_add(LOOP_LEN as u64)).wrapping_sub(stub.wrapping_add(STUB_LEN as u64)) as i64;
    let to = i32::try_from(to).ok()?;
    put(&[0xe9]);
    put(&to.to_le_bytes());
    (n == STUB_LEN).then_some(code)
}

/// The five bytes that jump from `at` to `stub`.
fn jump_to(at: u64, stub: u64) -> Option<[u8; 5]> {
    let to = i32::try_from(stub.wrapping_sub(at.wrapping_add(5)) as i64).ok()?;
    let d = to.to_le_bytes();
    Some([0xe9, d[0], d[1], d[2], d[3]])
}

/// Room for one more stub within reach of `at`: in a region there is, or a new one made as near
/// as the address space gives it (asked for megabyte by megabyte, below and above the code).
///
/// # Safety
/// The caller holds [`REPLACING`].
#[cfg(windows)]
unsafe fn stub_room(at: u64) -> Option<u64> {
    let per = STUB_REGION / STUB_ROOM;
    let mut free = None;
    for (i, region) in STUBS.iter().enumerate() {
        let base = region[0].load(Relaxed);
        if base == 0 {
            free = free.or(Some(i));
            continue;
        }
        let used = region[1].load(Relaxed);
        if used < per && at.abs_diff(base) < REACH - STUB_REGION {
            region[1].store(used + 1, Relaxed);
            return Some(base + used * STUB_ROOM);
        }
    }
    let region = STUBS.get(free?)?;
    let near = at & !(STUB_REGION - 1);
    for k in 1..(REACH - STUB_REGION) >> 20 {
        for want in [near.checked_sub(k << 20), near.checked_add(k << 20)].into_iter().flatten() {
            // SAFETY: asks for a region of the process's own at an address; one in use fails.
            let got = unsafe { VirtualAlloc(want as *const _, STUB_REGION as usize, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as u64;
            if got != 0 {
                region[1].store(1, Relaxed);
                region[0].store(got, Relaxed);
                return Some(got);
            }
        }
    }
    None
}

/// One compare-exchange of the 16-byte word at `word`.
///
/// # Safety
/// `word` is aligned to 16 bytes and writable, and the processor has `cmpxchg16b`.
#[cfg(windows)]
#[target_feature(enable = "cmpxchg16b")]
unsafe fn swap16(word: *mut u128, old: u128, new: u128) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    // SAFETY: the caller's.
    unsafe { std::arch::x86_64::cmpxchg16b(word, old, new, SeqCst, SeqCst) == old }
}

/// Replaces the zeroing loop at `at` (`bytes` read from it, `limit` its limit register's number,
/// `end` the address after its `jb`) by a jump to a stub of its own. `Err(BUSY)`: another thread
/// is replacing, nothing was done; any other `Err`: refused for the reason of that number
/// (`larp_tracy::insn::REFUSALS`), the code as it was.
///
/// # Safety
/// `at` is code of the process, at least [`LOOP_LEN`] bytes of it, and no thread can be at the
/// loop's `add` (see the notes above).
#[cfg(windows)]
unsafe fn patch_loop(at: u64, bytes: &[u8], limit: usize, end: u64) -> Result<(), u64> {
    let Some(cmp) = loop_form(bytes).filter(|_| end == at.wrapping_add(LOOP_LEN as u64)) else {
        return Err(1);
    };
    if limit == 4 {
        return Err(2);
    }
    // The five bytes in one aligned word: 8 bytes, or 16 where the processor exchanges those.
    let narrow = (at & 7) + 5 <= 8;
    if !narrow && ((at & 15) + 5 > 16 || !std::is_x86_feature_detected!("cmpxchg16b")) {
        return Err(3);
    }
    if !larp_tracy::insn::loop_room() {
        return Err(5);
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return Err(BUSY);
    }
    // SAFETY: the flag is held; the rest as the caller's.
    let done = unsafe { patch_loop_held(at, cmp, limit, narrow) };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    done
}

/// [`patch_loop`] with [`REPLACING`] held.
///
/// # Safety
/// As [`patch_loop`], and the caller holds [`REPLACING`].
#[cfg(windows)]
unsafe fn patch_loop_held(at: u64, cmp: [u8; 3], limit: usize, narrow: bool) -> Result<(), u64> {
    // SAFETY: the flag is held.
    let Some(stub) = (unsafe { stub_room(at) }) else {
        return Err(4);
    };
    let (Some(code), Some(jump)) = (stub_code(at, stub, cmp, limit), jump_to(at, stub)) else {
        return Err(4);
    };
    // SAFETY: the stub's room is ours, writable, and no thread runs it before the jump below.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, STUB_LEN) };
    const OLD: [u8; 5] = [0x0f, 0x01, 0xfc, 0x48, 0x83];
    let word = if narrow { at & !7 } else { at & !15 };
    let len = if narrow { 8 } else { 16 };
    let shift = 8 * (at - word) as u32;
    let wide = |b: [u8; 5]| u128::from(b[0]) | u128::from(b[1]) << 8 | u128::from(b[2]) << 16 | u128::from(b[3]) << 24 | u128::from(b[4]) << 32;
    let mask = 0xff_ffff_ffffu128 << shift;
    let mut protection = 0;
    // SAFETY: an aligned word of code, made writable while it changes and given its protection
    // back; the exchange is atomic, so a thread running the code takes the old instruction or the
    // jump, and it fails if the bytes are not the loop's any more.
    unsafe {
        if VirtualProtect(word as *const _, len, PAGE_EXECUTE_READWRITE, &mut protection) == 0 {
            return Err(6);
        }
        let swapped = if narrow {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let old = cell.load(Relaxed);
            u128::from(old) & mask == wide(OLD) << shift
                && cell.compare_exchange(old, ((u128::from(old) & !mask) | wide(jump) << shift) as u64, Relaxed, Relaxed).is_ok()
        } else {
            let old = (word as *const u128).read();
            old & mask == wide(OLD) << shift && swap16(word as *mut u128, old, (old & !mask) | wide(jump) << shift)
        };
        VirtualProtect(word as *const _, len, protection, &mut protection);
        if !swapped {
            return Err(7);
        }
        FlushInstructionCache(GetCurrentProcess(), at as *const _, 5);
    }
    // (Room was looked for before the flag was taken, and only its holder appends.)
    larp_tracy::insn::loop_replaced(at, stub);
    Ok(())
}

// ---- bandaid: the wait instructions replaced in the title's code (`LARP_PATCH_WAITS=1`) ----
//
// DILIH (DropItLikeItsHot, RicerBoy; as larp-dilih 1.1 carries it): `monitorx` becomes the 3-byte no-op
// `nop dword [rax]` and `mwaitx` `pause` and a `nop` at their first fault, which is what their emulation does,
// without a trip into Windows per pass of the title's wait loop. Only the idea and the replacement bytes are taken;
// the store is ours, under the same [`REPLACING`] flag.

/// Whether `monitorx` and `mwaitx` are replaced in the title's code at their first fault (`LARP_PATCH_WAITS=1`).
#[cfg(windows)]
fn patches_waits() -> bool {
    static ON: AtomicU32 = AtomicU32::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let is = std::env::var("LARP_PATCH_WAITS").is_ok_and(|v| v.trim() == "1");
            ON.store(if is { 2 } else { 1 }, Relaxed);
            is
        }
    }
}

/// A wait instruction's three bytes (no prefix) and what replaces them (DILIH).
#[cfg(any(windows, test))]
fn wait_patch(op: Op) -> Option<([u8; 3], [u8; 3])> {
    match op {
        Op::Monitorx => Some(([0x0f, 0x01, 0xfa], [0x0f, 0x1f, 0x00])),
        Op::Mwaitx => Some(([0x0f, 0x01, 0xfb], [0xf3, 0x90, 0x90])),
        _ => None,
    }
}

/// Whether the bytes begin with what [`wait_patch`] writes.
#[cfg(any(windows, test))]
fn is_wait_patch(bytes: &[u8]) -> bool {
    matches!(bytes, [0x0f, 0x1f, 0x00, ..] | [0xf3, 0x90, 0x90, ..])
}

/// Replaces the three bytes `old` at `at` by `new` in one atomic exchange of the aligned word that holds them (8
/// bytes, or 16 where the processor exchanges those). False where they cross such a word, another thread is
/// replacing, the page cannot be written, or the bytes are not `old` any more.
///
/// # Safety
/// `at` is code of the process that stays mapped, and `new` does there what `old` does.
#[cfg(windows)]
unsafe fn patch_wait(at: u64, old: [u8; 3], new: [u8; 3]) -> bool {
    let narrow = (at & 7) + 3 <= 8;
    if !narrow && ((at & 15) + 3 > 16 || !std::is_x86_feature_detected!("cmpxchg16b")) {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let word = if narrow { at & !7 } else { at & !15 };
    let len = if narrow { 8 } else { 16 };
    let shift = 8 * (at - word) as u32;
    let wide = |b: [u8; 3]| (u128::from(b[0]) | u128::from(b[1]) << 8 | u128::from(b[2]) << 16) << shift;
    let mask = 0xff_ffffu128 << shift;
    let mut protection = 0;
    // SAFETY: an aligned word of code, made writable while it changes and given its protection back; the exchange
    // is atomic and fails if the bytes are not `old` any more.
    let swapped = unsafe {
        if VirtualProtect(word as *const _, len, PAGE_EXECUTE_READWRITE, &mut protection) == 0 {
            false
        } else {
            let swapped = if narrow {
                let cell = AtomicU64::from_ptr(word as *mut u64);
                let was = cell.load(Relaxed);
                u128::from(was) & mask == wide(old)
                    && cell.compare_exchange(was, ((u128::from(was) & !mask) | wide(new)) as u64, Relaxed, Relaxed).is_ok()
            } else {
                let was = (word as *const u128).read();
                was & mask == wide(old) && swap16(word as *mut u128, was, (was & !mask) | wide(new))
            };
            VirtualProtect(word as *const _, len, protection, &mut protection);
            if swapped {
                FlushInstructionCache(GetCurrentProcess(), at as *const _, 3);
            }
            swapped
        }
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    swapped
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    const LOOP_R8: [u8; 12] = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x4c, 0x39, 0xc0, 0x72, 0xf4];
    const LOOP_RCX: [u8; 12] = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xc8, 0x72, 0xf4];

    #[test]
    fn form() {
        assert_eq!(loop_form(&LOOP_R8), Some([0x4c, 0x39, 0xc0]));
        assert_eq!(loop_form(&LOOP_RCX), Some([0x48, 0x39, 0xc8]));
        // `cmp rax, [rcx]`, an `add` of another size, a `jb` elsewhere: not the form.
        let mut other = LOOP_RCX;
        other[9] = 0x01;
        assert_eq!(loop_form(&other), None);
        let mut other = LOOP_RCX;
        other[6] = 0x80;
        assert_eq!(loop_form(&other), None);
        let mut other = LOOP_RCX;
        other[11] = 0xf0;
        assert_eq!(loop_form(&other), None);
        assert_eq!(loop_form(&LOOP_RCX[..11]), None);
        // The decoder agrees on what the forms are.
        let d = classify(&LOOP_R8, 0x1000);
        assert_eq!((d.op, d.next), (Some(Op::ZeroLoop { limit: 8 }), 0x100c));
        let d = classify(&LOOP_RCX, 0x1000);
        assert_eq!((d.op, d.next), (Some(Op::ZeroLoop { limit: 1 }), 0x100c));
    }

    #[test]
    fn stub_decodes() {
        for (bytes, limit, scratch) in [(LOOP_R8, 8usize, Register::RCX), (LOOP_RCX, 1, Register::RDX)] {
            let cmp = loop_form(&bytes).unwrap();
            let (at, stub) = (0x7ff6_1000_0010u64, 0x7ff6_0ff0_0000u64);
            let code = stub_code(at, stub, cmp, limit).unwrap();
            let mut decoder = Decoder::with_ip(64, &code, stub, DecoderOptions::NONE);
            let mut all = Vec::new();
            while decoder.can_decode() {
                all.push(decoder.decode());
            }
            // push, mov, and, 8 stores, add, cmp, jb, pop, jmp.
            assert_eq!(all.len(), 16, "{all:?}");
            assert_eq!((all[0].code(), all[0].op0_register()), (Code::Push_r64, scratch));
            assert_eq!((all[1].op0_register(), all[1].op1_register()), (scratch, Register::RAX));
            assert_eq!((all[2].code(), all[2].immediate(1)), (Code::And_rm64_imm8, (-64i64) as u64));
            for (k, store) in all[3..11].iter().enumerate() {
                assert_eq!(store.code(), Code::Mov_rm64_imm32);
                assert_eq!((store.memory_base(), store.memory_displacement64(), store.immediate(1)), (scratch, 8 * k as u64, 0));
            }
            assert_eq!((all[11].code(), all[11].immediate(1)), (Code::Add_rm64_imm8, 0x40));
            assert_eq!(all[12].op0_register(), Register::RAX);
            assert_eq!((all[13].code(), all[13].near_branch_target()), (Code::Jb_rel8_64, stub + 1));
            assert_eq!((all[14].code(), all[14].op0_register()), (Code::Pop_r64, scratch));
            assert_eq!((all[15].code(), all[15].near_branch_target()), (Code::Jmp_rel32_64, at + 12));
            let jump = jump_to(at, stub).unwrap();
            let j = Decoder::with_ip(64, &jump, at, DecoderOptions::NONE).decode();
            assert_eq!((j.code(), j.near_branch_target()), (Code::Jmp_rel32_64, stub));
        }
        // The stack pointer as the limit, a stub out of reach: none.
        assert!(stub_code(0x1000_0000, 0x1001_0000, [0x48, 0x39, 0xe0], 4).is_none());
        assert!(stub_code(0x1_0000_0000, 0x2_0000_0000, [0x48, 0x39, 0xc8], 1).is_none());
        assert!(jump_to(0x1_0000_0000, 0x2_0000_0000).is_none());
    }

    /// The whole of it on code of our own: a function with the loop in it, replaced, then run. It
    /// never runs a `clzero`, so it passes on any processor.
    #[cfg(windows)]
    #[test]
    fn replaced_loop_runs() {
        // SAFETY: memory of the test's own, code written into it and run.
        unsafe {
            let code = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!code.is_null());
            // At 10: mov rax, rcx; mov r8, rdx; the loop at 16; mov [r9], rcx (the scratch
            // register, as it comes back); ret. Called with (first address, limit, unused, &out).
            let head_r8 = [0x48, 0x89, 0xc8, 0x49, 0x89, 0xd0];
            // At 78: mov rax, rcx; mov rcx, rdx; the loop at 84 (limit rcx, scratch rdx; its five
            // bytes in no 8-byte word, so the 16-byte exchange is the one tried): then
            // mov [r9], rdx; ret.
            let head_rcx = [0x48, 0x89, 0xc8, 0x48, 0x89, 0xd1];
            let place = |from: usize, head: [u8; 6], body: [u8; 12], tail: &[u8]| {
                std::ptr::copy_nonoverlapping(head.as_ptr(), code.add(from), 6);
                std::ptr::copy_nonoverlapping(body.as_ptr(), code.add(from + 6), 12);
                std::ptr::copy_nonoverlapping(tail.as_ptr(), code.add(from + 18), tail.len());
            };
            place(10, head_r8, LOOP_R8, &[0x49, 0x89, 0x09, 0xc3]);
            place(78, head_rcx, LOOP_RCX, &[0x49, 0x89, 0x11, 0xc3]);
            // A third whose five bytes cross a 16-byte word: refused, the bytes as they were.
            place(134, head_r8, LOOP_R8, &[0xc3]);
            let at = |offset: usize| code.add(offset) as u64;
            let bytes = |offset: usize| std::slice::from_raw_parts(code.add(offset), 12);
            assert_eq!(patch_loop(at(16), bytes(16), 8, at(28)), Ok(()));
            assert_eq!(patch_loop(at(84), bytes(84), 1, at(96)), Ok(()));
            assert_eq!(patch_loop(at(140), bytes(140), 8, at(152)), Err(3));
            assert_eq!(bytes(140), LOOP_R8);
            assert_eq!(*code.add(16), 0xe9);
            assert_eq!(bytes(16)[5..], LOOP_R8[5..]);
            assert!(larp_tracy::insn::loop_is_replaced(at(16)) && larp_tracy::insn::loop_is_replaced(at(84)));
            assert!(!larp_tracy::insn::loop_is_replaced(at(140)));
            // A second time: the bytes are no longer the loop's.
            assert_eq!(patch_loop(at(16), &LOOP_R8, 8, at(28)), Err(7));

            #[repr(align(64))]
            struct Lines([u8; 64 * 8]);
            let mut lines = Lines([0xff; 64 * 8]);
            for entry in [10usize, 78] {
                let run: extern "win64" fn(u64, u64, u64, *mut u64) -> u64 = std::mem::transmute(code.add(entry));
                // (first address, limit) -> lines zeroed from the first's, RAX after.
                for (first, limit, zeroed) in [(64u64, 64 * 5, 4u64), (64 + 17, 64 * 3, 2), (64 * 2, 64 * 2, 1), (64 * 3 + 1, 64, 1), (64, 64 * 4 + 1, 4)] {
                    lines.0.fill(0xff);
                    let base = std::hint::black_box(lines.0.as_mut_ptr()) as u64;
                    let mut scratch = 0u64;
                    // The scratch register goes in as the third argument's twin: rcx holds the
                    // first address at the loop for the r8 form, rdx the limit for the rcx form.
                    let rax = run(base + first, base + limit, 0, &mut scratch);
                    let line = first / 64;
                    assert_eq!(rax, base + first + 64 * zeroed, "entry {entry} first {first} limit {limit}");
                    for (i, b) in std::hint::black_box(&lines.0).iter().enumerate() {
                        let inside = (i as u64) / 64 >= line && (i as u64) / 64 < line + zeroed;
                        assert_eq!(*b, if inside { 0 } else { 0xff }, "entry {entry} first {first} limit {limit} byte {i}");
                    }
                    // rcx for the first form (it held the first address), rdx for the second (the limit).
                    assert_eq!(scratch, if entry == 10 { base + first } else { base + limit }, "the scratch register comes back");
                }
            }
        }
    }
}
