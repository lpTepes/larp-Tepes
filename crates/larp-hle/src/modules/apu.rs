//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds; only plain decoding is implemented.
const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
const SIGNAL: u32 = 1;
/// Connect options.
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    state: Mutex<State>,
    /// bandaid (`LARP_APU_AHEAD=1`): the commands are run off the title's thread ([`ahead`]); the streams'
    /// decoders are here then, behind a lock of their own, which whoever runs commands holds.
    ahead: bool,
    work: Mutex<Vec<Option<Dec>>>,
}

struct State {
    streams: Vec<Option<Dec>>,
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    /// bandaid (`LARP_PAR_APU_DELAY` set only): when each of `results` was queued.
    queued_at: VecDeque<std::time::Instant>,
    commands: u32,
    dequeued: u32,
    /// bandaid (`LARP_APU_AHEAD=1`): commands queued and not yet run, in order, after `results`; and whether one
    /// is being run now (taken off `pending`, its result not yet in `results`).
    pending: VecDeque<(Cmd, ApuResult)>,
    running: bool,
}

/// bandaid, `LARP_AUDIO_HELPER=fast` (off by default): the layer's audio helper threads (`LARP_APU_AHEAD`'s Opus
/// decodes, `LARP_DSP_AHEAD`'s reverb) run as Windows' multimedia scheduler's "Pro Audio" task (above normal,
/// not the slow class preferred) instead of below normal on the slow class, and the Opus helper lets each
/// connection's lock go after every command. The title's mixer waits on them; at below normal on a busy
/// processor they were not run in time (some 50 waits a second) and the sound crackled. The same work.
pub(crate) fn helper_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_AUDIO_HELPER").is_ok_and(|v| v.trim() == "fast");
        if on {
            tracing::info!(
                "audio: the layer's audio helper threads run as \"Pro Audio\" (multimedia scheduler), on any processor, \
                 one command at a time (LARP_AUDIO_HELPER=fast)"
            );
        }
        on
    })
}

/// Sets up the calling thread as an audio helper under `LARP_AUDIO_HELPER=fast`: the multimedia scheduler's
/// "Pro Audio" task, or the highest normal priority if that is refused.
pub(crate) fn helper_thread() {
    #[link(name = "avrt")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> HANDLE;
    }
    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0u32;
    // SAFETY: a nul-terminated task name and an output index.
    let h = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
    if h.is_null() {
        // SAFETY: this thread's pseudo handle and a documented priority (highest).
        unsafe {
            windows_sys::Win32::System::Threading::SetThreadPriority(
                windows_sys::Win32::System::Threading::GetCurrentThread(),
                2,
            )
        };
        tracing::warn!("audio helper: the multimedia scheduler refused \"Pro Audio\"; highest priority instead");
    }
}

/// bandaid (`LARP_APU_AHEAD=1`): a command as queued, to run later in queue order.
#[derive(Clone, Copy)]
enum Cmd {
    Activate(u32),
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

/// bandaid, `LARP_OPUS` (off by default: opus-pure, as before): `lib` decodes with the reference
/// library (libopus 1.5.2, `larp_opus`, built from its sources with its own x86 fast paths chosen at run time);
/// `check` decodes every packet with both, gives the title opus-pure's samples, and counts the packets whose
/// samples differ by more than a small tolerance (two float decoders need not agree bit for bit), by packet size,
/// the first few said. Every 5 s a line says the decodes a second and the microseconds a decode of each path.
enum Dec {
    Pure(OpusDecoder),
    Lib(larp_opus::Decoder),
    Check(OpusDecoder, larp_opus::Decoder, Vec<f32>),
}

/// `LARP_OPUS`: 0 opus-pure, 1 lib, 2 check; read once.
fn opus_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match std::env::var("LARP_OPUS").as_deref().map(str::trim) {
            Ok("lib") => 1,
            Ok("check") => 2,
            _ => 0,
        };
        if m != 0 {
            tracing::info!(mode = if m == 1 { "lib" } else { "check" }, "audio decoder: Opus packets decoded with libopus 1.5.2 (LARP_OPUS)");
        }
        m
    })
}

/// Decodes and their nanoseconds, by path (0 opus-pure, 1 libopus); packets compared, differing, by size class
/// (under 64 bytes, under 256, more).
static DECODES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
static COMPARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIFFER: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

impl Dec {
    fn new(rate: u32, channels: usize) -> Result<Dec, String> {
        let pure = || OpusDecoder::new(rate as i32, channels).map_err(|e| format!("{e:?}"));
        let lib = || larp_opus::Decoder::new(rate, channels).map_err(|e| format!("libopus {}", e.0));
        Ok(match opus_mode() {
            1 => Dec::Lib(lib()?),
            2 => Dec::Check(pure()?, lib()?, Vec::new()),
            _ => Dec::Pure(pure()?),
        })
    }

