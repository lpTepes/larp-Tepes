//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono convolutions of 1024-frame blocks are computed on the CPU ([`conv`]):
//! the only streams the title activates (one wet-only convolution on each
//! channel of its two reverb submixes; four 256-frame mixer blocks make one
//! command, gains 1 and 1, input and output apart). The impulse response is
//! the title's wave asset as stored, in the coprocessor's own layout:
//! 2048-float partitions of interleaved complex bins (a last partition
//! starting with the word 0xFFFFACE1 is a marker, not response), convolved
//! with a ring of the input blocks' spectra. The title's code computes no
//! transform, so the layout is read off the assets, not off the code.
// shortcut: stereo and 512-frame convolutions, and the other block
// transforms, are not computed (the title activates none); their outputs
// are zeros. A command is computed where it is submitted, on the title's
// mixer thread.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;

/// Impulse response partitions of the convolutions active now, for the audio minute line
/// (`super::audio`). Not counted in this tree's convolver: always 0.
pub(crate) fn partitions() -> u32 {
    0
}

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    /// A mono convolution of 1024-frame blocks, computed here ([`conv`]);
    /// `None` for every other stream, whose output is silence.
    conv: Option<conv::Convolver>,
    /// bandaid (`LARP_DSP_AHEAD=1`): the convolution and the one command not yet computed, which a thread of
    /// ours computes after the submit ([`ahead`]); `conv` is `None` then.
    inner: Mutex<(Option<conv::Convolver>, Option<ahead::Job>)>,
}

/// CPU convolution of mono 1024-frame blocks with a partitioned
/// frequency-domain impulse response.
pub mod conv {
    use std::sync::OnceLock;

    /// Frames in one block.
    pub const BLOCK: usize = 1024;
    /// The transform's size, and the floats in one impulse response
    /// partition (bins 0..1024, interleaved re/im).
    const N: usize = 2 * BLOCK;
    /// The first word of a trailing partition that is not response.
    const MARKER: u32 = 0xFFFF_ACE1;

    type C = (f32, f32);

    struct Fft {
        /// `(cos, sin)` of 2πk/N for k in 0..N/2.
        twiddles: Vec<C>,
        reversed: Vec<u32>,
    }

    fn fft() -> &'static Fft {
        static FFT: OnceLock<Fft> = OnceLock::new();
        FFT.get_or_init(|| {
            let bits = N.trailing_zeros();
            Fft {
                twiddles: (0..N / 2)
                    .map(|k| {
                        let a = 2.0 * std::f64::consts::PI * k as f64 / N as f64;
                        (a.cos() as f32, a.sin() as f32)
                    })
                    .collect(),
                reversed: (0..N as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
            }
        })
    }

    impl Fft {
        /// In place, unnormalized: forward with e^(-2πi kn/N), inverse
        /// with e^(+2πi kn/N).
        fn run(&self, buf: &mut [C], inverse: bool) {
            for i in 0..N {
                let j = self.reversed[i] as usize;
                if i < j {
                    buf.swap(i, j);
                }
            }
            let mut len = 2;
            while len <= N {
                let half = len / 2;
                let step = N / len;
                for start in (0..N).step_by(len) {
                    for j in 0..half {
                        let (c, s) = self.twiddles[j * step];
                        let (wr, wi) = if inverse { (c, s) } else { (c, -s) };
                        let (br, bi) = buf[start + j + half];
                        let t = (br * wr - bi * wi, br * wi + bi * wr);
                        let a = buf[start + j];
                        buf[start + j] = (a.0 + t.0, a.1 + t.1);
                        buf[start + j + half] = (a.0 - t.0, a.1 - t.1);
                    }
                }
                len *= 2;
            }
        }
    }

    pub struct Convolver {
        /// The response's partitions, `N` floats each.
        ir: Vec<f32>,
        /// The last `partitions` input spectra (bins 0..1024, interleaved),
        /// the newest at `pos`.
        ring: Vec<f32>,
        pos: usize,
        partitions: usize,
        work: Vec<C>,
        acc: Vec<C>,
    }

