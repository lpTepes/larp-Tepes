//! larp-Tepes: the frame-rate limit the pacer holds at each present, changeable while the game runs.
//!
//! Off by default: the game then runs as fast as the card lets it. A value from the F10 menu (or
//! `LARP_FPS_CAP=<fps>` at the start) makes the pacer in `host.rs` wait for that frame interval,
//! like a limiter of RTSS's kind. Changing it takes effect at the next present.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

/// The limit asked for, in frames a second; 0 is off.
static LIMIT: AtomicU32 = AtomicU32::new(0);
static STARTED: std::sync::Once = std::sync::Once::new();

/// The most a limit can ask for.
const MAX_FPS: f64 = 1000.0;

fn start() {
    STARTED.call_once(|| {
        if let Some(fps) = std::env::var("LARP_FPS_CAP").ok().and_then(|v| v.trim().parse::<f64>().ok()) {
            set(fps);
        }
    });
}

fn set(fps: f64) {
    let v = if fps.is_finite() && fps >= 1.0 { fps.min(MAX_FPS).round() as u32 } else { 0 };
    LIMIT.store(v, Relaxed);
}

/// Asks for a limit in frames a second (0 or less: none); taken at the next present.
pub fn ask(fps: f64) {
    start();
    set(fps);
    match limit() {
        0 => tracing::info!("larp-Tepes frame limit: off"),
        v => tracing::info!("larp-Tepes frame limit: {v} frames a second"),
    }
}

/// The limit in frames a second; 0 is none.
pub fn limit() -> u32 {
    start();
    LIMIT.load(Relaxed)
}

/// The frame interval the limit asks for, or none.
pub(crate) fn interval() -> Option<Duration> {
    match limit() {
        0 => None,
        v => Some(Duration::from_secs_f64(1.0 / f64::from(v))),
    }
}

/// For the settings menu.
pub fn status() -> String {
    match limit() {
        0 => "Off: the game runs as fast as the card lets it.".to_owned(),
        v => format!("Held at {v} frames a second ({:.2} ms a frame).", 1000.0 / f64::from(v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_changes_while_running() {
        set(0.0);
        assert_eq!(interval(), None);
        set(60.0);
        assert_eq!(limit(), 60);
        let ms = interval().unwrap().as_secs_f64() * 1000.0;
        assert!((ms - 16.667).abs() < 0.01);
        set(-5.0);
        assert_eq!(interval(), None);
        set(5000.0);
        assert_eq!(limit(), 1000);
        set(0.0);
    }
}