    fn channels(&self) -> usize {
        match self {
            Dec::Pure(d) | Dec::Check(d, ..) => d.channels(),
            Dec::Lib(d) => d.channels(),
        }
    }

    fn reset_state(&mut self) {
        match self {
            Dec::Pure(d) => {
                let _ = d.reset_state();
            }
            Dec::Lib(d) => {
                let _ = d.reset_state();
            }
            Dec::Check(a, b, _) => {
                let _ = a.reset_state();
                let _ = b.reset_state();
            }
        }
    }

    fn decode(&mut self, packet: &[u8], max: usize, pcm: &mut [f32]) -> Result<usize, String> {
        use std::sync::atomic::Ordering::Relaxed;
        let timed = |path: usize, began: std::time::Instant| {
            DECODES[path * 2].fetch_add(1, Relaxed);
            DECODES[path * 2 + 1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        };
        let r = match self {
            Dec::Pure(d) => {
                let began = std::time::Instant::now();
                let r = d.decode(packet, max, pcm).map_err(|e| format!("{e:?}"));
                timed(0, began);
                r
            }
            Dec::Lib(d) => {
                let began = std::time::Instant::now();
                let r = d.decode(packet, max, pcm).map_err(|e| format!("libopus {}", e.0));
                timed(1, began);
                r
            }
            Dec::Check(a, b, other) => {
                let began = std::time::Instant::now();
                let r = a.decode(packet, max, pcm).map_err(|e| format!("{e:?}"));
                timed(0, began);
                other.resize(pcm.len(), 0.0);
                let began = std::time::Instant::now();
                let s = b.decode(packet, max, other);
                timed(1, began);
                let channels = a.channels();
                COMPARED.fetch_add(1, Relaxed);
                let differs = match (&r, &s) {
                    (Ok(n), Ok(m)) if n == m => {
                        let k = n * channels;
                        pcm[..k].iter().zip(&other[..k]).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max) > 1e-3
                    }
                    (Err(_), Err(_)) => false,
                    _ => true,
                };
                if differs {
                    let class = if packet.len() < 64 { 0 } else if packet.len() < 256 { 1 } else { 2 };
                    if DIFFER[class].fetch_add(1, Relaxed) < 4 {
                        let worst = match (&r, &s) {
                            (Ok(n), Ok(m)) if n == m => {
                                let k = n * channels;
                                pcm[..k].iter().zip(&other[..k]).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max)
                            }
                            _ => f32::NAN,
                        };
                        tracing::warn!(
                            bytes = packet.len(),
                            pure = ?r.as_ref().ok(),
                            lib = ?s.as_ref().ok(),
                            worst,
                            "audio decoder (LARP_OPUS=check): libopus and opus-pure differ on a packet (the first 4 of each size class said)"
                        );
                    }
                }
                r
            }
        };
        opus_report();
        r
    }
}