    impl Convolver {
        /// From the title's impulse response; `None` if it holds no whole
        /// partition of response.
        pub fn new(ir: &[f32]) -> Option<Self> {
            let mut partitions = ir.len() / N;
            if partitions > 0 && ir[(partitions - 1) * N].to_bits() == MARKER {
                partitions -= 1;
            }
            (partitions > 0).then(|| Self {
                ir: ir[..partitions * N].to_vec(),
                ring: vec![0.0; partitions * N],
                pos: 0,
                partitions,
                work: vec![(0.0, 0.0); N],
                acc: vec![(0.0, 0.0); BLOCK],
            })
        }

        /// One block: `output` is the convolution's newest 1024 samples,
        /// scaled by the gain ramping from `gains[0]` to `gains[1]`.
        pub fn process(&mut self, input: &[f32; BLOCK], gains: [f32; 2], output: &mut [f32]) {
            let fft = fft();
            let work = &mut self.work;
            for (w, &x) in work[..BLOCK].iter_mut().zip(input) {
                *w = (x, 0.0);
            }
            work[BLOCK..].fill((0.0, 0.0));
            fft.run(work, false);
            let slot = &mut self.ring[self.pos * N..][..N];
            for (b, &(re, im)) in work[..BLOCK].iter().enumerate() {
                slot[2 * b] = re;
                slot[2 * b + 1] = im;
            }

            self.acc.fill((0.0, 0.0));
            for k in 0..self.partitions {
                let t = (self.pos + self.partitions - k) % self.partitions;
                let x = &self.ring[t * N..][..N];
                let h = &self.ir[k * N..][..N];
                for (b, acc) in self.acc.iter_mut().enumerate() {
                    let (xr, xi) = (x[2 * b], x[2 * b + 1]);
                    let (hr, hi) = (h[2 * b], h[2 * b + 1]);
                    acc.0 += xr * hr - xi * hi;
                    acc.1 += xr * hi + xi * hr;
                }
            }

            work[..BLOCK].copy_from_slice(&self.acc);
            work[BLOCK] = (0.0, 0.0);
            for b in 1..BLOCK {
                let (re, im) = self.acc[b];
                work[N - b] = (re, -im);
            }
            fft.run(work, true);

            let scale = 2.0 / N as f32;
            let [g0, g1] = gains;
            for (i, out) in output[..BLOCK].iter_mut().enumerate() {
                let g = g0 + (g1 - g0) * i as f32 / BLOCK as f32;
                *out = work[BLOCK + i].0 * scale * g;
            }
            self.pos = (self.pos + 1) % self.partitions;
        }
    }
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    // `LARP_AUDIO_REVERB=0`: the convolutions are wet only, so silence takes the reverb out.
    let conv = if super::audio::reverb() && kind == CONVOLUTION && channels == 1 && frames == conv::BLOCK as u32 {
        let (ir, ir_floats) = (desc.ir, desc.ir_floats);
        // SAFETY: the title's impulse response, `ir_floats` floats, read
        // (copied) here at activation as the hardware takes it.
        let ir = (!ir.is_null() && ir_floats != 0)
            .then(|| unsafe { std::slice::from_raw_parts(ir, ir_floats as usize) });
        ir.and_then(conv::Convolver::new)
    } else {
        None
    };
    let (conv, inner) = if ahead::on() { (None, conv) } else { (conv, None) };
    let new = Box::new(Stream {
        dsp,
        conv,
        inner: Mutex::new((inner, None)),
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        let raw = Box::into_raw(new);
        if ahead::on() {
            ahead::listed(raw as usize, true);
        }
        stream.write(raw);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // bandaid (`LARP_DSP_AHEAD=1`): no thread of ours computes for it from here on.
    ahead::listed(stream as usize, false);
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    drop(stream.inner.lock().unwrap_or_else(|e| e.into_inner()));
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Completes the command at once: a mono 1024-frame convolution's output is
/// computed ([`conv`]); any other stream's is silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // bandaid (`LARP_DSP_AHEAD=1`): a convolution's command is computed after the submit by a thread of ours.
    if ahead::on() {
        // SAFETY: a stream from `XDspActivate`, the title's command.
        let (s, c) = unsafe { (&*stream, &*command) };
        if let Some(next) = ahead::submit(s, stream as usize, c) {
            if !ticket.is_null() {
                // SAFETY: optional out parameter.
                unsafe { ticket.write(next) };
            }
            return S_OK;
        }
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    if !command.output.is_null() {
        if let (Some(c), false) = (stream.conv.as_mut(), command.input.is_null()) {
            // SAFETY: the title's input and output buffers each hold one
            // block of the stream (1024 mono frames) and are apart.
            let (input, output) = unsafe {
                (
                    &*command.input.cast::<[f32; conv::BLOCK]>(),
                    std::slice::from_raw_parts_mut(command.output, conv::BLOCK),
                )
            };
            // bandaid: timed for the line below (`LARP_PAR_WAITS=1`).
            let began = par_on().then(std::time::Instant::now);
            c.process(input, command.gains, output);
            if let Some(began) = began {
                reverb_done(began);
            }
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    // The output is written before the status says the command completed.
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    let status = &mut *stream.status;
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

/// bandaid (`LARP_DSP_AHEAD=1`, off by default): the convolution of a submitted block (the
/// title's reverb, about 2 ms a frame on the title's mixer thread) is computed by a thread of ours after the
/// submit: its input is copied at the submit, the status says submitted, and the thread writes the output and then
/// the status's completed ticket (the title looks at the status one block later, as at the console's coprocessor).
/// A block still not computed when the stream's next one is submitted is computed there first, on the title's thread
/// (counted: "late"). Streams that are not a convolution are done at once as before.
mod ahead {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var("LARP_DSP_AHEAD").is_ok_and(|v| v.trim() == "1");
            if on {
                tracing::info!(
                    "audio DSP: convolutions computed after the submit on a thread of the layer's, below normal priority, \
                     the slow class preferred; a block not done by the stream's next submit is done there (LARP_DSP_AHEAD=1)"
                );
            }
            on
        })
    }

    /// A submitted block not computed yet.
    pub(crate) struct Job {
        input: Box<[f32; conv::BLOCK]>,
        gains: [f32; 2],
        output: usize,
        ticket: u32,
    }

    static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static LINE: std::sync::OnceLock<std::sync::mpsc::Sender<usize>> = std::sync::OnceLock::new();
    /// Blocks computed by the thread, late ones computed at the next submit, the thread's nanoseconds.
    static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    pub(super) fn listed(stream: usize, live: bool) {
        let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live {
            l.push(stream);
        } else {
            l.retain(|&s| s != stream);
        }
    }

    /// Computes `job` with `c` and completes it in `status`.
    fn run(c: &mut conv::Convolver, job: Job, status: *mut Status) {
        // SAFETY: the title keeps a command's output buffer, one block, until it has seen the command complete.
        let output = unsafe { std::slice::from_raw_parts_mut(job.output as *mut f32, conv::BLOCK) };
        c.process(&job.input, job.gains, output);
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        // SAFETY: the stream's status block, read by title code on other threads.
        unsafe { std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).completed), job.ticket) };
    }

