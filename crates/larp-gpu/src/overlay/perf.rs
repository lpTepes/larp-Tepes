//! The performance panel, in the output's top left corner
//! ([`super::show_in_corner`]): the title's frame rate and frame time over
//! the last second (with the rate frame generation presents at, while it
//! runs, in brackets after the title's) and a graph of the last frames'
//! times, the same pair
//! for the slowest hundredth and thousandth of ALL the frames since the game
//! started (larp-Tepes: a histogram kept from the first present to the close,
//! whether or not the panel shows) and for the longest of them, how busy the card is and what a frame copies, the
//! process's and the card's memory (the card's as use / the limit of the
//! kept textures / budget), what of the card's memory each of the layer's
//! pools holds (`crate::hostmem`), and the host pipelines made and being
//! made. Toggled with F9 (`larp_hle`'s
//! gameinput), shown from the start with `LARP_PERF_OVERLAY=1`. The
//! settings menu, in the middle, shows beside it.
//!
//! Hidden, a present reads one atomic here. Shown, each of the title's
//! frames at the host's present notes its time ([`frame`]), and four times a
//! second the panel is made anew from counts kept elsewhere: atomics, the
//! frame line's per-second figures ([`second`]) and the system's memory
//! queries; no lock of the submission path is taken.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Toggles of the panel so far, odd while it shows; [`UNREAD`] until the
/// environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let on = std::env::var("LARP_PERF_OVERLAY").is_ok_and(|v| !matches!(v.trim(), "" | "0"));
    let _ = TOGGLES.compare_exchange(UNREAD, u32::from(on), Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// Shows the panel if it is hidden, hides it if it shows.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    if TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1) % 2 == 0 {
        super::hide_corner();
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// Frames shown by a present beyond the one it was given: those Streamline's
/// frame generation adds to it (`crate::skodar`).
pub(crate) fn presented_more(n: u64) {
    PRESENTS.fetch_add(n, Ordering::Relaxed);
}

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent, and the megabytes of title
/// memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);
/// The frame line's clock of the card, per frame of its last second, as f32
/// bits (NaN before the first): the card's time (the frame's less the card's
/// idle), the processor's (the frame's less the submitting thread's wait for
/// the card), and the card's idle time (nothing of ours queued).
static GPU_MS: AtomicU32 = AtomicU32::new(u32::MAX);
static CPU_MS: AtomicU32 = AtomicU32::new(u32::MAX);
static IDLE_MS: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter):
/// also the frame's time and, per frame, the card's idle time and the
/// submitting thread's wait for the card, all in milliseconds.
pub(crate) fn second(busy_percent: f64, copied_mb: f64, frame_ms: f64, idle_ms: f64, stood_ms: f64) {
    BUSY.store((busy_percent as f32).to_bits(), Ordering::Relaxed);
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
    if frame_ms > 0.0 {
        let idle = idle_ms.clamp(0.0, frame_ms);
        GPU_MS.store(((frame_ms - idle) as f32).to_bits(), Ordering::Relaxed);
        CPU_MS.store(((frame_ms - stood_ms.clamp(0.0, frame_ms)) as f32).to_bits(), Ordering::Relaxed);
        IDLE_MS.store((idle as f32).to_bits(), Ordering::Relaxed);
    }
}

/// The process's processor time over the last half second or more, as a share of all the PC's processors in percent
/// (f32 bits, NaN before the second sample), and the sample it was measured from (when, processor time in 100 ns).
static CPU_SHARE: AtomicU32 = AtomicU32::new(u32::MAX);
static CPU_SAMPLE: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);

/// [`CPU_SHARE`], measured again when half a second has passed since its sample.
fn cpu_share() -> f32 {
    use windows_sys::Win32::Foundation::FILETIME;
    let now = std::time::Instant::now();
    let mut sample = CPU_SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
    if sample.is_none_or(|(at, _)| now.duration_since(at).as_millis() >= 500) {
        let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: a plain query of our own process.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::GetProcessTimes(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                created,
                exited,
                kernel,
                user,
            )
        } != 0;
        if ok {
            let v = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
            let busy = v(&times[2]) + v(&times[3]);
            if let Some((at, before)) = *sample {
                let processors = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
                let wall = now.duration_since(at).as_secs_f64() * 1e7 * processors;
                let share = (busy.saturating_sub(before) as f64 / wall * 100.0).clamp(0.0, 100.0);
                CPU_SHARE.store((share as f32).to_bits(), Ordering::Relaxed);
            }
            *sample = Some((now, busy));
        }
    }
    f32::from_bits(CPU_SHARE.load(Ordering::Relaxed))
}