/// Every 5 s, with `LARP_OPUS` set: the decodes a second and their microseconds, by path, and the check's count.
fn opus_report() {
    use std::sync::atomic::Ordering::Relaxed;
    if opus_mode() == 0 && !par::on() {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    let Some(then) = *last else {
        *last = Some(now);
        return;
    };
    let secs = now.duration_since(then).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    *last = Some(now);
    let w: [u64; 3] = std::array::from_fn(|i| ahead::WAIT[i].swap(0, Relaxed));
    if ahead::on() {
        tracing::info!(
            "larp-Tepes audio waits (LARP_APU_AHEAD; helper {}): the title's dequeues that waited for the layer's thread \
             {:.1} a second, {:.2} ms a second in all, longest {:.0} us",
            if helper_fast() { "fast" } else { "background" },
            w[0] as f64 / secs,
            w[1] as f64 / 1e6 / secs,
            w[2] as f64 / 1e3,
        );
    }
    let d: [f64; 4] = std::array::from_fn(|i| DECODES[i].swap(0, Relaxed) as f64);
    let per = |n: f64, ns: f64| if n > 0.0 { ns / n / 1e3 } else { 0.0 };
    tracing::info!(
        "larp-Tepes opus (LARP_OPUS): commands run ahead by the layer's thread {} and by a dequeue {} since the start, the \
         thread's ms {:.1}, dequeues that waited for the thread {} (LARP_APU_AHEAD); opus-pure {:.0} decodes a second, {:.1} us each; libopus {:.0} a second, {:.1} us each; \
         compared since the start {}, differing {} / {} / {} (under 64 bytes / under 256 / more)",
        ahead::RUN[0].load(Relaxed),
        ahead::RUN[1].load(Relaxed),
        ahead::RUN[2].load(Relaxed) as f64 / 1e6,
        ahead::RUN[3].load(Relaxed),
        d[0] / secs,
        per(d[0], d[1]),
        d[2] / secs,
        per(d[2], d[3]),
        COMPARED.load(Relaxed),
        DIFFER[0].load(Relaxed),
        DIFFER[1].load(Relaxed),
        DIFFER[2].load(Relaxed),
    );
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) }
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::debug!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder: connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        state: Mutex::new(State {
            streams: (0..streams).map(|_| None).collect(),
            queued: vec![0; streams],
            results: VecDeque::new(),
            queued_at: VecDeque::new(),
            commands: 0,
            dequeued: 0,
            pending: VecDeque::new(),
            running: false,
        }),
        ahead: ahead::on(),
        work: Mutex::new((0..streams).map(|_| None).collect()),
    });
    if connection.ahead {
        ahead::listed(std::ptr::from_ref(&*connection) as usize, true);
    }
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // bandaid (`LARP_APU_AHEAD=1`): no thread of ours runs its commands from here on.
    ahead::listed(handle as usize, false);
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    drop(connection.work.lock().unwrap_or_else(|e| e.into_inner()));
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // bandaid (test runs only, `LARP_PAR_APU_DELAY`; off: this one relaxed load): the delay is made
    // here, before the connection's lock is taken, so it holds the calling thread alone and not a
    // thread that dequeues meanwhile.
    let par = par::on();
    if par {
        par::call();
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    if stream >= state.streams.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        if par {
            par::full();
        }
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    // bandaid (`LARP_APU_AHEAD=1`): queued to run off this thread, in order; whoever dequeues its result first runs
    // it here if no thread of ours has yet.
    if connection.ahead {
        let cmd = match id.kind {
            // SAFETY: an activate command is this struct.
            ACTIVATE => Cmd::Activate(unsafe { command.cast::<Activate>().read_unaligned() }.channels),
            DEACTIVATE => Cmd::Deactivate,
            RESET => Cmd::Reset,
            NOTIFY => Cmd::Notify,
            // SAFETY: a process command is this struct.
            PROCESS => Cmd::Process(unsafe { command.cast::<Process>().read_unaligned() }),
            _ => return INVALID_COMMAND,
        };
        state.pending.push_back((cmd, result));
        state.queued[stream] += 1;
        state.commands = state.commands.wrapping_add(1);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(state.commands) };
        }
        drop(state);
        ahead::give(handle as usize);
        if id.options & SIGNAL != 0 && !connection.event.is_null() {
            // SAFETY: our event.
            unsafe { SetEvent(connection.event) };
        }
        return S_OK;
    }
    let decoder = &mut state.streams[stream];
    match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let channels = unsafe { command.cast::<Activate>().read_unaligned() }.channels;
            tracing::trace!(stream, channels, "Opus stream: activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else {
                match decoder_for(channels as usize) {
                    Ok(d) if (1..=2).contains(&channels) => {
                        *decoder = Some(d);
                        S_OK
                    }
                    _ => {
                        odd("Opus stream: activation refused", stream, format_args!("channels={channels}"));
                        E_INVALIDARG
                    }
                }
            };
        }
        DEACTIVATE => {
            if let Some(d) = decoder.take() {
                decoder_done(d);
            }
        }
        RESET => {
            if let Some(d) = decoder {
                d.reset_state();
            }
        }
        NOTIFY => {}
        PROCESS => {
            // SAFETY: a process command is this struct.
            let command = unsafe { command.cast::<Process>().read_unaligned() };
            match decoder {
                Some(d) if par => {
                    let began = std::time::Instant::now();
                    larp_gpu::background_section(|| process(d, connection.options, &command, &mut result));
                    par::decoded(began, result.frames);
                }
                Some(d) => larp_gpu::background_section(|| process(d, connection.options, &command, &mut result)),
                None => {
                    odd("Opus stream: packet for a stream not active", stream, format_args!(""));
                    result.error = INVALID_STREAM;
                }
            }
        }
        _ => return INVALID_COMMAND,
    }
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(result);
    if par {
        state.queued_at.push_back(std::time::Instant::now());
        par::waiting(state.results.len());
    }
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// bandaid: a thread's buffer of decoded frames, taken for one packet and given back at its drop.
struct PcmScratch(Vec<f32>);

thread_local!(static PCM: std::cell::Cell<Vec<f32>> = const { std::cell::Cell::new(Vec::new()) });

impl PcmScratch {
    /// The thread's buffer, `len` zeros (as `vec![0f32; len]` gave).
    fn take(len: usize) -> PcmScratch {
        let mut v = PCM.take();
        v.clear();
        v.resize(len, 0.0);
        PcmScratch(v)
    }
}