    /// The submit of `command` to stream `s` (at `addr`) for a convolution: its ticket, or `None` when this
    /// stream is not done here (the caller does it as before).
    pub(super) fn submit(s: &Stream, addr: usize, command: &Command) -> Option<u32> {
        if command.output.is_null() || command.input.is_null() {
            return None;
        }
        let status = std::ptr::from_ref(&*s.status).cast_mut();
        let mut inner = s.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (conv, pending) = &mut *inner;
        let conv = conv.as_mut()?;
        if let Some(late) = pending.take() {
            N[1].fetch_add(1, Relaxed);
            run(conv, late, status);
        }
        // SAFETY: the title's input buffer holds one block of the stream; copied now.
        let input = Box::new(unsafe { *command.input.cast::<[f32; conv::BLOCK]>() });
        // SAFETY: the status block, read by title code on other threads.
        let next = unsafe { std::ptr::read_volatile(std::ptr::addr_of!((*status).submitted)) }.wrapping_add(1);
        *pending = Some(Job { input, gains: command.gains, output: command.output as usize, ticket: next });
        // SAFETY: as above.
        unsafe {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).submitted), next);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).result), S_OK);
        }
        drop(inner);
        let line = LINE.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<usize>();
            let _ = std::thread::Builder::new().name("larp-dsp-ahead".into()).spawn(move || {
                if crate::modules::apu::helper_fast() {
                    // bandaid (`LARP_AUDIO_HELPER=fast`): "Pro Audio", any processor.
                    crate::modules::apu::helper_thread();
                } else {
                    larp_gpu::background_thread();
                    // SAFETY: this thread's pseudo handle and a documented priority (below normal).
                    unsafe {
                        windows_sys::Win32::System::Threading::SetThreadPriority(
                            windows_sys::Win32::System::Threading::GetCurrentThread(),
                            -1,
                        )
                    };
                }
                while let Ok(a) = rx.recv() {
                    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                    if !live.contains(&a) {
                        continue;
                    }
                    // SAFETY: a live stream: its deactivation takes it off `LIVE` and then waits for its `inner`
                    // lock, taken here before `LIVE` is let go.
                    let stream = unsafe { &*(a as *const Stream) };
                    let mut inner = stream.inner.lock().unwrap_or_else(|e| e.into_inner());
                    drop(live);
                    let (conv, pending) = &mut *inner;
                    if let (Some(c), Some(job)) = (conv.as_mut(), pending.take()) {
                        let began = std::time::Instant::now();
                        run(c, job, std::ptr::from_ref(&*stream.status).cast_mut());
                        N[0].fetch_add(1, Relaxed);
                        N[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                        report();
                    }
                }
            });
            tx
        });
        let _ = line.send(addr);
        Some(next)
    }

    /// Every 5 s with `LARP_PAR_WAITS=1`: the blocks computed ahead and late.
    fn report() {
        static SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        if !par_on() {
            return;
        }
        let Ok(mut since) = SINCE.try_lock() else { return };
        let now = std::time::Instant::now();
        let then = *since.get_or_insert(now);
        let secs = now.duration_since(then).as_secs_f64();
        if secs < 5.0 {
            return;
        }
        *since = Some(now);
        let v: Vec<f64> = N.iter().map(|n| n.swap(0, Relaxed) as f64).collect();
        tracing::info!(
            "larp-Tepes reverb ahead (LARP_DSP_AHEAD=1): {:.0} blocks a second computed by the layer's thread ({:.1} us \
             each), {:.1} a second late (computed at the stream's next submit)",
            v[0] / secs,
            if v[0] > 0.0 { v[2] / v[0] / 1e3 } else { 0.0 },
            v[1] / secs,
        );
    }
}

/// bandaid: `LARP_PAR_WAITS=1`, read once.
fn par_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PAR_WAITS").is_ok_and(|v| v.trim() == "1"))
}

/// bandaid: the convolutions computed (the title's reverb, on the title's mixer thread that submits them) and
/// their nanoseconds; a line every 5 s.
fn reverb_done(began: std::time::Instant) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static N: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    static SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    N[0].fetch_add(1, Relaxed);
    N[1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    let Ok(mut since) = SINCE.try_lock() else { return };
    let now = std::time::Instant::now();
    let then = *since.get_or_insert(now);
    let secs = now.duration_since(then).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    *since = Some(now);
    let (n, ns) = (N[0].swap(0, Relaxed) as f64, N[1].swap(0, Relaxed) as f64);
    tracing::info!(
        "larp-Tepes reverb (LARP_PAR_WAITS): {:.0} convolution blocks a second, {:.1} us each, {:.2} ms of processor a second on the submitting thread",
        n / secs,
        if n > 0.0 { ns / n / 1e3 } else { 0.0 },
        ns / 1e6 / secs
    );
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}