pub(crate) use sampler::{frame, refresh};

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use crate::hostmem::{Place, Pool};
    use super::{BUSY, COPIED, CPU_MS, GPU_MS, IDLE_MS, Ordering, PRESENTS, TOGGLES, cpu_share, toggles};

    /// The panel's width in characters. The graph has a bar for each three
    /// pixels of it before scaling ([`GRAPH`] frames).
    const COLUMNS: u16 = 30;
    const GRAPH: usize = COLUMNS as usize * 4;
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The lows have a figure from this many frames on.
    const LOWS_LEAST: usize = 100;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`TOGGLES`] it was started at: shown again, it starts anew.
        toggles: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, u64)>,
    }

    /// larp-Tepes: the times of all the title's frames from the first present to the close, as a
    /// histogram (0.05 ms steps up to 100 ms, 1 ms steps to 10 s), so the lows are of the whole
    /// session and not of the last minute.
    mod session {
        use std::sync::{Mutex, MutexGuard};
        use std::time::Instant;

        const FINE: usize = 2000;
        const COARSE: usize = 9900;
        const BINS: usize = FINE + COARSE;

        struct Session {
            last: Option<Instant>,
            count: Vec<u64>,
            sum: Vec<f64>,
            frames: u64,
            longest: f32,
        }

        static SESSION: Mutex<Option<Session>> = Mutex::new(None);

        fn lock() -> MutexGuard<'static, Option<Session>> {
            SESSION.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn bin(ms: f32) -> usize {
            if ms < 100.0 { (ms / 0.05) as usize } else { FINE + (((ms - 100.0) as usize).min(COARSE - 1)) }
        }

        impl Session {
            fn new() -> Session {
                Session { last: None, count: vec![0; BINS], sum: vec![0.0; BINS], frames: 0, longest: 0.0 }
            }

            fn add(&mut self, ms: f32) {
                let i = bin(ms.max(0.0)).min(BINS - 1);
                self.count[i] += 1;
                self.sum[i] += f64::from(ms);
                self.frames += 1;
                self.longest = self.longest.max(ms);
            }

            /// The mean time of the slowest `share` of the frames (at least one).
            fn mean_of_slowest(&self, share: f64) -> f32 {
                let k = ((self.frames as f64 * share).ceil() as u64).max(1);
                let (mut need, mut total) = (k, 0.0f64);
                for i in (0..BINS).rev() {
                    let c = self.count[i];
                    if c == 0 {
                        continue;
                    }
                    let take = c.min(need);
                    total += self.sum[i] * (take as f64 / c as f64);
                    need -= take;
                    if need == 0 {
                        break;
                    }
                }
                (total / k as f64) as f32
            }
        }

        /// A frame reached the present at `now`.
        pub(super) fn note(now: Instant) {
            let mut held = lock();
            let s = held.get_or_insert_with(Session::new);
            if let Some(last) = s.last.replace(now) {
                s.add(now.duration_since(last).as_secs_f32() * 1000.0);
            }
        }

        /// The frames so far, the mean times of the slowest hundredth and thousandth, and the longest.
        pub(super) fn lows() -> Option<(u64, f32, f32, f32)> {
            let held = lock();
            let s = held.as_ref()?;
            Some((s.frames, s.mean_of_slowest(0.01), s.mean_of_slowest(0.001), s.longest))
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn lows_are_of_all_the_frames() {
                let mut s = Session::new();
                for _ in 0..990 {
                    s.add(10.0);
                }
                for _ in 0..10 {
                    s.add(50.0);
                }
                assert_eq!(s.frames, 1000);
                assert!((s.mean_of_slowest(0.01) - 50.0).abs() < 0.1);
                assert!((s.mean_of_slowest(0.001) - 50.0).abs() < 0.1);
                assert!((s.longest - 50.0).abs() < 0.001);
                s.add(2000.0);
                // 1001 frames: the slowest thousandth is 2 frames (2000 and 50 ms), the worst one alone 2000.
                assert!((s.mean_of_slowest(0.001) - 1025.0).abs() < 1.0);
                assert!((s.mean_of_slowest(0.0001) - 2000.0).abs() < 1.0);
            }
        }
    }
    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    pub(crate) fn frame() {
        // larp-Tepes: the session's frame times are kept whether the panel shows or not.
        session::note(Instant::now());
        if toggles() % 2 == 0 {
            return;
        }
        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if t % 2 == 0 {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.toggles != t) {
            *held = Some(Sampler {
                toggles: t,
                last: now,
                times: VecDeque::with_capacity(GRAPH + 1),
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
            });
        }
        let s = held.as_mut().expect("made above");
        if s.refreshed.is_some() {
            let ms = now.duration_since(s.last).as_secs_f32() * 1000.0;
            s.times.push_back(ms);
            if s.times.len() > GRAPH {
                s.times.pop_front();
            }
        }
        s.last = now;
        if s.refreshed.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        s.refreshed = Some(now);
        s.presents.push_back((now, PRESENTS.load(Ordering::Relaxed)));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        // bandaid, `LARP_OVERLAY_THREAD=1`: made on the overlay's thread,
        // not on the present's.
        if super::super::on_thread() {
            DUE.store(true, Ordering::Release);
            drop(held);
            super::super::wake_drawer();
            return;
        }
        super::super::show_in_corner(s.panel());
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(COLUMNS.saturating_sub(text.chars().count() as u16), text, tone)
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Dim), right(value, tone)],
        }
    }

    /// A frame time as the rate it makes and itself, in the columns every
    /// such row shares: "<rate> fps  <time> ms", the time with a decimal
    /// under 100 ms.
    fn rate_and_time(ms: f32) -> String {
        let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / ms.max(0.001))
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The rate frame generation presents at, in the head.
    const GENERATED: [u8; 3] = [132, 204, 148];

    /// The card's and the processor's busy bars, in larp's blue as the frame bars.
    const BUSY_BAR: [u8; 3] = [146, 210, 255];

    /// A bar of `percent` (0 to 100) of the panel's width under a row, in [`BUSY_BAR`]; none if not known.
    fn busy_bar(rows: &mut Vec<Row>, percent: f32) {
        if percent.is_nan() {
            return;
        }
        let share = (percent.clamp(0.0, 100.0) / 100.0 * f32::from(u16::MAX)) as u16;
        rows.push(Row { band: Band::Meter { parts: vec![(share, BUSY_BAR)], mark: None, thick: 3 }, spans: Vec::new() });
    }

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more, its name in its
    /// colour and its size, with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> =
            a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push(("heaps' free space", a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share = |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
            parts.insert(at, ("named by no pool", unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push(("the smaller ones", small, OTHER));
        }
        for (name, bytes, c) in parts {
            // The remainder's name in the panel's dim tone: its colour is
            // dimmer, as its bar's place is.
            let tone = if c == UNNAMED { Tone::Dim } else { Tone::Rgb(c) };
            let spans = vec![span(0, name, tone), right(size(bytes), Tone::Text)];
            rows.push(Row { band: Band::Plain, spans });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    /// bandaid, `LARP_OVERLAY_THREAD=1`: a refresh [`frame`] left to the
    /// overlay's thread ([`refresh`]).
    static DUE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// On the overlay's thread (`super::super::drawer`): the panel made anew
    /// if [`frame`] found it due, under the sampler's lock (so a panel made
    /// as it is hidden is not shown after, as in [`frame`]).
    pub(crate) fn refresh() {
        if !DUE.swap(false, Ordering::AcqRel) {
            return;
        }
        let held = lock();
        if TOGGLES.load(Ordering::Acquire) % 2 == 0 {
            return;
        }
        if let Some(s) = held.as_ref() {
            super::super::show_in_corner(s.panel());
        }
    }

    impl Sampler {
        fn panel(&self) -> Panel {
            // The title's frames: the last second's rate, large, and its
            // frame time; after the rate, in brackets, what the swap chain
            // was given while frame generation runs.
            let each = crate::dlssfg::generated_each();
            let shown = match (self.presents.front(), self.presents.back()) {
                (Some(&(t0, c0)), Some(&(t1, c1))) if each > 0 && t1 > t0 => {
                    Some((c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64())
                }
                _ => None,
            };
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            let mut head = Vec::new();
            if n > 0 {
                let rate = format!("{:.0}", n as f32 * 1000.0 / sum);
                let mut after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                if let Some(shown) = shown {
                    let shown = format!("({shown:.0})");
                    let width = shown.chars().count() as u16;
                    head.push(span(after, shown, Tone::Rgb(GENERATED)));
                    after += width + 1;
                }
                head.push(span(after, "fps", Tone::Dim));
                head.push(right(format!("{:.1} ms", sum / n as f32), Tone::Value));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            let mut rows = vec![Row { band: Band::Head, spans: head }];
            // The frames' times, a bar each, the top of the graph the
            // longest (at least 33.3 ms, a frame at 30 fps); one more than
            // half again as long as the median is a hitch.
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms > 1.5 * median { Tone::Fixed } else { Tone::Value };
                    ((ms / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // larp-Tepes: every frame since the game started, to the close: the
            // slowest hundredth and the slowest thousandth of them, each as the
            // mean of those frames' times (at least one frame), and the longest.
            if let Some((frames, one, tenth, longest)) = session::lows() {
                if frames >= LOWS_LEAST as u64 {
                    rows.push(line("1% low", rate_and_time(one), Tone::Value));
                    rows.push(line("0.1% low", rate_and_time(tenth), Tone::Value));
                    rows.push(line("longest", rate_and_time(longest), Tone::Dim));
                } else {
                    for label in ["1% low", "0.1% low", "longest"] {
                        rows.push(line(label, "-", Tone::Dim));
                    }
                }
            }
            // The card's last second, from the frame line: how busy it was and
            // what a frame copied, then the card's and the processor's time a
            // frame, apart, and the card's idle time (`host`'s clock of the
            // card), their ms under the frame times' above.
            let [busy, copied] = [&BUSY, &COPIED].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            let [cpu, gpu, idle] = [&CPU_MS, &GPU_MS, &IDLE_MS].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            let ms = |v: f32| if v.is_nan() { "-".to_owned() } else { format!("{v:>6.1} ms") };
            if !busy.is_nan() || !gpu.is_nan() {
                let load = if busy.is_nan() { String::new() } else { format!("{busy:.0}% {copied:.0} MB/frame ") };
                rows.push(line("GPU", format!("{load}{}", ms(gpu)), Tone::Value));
                busy_bar(&mut rows, busy);
            }
            // The process's processor share of the whole PC's, and its bar.
            let share = cpu_share();
            if !gpu.is_nan() || !share.is_nan() {
                let pct = if share.is_nan() { String::new() } else { format!("all {share:.0}% ") };
                // Red when the processor's time a frame is longer than the card's: the frame waits on the processor.
                // The share in white, the time alone in red.
                let tone = if cpu > gpu { Tone::Fixed } else { Tone::Value };
                let time = ms(cpu);
                let at = COLUMNS.saturating_sub((time.chars().count() + pct.chars().count()) as u16);
                rows.push(Row {
                    band: Band::Plain,
                    spans: vec![span(0, "CPU", Tone::Dim), span(at, pct, Tone::Value), right(time, tone)],
                });
                busy_bar(&mut rows, share);
            }
            if !gpu.is_nan() {
                rows.push(line("GPU idle", ms(idle), Tone::Value));
            }
            // Memory: the process's private memory in the PC's physical
            // memory (`crate::host::private_resident`); the card's own memory in
            // use, the target the layer aims to stay under
            // (`crate::cardmem`) and the budget, then that memory by the
            // layer's pools ([`memory`]); and the PC's memory shared with
            // the card once it is used.
            rows.push(line("RAM", format!("{:.1} GB", gb(crate::host::private_resident())), Tone::Value));
            if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
                let over = |group: [u64; 4]| if group[1] > group[0] { Tone::Fixed } else { Tone::Value };
                let target = crate::cardmem::figures().map_or(g[0][0], |f| f.target());
                rows.push(line("VRAM", format!("{:.1} / {:.1} / {:.1} GB", gb(g[0][1]), gb(target), gb(g[0][0])), over(g[0])));
                memory(&mut rows, g[0][0], g[0][1]);
                if g[1][1] >= 1 << 29 {
                    rows.push(line("shared", format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])), over(g[1])));
                }
            }
            // Host pipelines made and loaded so far; and, while any is being
            // made, those being made now and those queued behind them (the
            // queue's count holds both).
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line("pipelines", format!("{}", made + loaded), Tone::Value));
            if waiting > 0 {
                rows.push(line("compiling", format!("{making} now, {} queued", waiting.saturating_sub(making)), Tone::Fixed));
            }
            Panel { columns: COLUMNS, rows }
        }
    }
}