impl Drop for PcmScratch {
    fn drop(&mut self) {
        PCM.set(std::mem::take(&mut self.0));
    }
}

/// bandaid: decoders of deactivated streams, reset, kept for the next activations with the same
/// channel count (GIMZZY's fork, as larp-dilih 1.2.3 carries it): a new decoder is a dozen allocations, and a crowd
/// activates many streams at once. A reset decoder is in the state of a new one (libopus `OPUS_RESET_STATE`).
static SPARE_DECODERS: Mutex<Vec<Dec>> = Mutex::new(Vec::new());
const SPARE_MOST: usize = 32;

/// A decoder for `channels`: a spare one if there is one, else a new one.
fn decoder_for(channels: usize) -> Result<Dec, String> {
    let spare = {
        let mut s = SPARE_DECODERS.lock().unwrap_or_else(|e| e.into_inner());
        s.iter().position(|d| d.channels() == channels).map(|i| s.swap_remove(i))
    };
    match spare {
        Some(d) => Ok(d),
        None => Dec::new(48_000, channels),
    }
}

/// A deactivated stream's decoder: reset and kept (up to [`SPARE_MOST`]).
fn decoder_done(mut d: Dec) {
    d.reset_state();
    let mut s = SPARE_DECODERS.lock().unwrap_or_else(|e| e.into_inner());
    if s.len() < SPARE_MOST {
        s.push(d);
    }
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(decoder: &mut Dec, options: u32, command: &Process, result: &mut ApuResult) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    // larpcity 01fc661 (LARP_AUDIO_FIXES): a drain or flush with no input is answered with no frames, not an
    // error (the phone call's voice stream ended on the error).
    if input_length == 0 && !output.is_null() && super::audio::audio_fixes() {
        result.frames = 0;
        result.output_length = 0;
        return;
    }
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    // bandaid: the decoded frames in a buffer kept per thread instead of a 46 KB allocation a packet
    // through the process heap's lock (larpcity 99dfaf281, as larp-dilih 1.2.3 carries it). Zeroed as before.
    let mut pcm = PcmScratch::take(MAX_FRAMES * channels);
    let decoded = match decoder.decode(packet, MAX_FRAMES, &mut pcm.0) {
        Ok(n) => n,
        Err(e) => {
            odd("Opus stream: packet did not decode", command.id.stream as usize, format_args!("bytes={input_length} {e}"));
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm.0[first * channels..(first + frames) * channels];
    // SAFETY: the title's output buffer holds `output_length` bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(output.cast::<f32>(), frames * channels) };
    if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
        for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
            (out[i], out[frames + i]) = (frame[0], frame[1]);
        }
    } else {
        out.copy_from_slice(kept);
    }
    result.frames = frames as u32;
    result.output_length = (frames * channels * 4) as u32;
    if frames == 0 {
        odd(
            "Opus stream: packet gave no frames",
            command.id.stream as usize,
            format_args!(
                "decoded={decoded} first_frame={} frame_count={} output_bytes={output_length}",
                { command.first_frame },
                { command.frame_count }
            ),
        );
    }
}

/// TEMPORARY (phone audio): the first few of each kind of Opus command that gives the title no
/// sound, which the title is otherwise told only by a result's error or length.
fn odd(what: &'static str, stream: usize, detail: std::fmt::Arguments) {
    static SAID: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let count = match said.iter_mut().find(|(w, _)| *w == what) {
        Some((_, n)) => n,
        None => {
            said.push((what, 0));
            &mut said.last_mut().expect("pushed").1
        }
    };
    *count += 1;
    if *count <= 20 || count.is_power_of_two() {
        tracing::debug!(stream, count = *count, "{what}: {detail}");
    }
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    let mut state = lock(connection);
    // bandaid (`LARP_APU_AHEAD=1`): the next result's command not run yet: run here (and what is before it).
    if connection.ahead && state.results.is_empty() && (state.running || !state.pending.is_empty()) && helper_fast() {
        // bandaid (`LARP_AUDIO_HELPER=fast`): the helper lets the `work` lock go after each command; while it holds
        // it, the command it runs is the next result (queue order), so this waits for that result alone.
        drop(state);
        let began = std::time::Instant::now();
        let mut waited = false;
        loop {
            if !lock(connection).results.is_empty() {
                break;
            }
            let decs = match connection.work.try_lock() {
                Ok(g) => Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(mut decs) = decs {
                if lock(connection).results.is_empty() {
                    ahead::run_next(connection, &mut decs, false);
                }
                break;
            }
            waited = true;
            std::thread::yield_now();
        }
        if waited {
            ahead::waited_for(began);
        }
        state = lock(connection);
    } else if connection.ahead && state.results.is_empty() && (state.running || !state.pending.is_empty()) {
        let running = state.running;
        let began = std::time::Instant::now();
        drop(state);
        // (The thread runs the next command now: raised while this waits for it.)
        if running {
            ahead::waited(true);
        }
        let mut decs = connection.work.lock().unwrap_or_else(|e| e.into_inner());
        if running {
            ahead::waited(false);
            ahead::waited_for(began);
        }
        if lock(connection).results.is_empty() {
            ahead::run_next(connection, &mut decs, false);
        }
        drop(decs);
        state = lock(connection);
    }
    let Some(result) = state.results.pop_front() else {
        if par::on() {
            par::empty();
        }
        return PENDING_RESULTS;
    };
    if let Some(at) = state.queued_at.pop_front() {
        par::taken(at);
    }
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    // (bandaid `LARP_APU_AHEAD=1`: a queued command's result is there for the dequeue, which runs it if need be.)
    (state.results.len() + state.pending.len() + usize::from(state.running)) as u32
}

/// bandaid (`LARP_APU_AHEAD=1`, off by default): the title's audio commands (the Opus decodes, about
/// 7.6 ms a frame inside `XApuEnqueueCommand` on the title's busiest worker) are run after the enqueue by a thread of
/// ours at below-normal priority that prefers the slow class (`larp_gpu::background_thread`), in queue order per
/// connection; the dequeue that finds its result not run yet runs it on the title's thread as before (counted). The
/// title keeps the input and output memory of a command until it has dequeued its result (the console's decoder
/// runs commands after the enqueue too), so the order of results and what they hold are as before.
mod ahead {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var("LARP_APU_AHEAD").is_ok_and(|v| v.trim() == "1");
            if on {
                tracing::info!(
                    "audio decoder: commands run after the enqueue on a thread of the layer's, below normal priority, the \
                     slow class preferred; a dequeue that finds one not run runs it (LARP_APU_AHEAD=1)"
                );
            }
            on
        })
    }

    /// Live connections (their addresses) and the line to the thread.
    static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static LINE: std::sync::OnceLock<std::sync::mpsc::Sender<usize>> = std::sync::OnceLock::new();
    /// Commands run by the thread, by a dequeue (the title's thread), and the thread's nanoseconds; and dequeues
    /// that waited for the thread (it raised meanwhile).
    pub(super) static RUN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    /// The thread's handle (to raise it while a dequeue waits for it).
    static WORKER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Dequeues that waited for the thread, their nanoseconds, and the longest, since the last line.
    pub(super) static WAIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    /// A dequeue on the title's thread waited for the thread from `began` until now.
    pub(super) fn waited_for(began: std::time::Instant) {
        let ns = began.elapsed().as_nanos() as u64;
        WAIT[0].fetch_add(1, Relaxed);
        WAIT[1].fetch_add(ns, Relaxed);
        WAIT[2].fetch_max(ns, Relaxed);
    }

    /// A dequeue waits for the command the thread runs: it runs as chain work meanwhile (`up`), then back.
    pub(super) fn waited(up: bool) {
        let h = WORKER.load(Relaxed);
        if h != 0 {
            if up {
                RUN[3].fetch_add(1, Relaxed);
                larp_gpu::DEMAND_RAISED[2].fetch_add(1, Relaxed);
            }
            larp_gpu::waited_thread(h as isize, up, true);
        }
    }

    pub(super) fn listed(connection: usize, live: bool) {
        let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live {
            l.push(connection);
        } else {
            l.retain(|&c| c != connection);
        }
    }

    /// A command of `connection` was queued: the thread runs what it has queued.
    pub(super) fn give(connection: usize) {
        let line = LINE.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<usize>();
            let _ = std::thread::Builder::new().name("larp-apu-ahead".into()).spawn(move || {
                if super::helper_fast() {
                    super::helper_thread();
                    // bandaid (`LARP_AUDIO_HELPER=fast`): one command at a time, the connection's `work` lock let
                    // go after each, so a dequeue waiting for its result waits for one decode, not the batch.
                    while let Ok(c) = rx.recv() {
                        let began = std::time::Instant::now();
                        loop {
                            let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                            if !live.contains(&c) {
                                break;
                            }
                            // SAFETY: as below: a live connection, its `work` lock taken before `LIVE` is let go,
                            // taken again (and `LIVE` checked again) for each command.
                            let connection = unsafe { &*(c as *const Connection) };
                            let mut decs = connection.work.lock().unwrap_or_else(|e| e.into_inner());
                            drop(live);
                            if !run_next(connection, &mut decs, true) {
                                break;
                            }
                        }
                        RUN[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                    }
                    return;
                }
                larp_gpu::background_thread();
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn OpenThread(access: u32, inherit: i32, id: u32) -> isize;
                    fn GetCurrentThreadId() -> u32;
                }
                // THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION: raised while a dequeue waits for it.
                // SAFETY: plain calls.
                WORKER.store(unsafe { OpenThread(0x0060, 0, GetCurrentThreadId()) } as usize, Relaxed);
                // SAFETY: this thread's pseudo handle and a documented priority (below normal).
                unsafe {
                    windows_sys::Win32::System::Threading::SetThreadPriority(
                        windows_sys::Win32::System::Threading::GetCurrentThread(),
                        -1,
                    )
                };
                while let Ok(c) = rx.recv() {
                    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                    if !live.contains(&c) {
                        continue;
                    }
                    // SAFETY: a live connection: its disconnect takes it off `LIVE` and then waits for its `work`
                    // lock, which is taken here before `LIVE` is let go.
                    let connection = unsafe { &*(c as *const Connection) };
                    let mut decs = connection.work.lock().unwrap_or_else(|e| e.into_inner());
                    drop(live);
                    let began = std::time::Instant::now();
                    while run_next(connection, &mut decs, true) {}
                    RUN[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                }
            });
            tx
        });
        let _ = line.send(connection);
    }

    /// Runs the first command of `c` not run yet (the caller holds `decs`, the connection's `work` lock); false if
    /// none was waiting.
    pub(super) fn run_next(c: &Connection, decs: &mut Vec<Option<Dec>>, worker: bool) -> bool {
        let Some((cmd, mut result)) = ({
            let mut st = lock(c);
            let next = st.pending.pop_front();
            st.running = next.is_some();
            next
        }) else {
            return false;
        };
        let stream = result.id.stream as usize;
        if let Some(decoder) = decs.get_mut(stream) {
            match cmd {
                Cmd::Activate(channels) => {
                    tracing::trace!(stream, channels, "Opus stream: activated");
                    result.error = if decoder.is_some() {
                        ALREADY_ACTIVE
                    } else {
                        match decoder_for(channels as usize) {
                            Ok(d) if (1..=2).contains(&channels) => {
                                *decoder = Some(d);
                                S_OK
                            }
                            _ => {
                                odd("Opus stream: activation refused", stream, format_args!("channels={channels}"));
                                E_INVALIDARG
                            }
                        }
                    };
                }
                Cmd::Deactivate => {
                    if let Some(d) = decoder.take() {
                        decoder_done(d);
                    }
                }
                Cmd::Reset => {
                    if let Some(d) = decoder {
                        d.reset_state();
                    }
                }
                Cmd::Notify => {}
                Cmd::Process(command) => match decoder {
                    Some(d) => process(d, c.options, &command, &mut result),
                    None => {
                        odd("Opus stream: packet for a stream not active", stream, format_args!(""));
                        result.error = INVALID_STREAM;
                    }
                },
            }
        }
        RUN[usize::from(!worker)].fetch_add(1, Relaxed);
        let mut st = lock(c);
        st.results.push_back(result);
        st.running = false;
        true
    }
}

/// bandaid (test runs only): `LARP_PAR_APU_DELAY`, off by default (then one relaxed load at each
/// `XApuEnqueueCommand` and at each poll that finds no result).
///
/// The question: the title's busiest worker is the thread that calls `XApuEnqueueCommand` (25 to 29
/// ms of processor a frame, some 7.6 of it the Opus decode made inside the call, 468 to 701 calls a
/// frame); does the frame, or the card's wait, hang on it?
///
/// - `sleep:<ms>`: the calling thread sleeps that long once a frame, at its first call after the
///   layer's frame counter moved (`larp_gpu::frame::current`: the title's frame waits that ended).
///   The core is given up. If the frame stays as long as it was, the frame does not wait for this
///   thread.
/// - `spin:<us>`: the calling thread spins that long at every call. The core stays busy: whether
///   the thread's load pushes the recording threads off their cores.
/// - `count`: no delay, the line alone (the partner of the two).
///
/// One line every five seconds says the calls a frame, the delays made, the thread, and what the
/// title saw of its results: how long each waited before the title took it, how many stood
/// waiting, commands refused for a full stream queue. larp does not see the output device (the
/// title reaches WASAPI itself), so an underrun is not seen here; the seconds of sound decoded a
/// second, against the run without a delay, say whether the title fed its mixer less.
mod par {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    const OFF: u8 = 1;
    const COUNT: u8 = 2;
    const SLEEP: u8 = 3;
    const SPIN: u8 = 4;
    /// 0: not read yet.
    static MODE: AtomicU8 = AtomicU8::new(0);
    static AMOUNT_NS: AtomicU64 = AtomicU64::new(0);
    /// The frame the last sleep was made in.
    static SLEPT_IN: AtomicU64 = AtomicU64::new(0);

    const CALLS: usize = 0;
    const DELAYS: usize = 1;
    const DELAY_NS: usize = 2;
    const PACKETS: usize = 3;
    const DECODE_NS: usize = 4;
    const PCM_FRAMES: usize = 5;
    const FULL: usize = 6;
    const EMPTY: usize = 7;
    const TAKEN: usize = 8;
    const WAITED_NS: usize = 9;
    const OTHER_THREAD: usize = 10;
    const SUMS: usize = 11;
    /// Since the last line.
    static SUM: [AtomicU64; SUMS] = [const { AtomicU64::new(0) }; SUMS];
    static WAITED_MOST_NS: AtomicU64 = AtomicU64::new(0);
    static WAITING_MOST: AtomicU64 = AtomicU64::new(0);
    static THREAD: AtomicU32 = AtomicU32::new(0);
    /// When the last line was written (nanoseconds since the first call, 0: none yet) and the frame then.
    static LINE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    #[inline]
    pub(super) fn on() -> bool {
        match MODE.load(Relaxed) {
            OFF => false,
            0 => first(),
            _ => true,
        }
    }

    #[cold]
    fn first() -> bool {
        let value = std::env::var("LARP_PAR_APU_DELAY").unwrap_or_default();
        let value = value.trim();
        let amount = |prefix: &str, most: f64, scale: f64| {
            value
                .strip_prefix(prefix)
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| (0.0..=most).contains(v))
                .map(|v| (v * scale) as u64)
        };
        let (mode, ns) = if value == "count" {
            (COUNT, 0)
        } else if let Some(ns) = amount("sleep:", 1000.0, 1e6) {
            (SLEEP, ns)
        } else if let Some(ns) = amount("spin:", 100_000.0, 1e3) {
            (SPIN, ns)
        } else {
            if !value.is_empty() {
                tracing::warn!("LARP_PAR_APU_DELAY={value}: neither count, sleep:<ms> (to 1000) nor spin:<us> (to 100000); off");
            }
            (OFF, 0)
        };
        AMOUNT_NS.store(ns, Relaxed);
        MODE.store(mode, Relaxed);
        if mode != OFF {
            tracing::info!("larp-Tepes audio decoder (LARP_PAR_APU_DELAY): {}", said());
        }
        mode != OFF
    }

    fn said() -> String {
        let ns = AMOUNT_NS.load(Relaxed) as f64;
        match MODE.load(Relaxed) {
            SLEEP => format!("the calling thread sleeps {:.1} ms once a frame", ns / 1e6),
            SPIN => format!("the calling thread spins {:.0} us at every call", ns / 1e3),
            _ => "no delay, counted only".to_owned(),
        }
    }

    fn now_ns() -> u64 {
        static FIRST: OnceLock<Instant> = OnceLock::new();
        FIRST.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
    }

    /// At each `XApuEnqueueCommand`, before its lock: the count, the delay, the line when one is due.
    pub(super) fn call() {
        SUM[CALLS].fetch_add(1, Relaxed);
        // SAFETY: no arguments.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let before = THREAD.swap(thread, Relaxed);
        if before != 0 && before != thread {
            SUM[OTHER_THREAD].fetch_add(1, Relaxed);
        }
        let frame = larp_gpu::frame::current();
        let amount = Duration::from_nanos(AMOUNT_NS.load(Relaxed));
        match MODE.load(Relaxed) {
            // (The swap: one sleep a frame whichever thread calls first.)
            SLEEP if SLEPT_IN.swap(frame, Relaxed) != frame => {
                let began = Instant::now();
                std::thread::sleep(amount);
                SUM[DELAYS].fetch_add(1, Relaxed);
                SUM[DELAY_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
            SPIN => {
                let began = Instant::now();
                while began.elapsed() < amount {
                    std::hint::spin_loop();
                }
                SUM[DELAYS].fetch_add(1, Relaxed);
                SUM[DELAY_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
            _ => {}
        }
        line(frame);
    }

    /// A packet's decode that began at `began` gave `frames` PCM frames.
    pub(super) fn decoded(began: Instant, frames: u32) {
        SUM[PACKETS].fetch_add(1, Relaxed);
        SUM[DECODE_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        SUM[PCM_FRAMES].fetch_add(u64::from(frames), Relaxed);
    }

    /// A command was refused: its stream's queue was full of results the title had not taken.
    pub(super) fn full() {
        SUM[FULL].fetch_add(1, Relaxed);
    }

    /// The title asked for a result and none was there.
    pub(super) fn empty() {
        SUM[EMPTY].fetch_add(1, Relaxed);
    }

    /// `n` results stand waiting for the title after a command.
    pub(super) fn waiting(n: usize) {
        WAITING_MOST.fetch_max(n as u64, Relaxed);
    }

    /// The title took a result queued at `at`.
    pub(super) fn taken(at: Instant) {
        let ns = at.elapsed().as_nanos() as u64;
        SUM[TAKEN].fetch_add(1, Relaxed);
        SUM[WAITED_NS].fetch_add(ns, Relaxed);
        WAITED_MOST_NS.fetch_max(ns, Relaxed);
    }

    /// The line, five seconds after the last (the first call starts the count).
    fn line(frame: u64) {
        let now = now_ns();
        let last = LINE[0].load(Relaxed);
        if last != 0 && now < last + 5_000_000_000 {
            return;
        }
        // (One of the threads that see the line due writes it.)
        if LINE[0].compare_exchange(last, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let frames = frame.saturating_sub(LINE[1].swap(frame, Relaxed));
        let sum: [u64; SUMS] = std::array::from_fn(|i| SUM[i].swap(0, Relaxed));
        let (waited_most, waiting_most) = (WAITED_MOST_NS.swap(0, Relaxed), WAITING_MOST.swap(0, Relaxed));
        if last == 0 {
            return;
        }
        let seconds = (now - last) as f64 / 1e9;
        let a_frame = |n: u64| n as f64 / frames.max(1) as f64;
        tracing::info!(
            "larp-Tepes audio decoder (LARP_PAR_APU_DELAY: {}), a frame over {frames} frames in {seconds:.1} s: {:.0} XApuEnqueueCommand \
             calls, {:.0} packets decoded in {:.2} ms, {:.2} s of sound decoded a second; {:.1} delays made, {:.2} ms in them; the calling \
             thread {} ({} calls came from another thread than the call before); results: {:.0} taken, each {:.2} ms after it was \
             queued (the longest {:.1} ms), the most standing at once {waiting_most}; in all {} commands refused for a full stream queue, \
             {} polls found no result",
            said(),
            a_frame(sum[CALLS]),
            a_frame(sum[PACKETS]),
            a_frame(sum[DECODE_NS]) / 1e6,
            sum[PCM_FRAMES] as f64 / 48_000.0 / seconds,
            a_frame(sum[DELAYS]),
            a_frame(sum[DELAY_NS]) / 1e6,
            THREAD.load(Relaxed),
            sum[OTHER_THREAD],
            a_frame(sum[TAKEN]),
            sum[WAITED_NS] as f64 / 1e6 / sum[TAKEN].max(1) as f64,
            waited_most as f64 / 1e6,
            sum[FULL],
            sum[EMPTY],
        );
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod spare_decoders {
    use super::*;

    /// A few Opus packets: CELT silence (20 ms) and two SILK/hybrid-looking frames of noise bytes (may be refused);
    /// the decoder's state after them is what a reset has to undo.
    fn packets() -> Vec<Vec<u8>> {
        let mut v = vec![vec![0xF8, 0xFF, 0xFE]];
        let mut x: u32 = 0x1234_5678;
        for toc in [0x08u8, 0x78, 0xF8] {
            let mut p = vec![toc];
            for _ in 0..60 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                p.push(x as u8);
            }
            v.push(p);
        }
        v
    }

    fn run(d: &mut Dec) -> Vec<Vec<f32>> {
        packets()
            .iter()
            .map(|p| {
                let mut pcm = vec![0f32; MAX_FRAMES * d.channels()];
                match d.decode(p, MAX_FRAMES, &mut pcm) {
                    Ok(n) => pcm[..n * d.channels()].to_vec(),
                    Err(_) => Vec::new(),
                }
            })
            .collect()
    }

    #[test]
    fn a_reset_decoder_decodes_as_a_new_one() {
        for channels in [1usize, 2] {
            let fresh = run(&mut Dec::new(48_000, channels).expect("decoder"));
            let mut used = Dec::new(48_000, channels).expect("decoder");
            let _ = run(&mut used);
            let _ = run(&mut used);
            decoder_done(used);
            let mut again = decoder_for(channels).expect("decoder");
            let second = run(&mut again);
            assert_eq!(fresh.len(), second.len());
            for (a, b) in fresh.iter().zip(&second) {
                assert!(a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()), "channels {channels}");
            }
        }
    }

    #[test]
    fn the_scratch_is_zeroed_as_a_new_vector() {
        {
            let mut s = PcmScratch::take(16);
            s.0.iter_mut().for_each(|v| *v = 1.5);
        }
        let s = PcmScratch::take(32);
        assert!(s.0.len() == 32 && s.0.iter().all(|&v| v == 0.0));
    }
}
