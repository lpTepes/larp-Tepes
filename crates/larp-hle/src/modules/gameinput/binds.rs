//! `controls.ini`'s bindings for the keyboard and mouse pad (`mouse.rs`): which keys,
//! mouse buttons and wheel notches press which pad input, and how.
//!
//! A line is `action = keys | how`: keys separated by commas (`Ctrl, C`), each a
//! key (A-Z, 0-9, F1-F24, Num0-Num9, Space, Shift, Ctrl, Alt, Tab, Enter, Esc,
//! Backspace, CapsLock, Up/Down/Left/Right, Insert, Delete, Home, End, PgUp, PgDn,
//! `; = , - . / ` [ \ ] '` or their names Semicolon .. Quote), a mouse button
//! (Mouse1-Mouse5) or a wheel notch (WheelUp, WheelDown); nothing leaves the
//! action unbound. How: `held` (the pad input while the key is, the default), `tap`
//! (a short press for each press of the key), `long` (held at least `long_press_ms`,
//! 600, for each press) or `toggle` (each press switches it on or off).
//!
//! The defaults follow the owner's keymap (`keymap.ini` of another larp build's F11
//! mapper, preset 6: its [general], [foot] and [menu] keys). `profile = classic` starts
//! from larpcity's Classic PC layout instead ([`CLASSIC`], larpcity b2891e7, 4cca837,
//! 5d6dee0). A key bound in the file leaves the defaults it had (`melee = Mouse4`: Mouse4
//! no longer opens the weapon wheel). A trigger bound to keys alone keeps its mouse button
//! (RMB aims, LMB shoots) unless bound to another mouse button. `none` leaves an action
//! unbound.
//!
//! Where the player sits (`crate::vehicle::seat`) picks among the keys (larpcity ab2b8f9,
//! 83cf82f, 43620b3): at the wheel the move up / down keys are gas / brake
//! (`keyboard_driving`), Shift / Ctrl lean, and the in-vehicle actions (`headlights`,
//! `vehicle_horn`, `radio_wheel`) take their keys from what they press on foot; in an
//! aircraft's pilot seat the `flight_*` keys, when any is bound, take theirs; on foot
//! `walk` shortens the left stick to `walk_scale`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use larp_core::pad::PadControl;

pub(super) use crate::vehicle::Seat;

use super::{A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y};

/// Virtual keys for a wheel notch (unassigned in Windows).
pub(super) const WHEEL_UP: u8 = 0x0E;
pub(super) const WHEEL_DOWN: u8 = 0x0F;
/// How long a `tap` (and a wheel notch) holds the pad input.
const TAP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Held,
    Tap,
    Long,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// The pad input an action presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Out {
    Buttons(u32),
    LeftTrigger,
    RightTrigger,
    LeftStick(Dir),
    RightStick(Dir),
    /// No pad input of its own: while on, the keys of the left stick's up and
    /// down press the right and left triggers instead (gas and brake).
    CarMode,
    /// These buttons, at the wheel only; there the keys press nothing else (larpcity
    /// ab2b8f9; headlights on X: 5d6dee0).
    Vehicle(u32),
    /// Held on foot: the left stick is shortened to `walk_scale` (larpcity ab2b8f9).
    Walk,
    /// In an aircraft's pilot seat only, when any is bound; there the keys press nothing
    /// else (larpcity 83cf82f, 43620b3).
    Flight(Fly),
}

/// The pilot seat's keys on the pad the title's aircraft read (larpcity 83cf82f): RT / LT
/// throttle or climb / descend, X / B yaw, the left stick pitch and roll, RB fire, L3 the gear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fly {
    ThrottleUp,
    ThrottleDown,
    YawLeft,
    YawRight,
    PitchDown,
    PitchUp,
    RollLeft,
    RollRight,
    Fire,
    Gear,
}

/// An action: its names in the file (the first is its own; the rest are other
/// builds' names for it), its default keys and how, and what it presses.
struct Action {
    names: &'static [&'static str],
    keys: &'static [&'static str],
    mode: Mode,
    out: Out,
}

const fn a(names: &'static [&'static str], keys: &'static [&'static str], mode: Mode, out: Out) -> Action {
    Action { names, keys, mode, out }
}

use Mode::{Held, Long, Tap};
use Out::{Buttons as P, LeftTrigger, RightTrigger};

/// Every action. Pad inputs marked "assumed" are the series' usual pad layout's
/// (its earlier PC release), not yet seen in this game; `pad_*` binds any pad input directly.
const ACTIONS: &[Action] = &[
    // [general]
    a(&["menu", "pause", "start"], &["Esc"], Held, P(MENU)),
    a(&["map", "view"], &["M"], Held, P(VIEW)),
    a(&["weapon_wheel", "weapon_menu"], &["Tab", "Mouse4"], Held, P(LEFT_SHOULDER)),
    // Tapped: the phone; held: its waink (the same pad button).
    a(&["phone", "waink"], &["Y"], Held, P(UP)),
    a(&["partner_menu"], &["B"], Held, P(DOWN)),  // assumed: D-pad Down held
    a(&["detonate"], &["J"], Tap, P(LEFT)),       // assumed: D-pad Left
    a(&["radio"], &[".", "/"], Tap, P(LEFT)),     // assumed: D-pad Left
    a(&["radio_menu"], &[], Held, P(LEFT_SHOULDER)), // assumed: LB held (R is reload)
    a(&["look_behind"], &["Mouse3"], Held, P(RIGHT_STICK)),
    a(&["focus"], &["T"], Held, P(LEFT_STICK | RIGHT_STICK)),
    a(&["rs_up", "look_up"], &[], Held, Out::RightStick(Dir::Up)),
    a(&["rs_down", "look_down"], &[], Held, Out::RightStick(Dir::Down)),
    a(&["rs_left", "look_left"], &[], Held, Out::RightStick(Dir::Left)),
    a(&["rs_right", "look_right"], &[], Held, Out::RightStick(Dir::Right)),
    // [foot]
    a(&["move_up", "move_forward"], &["W"], Held, Out::LeftStick(Dir::Up)),
    a(&["move_down", "move_back"], &["S"], Held, Out::LeftStick(Dir::Down)),
    a(&["move_left"], &["A"], Held, Out::LeftStick(Dir::Left)),
    a(&["move_right"], &["D"], Held, Out::LeftStick(Dir::Right)),
    a(&["sprint", "run"], &["Shift"], Held, P(LEFT_STICK)), // what C pressed in game
    a(&["jump"], &["Space"], Held, P(A)), // what Enter (A) did in game
    a(&["crouch"], &["Ctrl"], Held, P(LEFT_STICK)),
    a(&["rest"], &["Z"], Long, P(LEFT_STICK)), // assumed: L3 held
    a(&["enter_vehicle", "enter_exit"], &["F"], Held, P(Y)),
    a(&["melee"], &["V"], Held, P(B)),
    a(&["reload"], &["R"], Held, P(B)),
    a(&["aim", "aim_key"], &["Mouse2"], Held, LeftTrigger),
    a(&["shoot", "shoot_key"], &["Mouse1"], Held, RightTrigger),
    a(&["cover"], &["Q"], Held, P(RIGHT_SHOULDER)),
    a(&["interact"], &[], Held, P(RIGHT)),
    // [vehicle] keys that are no on-foot key's
    a(&["horn"], &["H"], Held, P(LEFT_STICK)), // assumed: L3
    // X at the wheel (larpcity 5d6dee0); was D-pad Right, assumed.
    a(&["headlights"], &["L"], Tap, Out::Vehicle(X)),
    // At the wheel only (larpcity ab2b8f9): L3, and D-pad Left (the indicator / vehicle menu).
    a(&["vehicle_horn"], &[], Held, Out::Vehicle(LEFT_STICK)),
    a(&["radio_wheel"], &[], Held, Out::Vehicle(LEFT)),
    // Held on foot: walk (`walk_scale`, LARP_WALK_SCALE; keys also from LARP_WALK_KEY).
    a(&["walk"], &[], Held, Out::Walk),
    // Pilot seat only (larpcity 83cf82f, 4cca837), unbound but in `profile = classic`.
    a(&["flight_throttle_up", "flightthrottleup"], &[], Held, Out::Flight(Fly::ThrottleUp)),
    a(&["flight_throttle_down", "flightthrottledown"], &[], Held, Out::Flight(Fly::ThrottleDown)),
    a(&["flight_yaw_left", "flightyawleft"], &[], Held, Out::Flight(Fly::YawLeft)),
    a(&["flight_yaw_right", "flightyawright"], &[], Held, Out::Flight(Fly::YawRight)),
    a(&["flight_pitch_down", "flightpitchdown"], &[], Held, Out::Flight(Fly::PitchDown)),
    a(&["flight_pitch_up", "flightpitchup"], &[], Held, Out::Flight(Fly::PitchUp)),
    a(&["flight_roll_left", "flightrollleft"], &[], Held, Out::Flight(Fly::RollLeft)),
    a(&["flight_roll_right", "flightrollright"], &[], Held, Out::Flight(Fly::RollRight)),
    a(&["flight_fire", "flightfire"], &[], Held, Out::Flight(Fly::Fire)),
    a(&["flight_gear", "flightgear"], &[], Held, Out::Flight(Fly::Gear)),
    // Each press switches driving keys on or off: move_up / move_down's keys
    // (W / S) then press RT / LT (gas / brake) instead of the left stick.
    a(&["car_mode", "drive_mode"], &["CapsLock"], Mode::Toggle, Out::CarMode),
    // [menu]
    a(&["confirm", "select"], &["Enter"], Held, P(A)),
    a(&["cancel", "back"], &["Backspace"], Held, P(B)),
    a(&["dpad_up"], &["Up", "WheelUp"], Held, P(UP)),
    a(&["dpad_down"], &["Down", "WheelDown"], Held, P(DOWN)),
    a(&["dpad_left"], &["Left"], Held, P(LEFT)),
    a(&["dpad_right"], &["Right"], Held, P(RIGHT)),
    // Any pad input, directly.
    a(&["pad_a"], &[], Held, P(A)),
    a(&["pad_b"], &[], Held, P(B)),
    a(&["pad_x"], &["X"], Held, P(X)),
    a(&["pad_y"], &[], Held, P(Y)),
    a(&["pad_lb"], &[], Held, P(LEFT_SHOULDER)),
    a(&["pad_rb"], &["E", "Mouse5"], Held, P(RIGHT_SHOULDER)),
    a(&["pad_ls"], &[], Held, P(LEFT_STICK)),
    a(&["pad_rs"], &[], Held, P(RIGHT_STICK)),
    a(&["pad_view"], &[], Held, P(VIEW)),
    a(&["pad_menu"], &[], Held, P(MENU)),
    a(&["pad_lt"], &[], Held, LeftTrigger),
    a(&["pad_rt"], &[], Held, RightTrigger),
];

/// larpcity's Classic PC layout (b2891e7; its aircraft keys 4cca837, headlights 5d6dee0) in
/// this file's actions, by the pad input each key presses there: `profile = classic`. An action
/// not listed is unbound. Left out: its puzzle stick drag (Mouse4, R, Mouse5), which this
/// build has not, and the handbrake key, which is Space's A anyway.
pub(super) const CLASSIC: &[(&str, &[&str])] = &[
    ("move_up", &["W"]),
    ("move_down", &["S"]),
    ("move_left", &["A"]),
    ("move_right", &["D"]),
    ("walk", &["G"]),
    // Space: A (jump / climb; the handbrake at the wheel).
    ("jump", &["Space"]),
    // B: X (melee); Shift: L3 (run); Ctrl: B (crouch).
    ("pad_x", &["B"]),
    ("sprint", &["Shift"]),
    ("pad_b", &["Ctrl"]),
    // F / E: Y (interact, enter / exit).
    ("enter_vehicle", &["F", "E"]),
    ("weapon_wheel", &["Tab"]),
    // The middle button presses RB while the other hand holds Tab (LB).
    ("cover", &["Q", "Mouse3"]),
    ("look_behind", &["C"]),
    ("focus", &["CapsLock"]),
    ("confirm", &["Enter"]),
    ("cancel", &["Backspace"]),
    ("map", &["V", "M"]),
    ("menu", &["Esc", "P"]),
    ("dpad_up", &["Up", "T"]),
    ("dpad_down", &["Down"]),
    // The wheel cycles weapons (D-pad Left / Right), as larpcity's mouse does in every profile.
    ("dpad_left", &["Left", "WheelUp"]),
    ("dpad_right", &["Right", "WheelDown"]),
    ("aim", &["Mouse2", "Z"]),
    ("shoot", &["Mouse1", "X"]),
    // I / J / K / L: the right stick (larpcity's keyboard look), flight's pitch and roll too.
    ("rs_up", &["I"]),
    ("rs_down", &["K"]),
    ("rs_left", &["J"]),
    ("rs_right", &["L"]),
    ("vehicle_horn", &["G"]),
    ("radio_wheel", &["Q"]),
    ("headlights", &["H"]),
    // W / S the throttle, A / D the rudder; I / J / K / L mirror the numpad's pitch and roll.
    ("flight_throttle_up", &["W", "NumAdd"]),
    ("flight_throttle_down", &["S", "NumSubtract"]),
    ("flight_yaw_left", &["A", "Num7"]),
    ("flight_yaw_right", &["D", "Num9"]),
    ("flight_pitch_down", &["Num8", "I"]),
    ("flight_pitch_up", &["Num5", "K"]),
    ("flight_roll_left", &["Num4", "J"]),
    ("flight_roll_right", &["Num6", "L"]),
    ("flight_fire", &["Space", "Num0"]),
    ("flight_gear", &["G"]),
];

/// `profile`: the owner's keymap (the default: unset, `owner`, `default`, `custom`) or
/// larpcity's Classic PC (`classic`).
fn classic_profile(custom: &HashMap<String, String>) -> bool {
    match custom.get("profile").map(|v| v.trim().to_ascii_lowercase()) {
        None => false,
        Some(v) => match v.as_str() {
            "classic" | "classic_pc" | "classic pc" | "classicpc" => true,
            "" | "owner" | "default" | "custom" | "bandaid" | "tepes" => false,
            _ => {
                tracing::warn!("controls.ini: profile `{v}` is not classic or owner; the owner's keymap");
                false
            }
        },
    }
}

/// One binding: its keys, how, and the pad input.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bind {
    pub(super) keys: Vec<u8>,
    pub(super) mode: Mode,
    pub(super) out: Out,
}

#[derive(Debug, Clone)]
pub(super) struct Binds {
    pub(super) list: Vec<Bind>,
    long: Duration,
    /// `keyboard_driving` (LARP_KEYBOARD_DRIVING; on by default): at the wheel the move up /
    /// down keys are gas / brake and Shift / Ctrl lean (larpcity 66269a7).
    pub(super) keyboard_driving: bool,
    /// `walk_scale` (LARP_WALK_SCALE; 0.4, 0.1 to 0.95): the left stick's length while walking.
    pub(super) walk_scale: f32,
    /// `profile = classic`.
    pub(super) classic: bool,
    /// A `flight_*` key is bound: only then does the pilot's seat fly by them.
    pub(super) flight: bool,
}

/// Which seat an action is for: 0 every one, 1 the wheel, 2 the pilot's.
fn context(out: Out) -> u8 {
    match out {
        Out::Vehicle(_) => 1,
        Out::Flight(_) => 2,
        _ => 0,
    }
}

/// `walk_scale`'s default (larpcity ab2b8f9).
pub(super) const DEFAULT_WALK_SCALE: f32 = 0.4;

/// `1`, `on`, `true`, `yes` (and `0`, `off`, `false`, `no`); `None` for anything else.
pub(super) fn on_off(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// A text file's bytes as text (larpcity db2e75e): UTF-16 by its byte order mark (LE or BE),
/// else UTF-8 with a byte that is not (a code page's accented letter in a comment) replaced,
/// and without a UTF-8 byte order mark. Keys and values are ASCII: nothing is lost.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| -> String {
        char::decode_utf16(rest.chunks_exact(2).map(|c| word([c[0], c[1]]))).map(|c| c.unwrap_or('\u{FFFD}')).collect()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// `controls.ini`'s `key = value` lines (keys lowercased; `;` and `#` start a
/// comment, so `;` as a key is written `Semicolon`; `[section]` lines are skipped).
pub(super) fn parse_ini(text: &str) -> HashMap<String, String> {
    text.trim_start_matches('\u{FEFF}')
        .lines()
        .filter_map(|line| line.split([';', '#']).next().unwrap_or("").split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect()
}

pub(super) fn is_mouse(vk: u8) -> bool {
    matches!(vk, 0x01 | 0x02 | 0x04 | 0x05 | 0x06)
}

/// A key's virtual key by its name.
pub(super) fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if let [b] = s.as_bytes() {
        if b.is_ascii_alphanumeric() {
            return Some(*b);
        }
        return punctuation(*b as char);
    }
    let numbered = |prefix: &str, first: u8, count: u8| {
        s.strip_prefix(prefix).and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=count).contains(n)).map(|n| first + n - 1)
    };
    if let Some(vk) = numbered("F", 0x70, 24) {
        return Some(vk);
    }
    if let Some(n) = s.strip_prefix("NUM").and_then(|n| n.parse::<u8>().ok()).filter(|n| *n <= 9) {
        return Some(0x60 + n);
    }
    // The numpad's operators (larpcity's flight keys).
    match s.as_str() {
        "NUMADD" | "NUMPLUS" | "NUM+" => return Some(0x6B),
        "NUMSUBTRACT" | "NUMMINUS" | "NUM-" => return Some(0x6D),
        "NUMMULTIPLY" | "NUM*" => return Some(0x6A),
        "NUMDIVIDE" | "NUM/" => return Some(0x6F),
        "NUMDECIMAL" | "NUM." => return Some(0x6E),
        _ => {}
    }
    Some(match s.as_str() {
        "SPACE" => 0x20,
        "SHIFT" | "LSHIFT" => 0x10,
        "CTRL" | "LCTRL" | "CONTROL" => 0x11,
        "ALT" | "LALT" => 0x12,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "BACKSPACE" | "BACK" => 0x08,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "CAPSLOCK" | "CAPS" => 0x14,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PGUP" | "PAGEUP" => 0x21,
        "PGDN" | "PAGEDOWN" => 0x22,
        "SEMICOLON" => 0xBA,
        "EQUALS" => 0xBB,
        "COMMA" => 0xBC,
        "MINUS" => 0xBD,
        "PERIOD" => 0xBE,
        "SLASH" => 0xBF,
        "GRAVE" | "BACKTICK" => 0xC0,
        "LBRACKET" => 0xDB,
        "BACKSLASH" => 0xDC,
        "RBRACKET" => 0xDD,
        "QUOTE" | "APOSTROPHE" => 0xDE,
        "MOUSE1" | "LMB" | "LEFTMOUSE" => 0x01,
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => 0x02,
        "MOUSE3" | "MMB" | "MIDDLEMOUSE" => 0x04,
        "MOUSE4" | "XBUTTON1" => 0x05,
        "MOUSE5" | "XBUTTON2" => 0x06,
        "WHEELUP" => WHEEL_UP,
        "WHEELDOWN" => WHEEL_DOWN,
        _ => return None,
    })
}

fn punctuation(c: char) -> Option<u8> {
    Some(match c {
        ';' => 0xBA,
        '=' => 0xBB,
        ',' => 0xBC,
        '-' => 0xBD,
        '.' => 0xBE,
        '/' => 0xBF,
        '`' => 0xC0,
        '[' => 0xDB,
        '\\' => 0xDC,
        ']' => 0xDD,
        '\'' => 0xDE,
        _ => return None,
    })
}

/// A value: its keys and its how (`None`: not said). Keys that do not read
/// (a combination like `Shift+E`, which this format has not) are left out, said once.
fn parse_value(text: &str) -> (Vec<u8>, Option<Mode>) {
    let (keys, how) = match text.split_once('|') {
        Some((keys, how)) => (keys, Some(how.trim().to_ascii_lowercase())),
        None => (text, None),
    };
    let mode = how.as_deref().and_then(|how| match how {
        "held" | "hold" => Some(Mode::Held),
        "tap" => Some(Mode::Tap),
        "long" => Some(Mode::Long),
        "toggle" => Some(Mode::Toggle),
        _ => {
            tracing::warn!("controls.ini: `{how}` is not tap, long, held or toggle; held");
            None
        }
    });
    let mut found = Vec::new();
    let unbound = |k: &str| k.eq_ignore_ascii_case("none") || k.eq_ignore_ascii_case("unbound");
    for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty() && !unbound(k)) {
        match parse_vk(key) {
            Some(vk) if !found.contains(&vk) => found.push(vk),
            Some(_) => {}
            None => tracing::warn!("controls.ini: `{key}` is not a key this reader knows (no combinations); left out"),
        }
    }
    (found, mode)
}

impl Binds {
    /// The bindings `controls.ini`'s lines `custom` give, over the defaults.
    pub(super) fn from_ini(custom: &HashMap<String, String>) -> Binds {
        let classic = classic_profile(custom);
        let mut list = Vec::new();
        // Keys the file binds, which leave the defaults they had: a key bound to an action of
        // every seat leaves every default; one bound to an in-vehicle or pilot-seat action only
        // that seat's (on foot the key keeps its action).
        let mut taken: Vec<(u8, u8)> = Vec::new();
        let mut from_file = Vec::new();
        for action in ACTIONS {
            let values: Vec<&String> = action.names.iter().filter_map(|n| custom.get(*n)).collect();
            let default_keys = if classic {
                CLASSIC.iter().find(|(name, _)| *name == action.names[0]).map_or(&[][..], |(_, keys)| *keys)
            } else {
                action.keys
            };
            let defaults: Vec<u8> = default_keys.iter().filter_map(|k| parse_vk(k)).collect();
            if values.is_empty() {
                list.push(Bind { keys: defaults, mode: action.mode, out: action.out });
                from_file.push(false);
                continue;
            }
            let mut keys = Vec::new();
            let mut mode = None;
            for value in values {
                let (more, how) = parse_value(value);
                for k in more {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
                mode = mode.or(how);
            }
            taken.extend(keys.iter().map(|&k| (k, context(action.out))));
            // A trigger bound to keys alone keeps its mouse button.
            if matches!(action.out, LeftTrigger | RightTrigger) && !keys.iter().any(|&k| is_mouse(k)) {
                keys.extend(defaults);
            }
            list.push(Bind { keys, mode: mode.unwrap_or(action.mode), out: action.out });
            from_file.push(true);
        }
        for (bind, from_file) in list.iter_mut().zip(from_file) {
            if !from_file {
                let own = context(bind.out);
                bind.keys.retain(|k| !taken.iter().any(|&(t, c)| t == *k && (c == 0 || c == own)));
            }
        }
        let long = custom
            .get("long_press_ms")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| (100..=5000).contains(ms))
            .unwrap_or(600);
        let keyboard_driving = custom.get("keyboard_driving").and_then(|v| on_off(v)).unwrap_or(true);
        let walk_scale = custom
            .get("walk_scale")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_WALK_SCALE)
            .clamp(0.1, 0.95);
        let flight = list.iter().any(|b| matches!(b.out, Out::Flight(_)) && !b.keys.is_empty());
        Binds { list, long: Duration::from_millis(long), keyboard_driving, walk_scale, classic, flight }
    }

    /// The keys bound to `out`, in the actions' order.
    pub(super) fn keys_of(&self, out: Out) -> Vec<u8> {
        let mut keys = Vec::new();
        for bind in self.list.iter().filter(|b| b.out == out) {
            for &k in &bind.keys {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
        keys
    }

    /// The keys that press each pad control, first choice first: what the
    /// key-cap prompts show (`larp_game::prompts::use_bound_keys`). A control
    /// pressed by keys alone with others (`focus`, LS and RS together) is not
    /// listed under either; the right stick's directions are the mouse unless
    /// bound, and then keep the stick's picture.
    pub(super) fn prompt_keys(&self) -> Vec<(PadControl, Vec<u8>)> {
        use PadControl as C;
        let mut out: Vec<(PadControl, Vec<u8>)> = PROMPT_BUTTONS
            .iter()
            .map(|&(control, bit)| (control, self.keys_of(Out::Buttons(bit))))
            .collect();
        out.push((C::LeftTrigger, self.keys_of(LeftTrigger)));
        out.push((C::RightTrigger, self.keys_of(RightTrigger)));
        for (dir, left, right) in [
            (Dir::Up, C::LeftStickUp, C::RightStickUp),
            (Dir::Down, C::LeftStickDown, C::RightStickDown),
            (Dir::Left, C::LeftStickLeft, C::RightStickLeft),
            (Dir::Right, C::LeftStickRight, C::RightStickRight),
        ] {
            out.push((left, self.keys_of(Out::LeftStick(dir))));
            out.push((right, self.keys_of(Out::RightStick(dir))));
        }
        out
    }
}

/// The pad's buttons as the prompts name them, with their bits.
pub(super) const PROMPT_BUTTONS: &[(PadControl, u32)] = &[
    (PadControl::Menu, MENU),
    (PadControl::View, VIEW),
    (PadControl::A, A),
    (PadControl::B, B),
    (PadControl::X, X),
    (PadControl::Y, Y),
    (PadControl::Up, UP),
    (PadControl::Down, DOWN),
    (PadControl::Left, LEFT),
    (PadControl::Right, RIGHT),
    (PadControl::LeftShoulder, LEFT_SHOULDER),
    (PadControl::RightShoulder, RIGHT_SHOULDER),
    (PadControl::LeftStick, LEFT_STICK),
    (PadControl::RightStick, RIGHT_STICK),
];

/// What the bound keys press, a poll's worth.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct Pressed {
    pub(super) buttons: u32,
    pub(super) left_trigger: f32,
    pub(super) right_trigger: f32,
    pub(super) left: [f32; 2],
    pub(super) right: [f32; 2],
}

/// Each binding's state between polls: whether its keys were down, until when a
/// tap or long press holds, whether a toggle is on.
#[derive(Debug, Default, Clone)]
pub(super) struct State {
    each: Vec<(bool, Option<Instant>, bool)>,
}

impl State {
    pub(super) const fn new() -> State {
        State { each: Vec::new() }
    }

    /// A poll: `held(vk)` whether a key or mouse button is down, `notch(vk)` whether
    /// a wheel notch of `vk` came since the last poll, `seat` where the player sits.
    pub(super) fn step(
        &mut self,
        binds: &Binds,
        held: impl Fn(u8) -> bool,
        notch: impl Fn(u8) -> bool,
        now: Instant,
        seat: Seat,
    ) -> Pressed {
        self.each.resize(binds.list.len(), (false, None, false));
        // In the pilot's seat with flight keys bound the aircraft flies by them; at a wheel
        // (not flying) the in-vehicle keys and, with `keyboard_driving`, gas and brake.
        let flying = binds.flight && seat == Seat::AircraftPilot;
        let at_wheel = seat == Seat::Driver;
        let driving = binds.keyboard_driving && matches!(seat, Seat::Driver | Seat::AircraftPilot) && !flying;
        // Keys the seat's own actions claim: they press nothing else there (larpcity 43620b3).
        let mut claimed: Vec<u8> = Vec::new();
        if flying || at_wheel {
            for bind in &binds.list {
                if (flying && matches!(bind.out, Out::Flight(_))) || (at_wheel && matches!(bind.out, Out::Vehicle(_))) {
                    claimed.extend(bind.keys.iter().copied());
                }
            }
        }
        let mut out = Pressed::default();
        let mut active_binds: Vec<&Bind> = Vec::new();
        for (bind, (was, until, on)) in binds.list.iter().zip(self.each.iter_mut()) {
            let usable = match bind.out {
                Out::Flight(_) => flying,
                Out::Vehicle(_) => at_wheel,
                _ => true,
            };
            let free = |k: &u8| usable && (matches!(bind.out, Out::Flight(_) | Out::Vehicle(_)) || !claimed.contains(k));
            let down = bind.keys.iter().filter(|k| free(k)).any(|&k| held(k));
            let notched = bind.keys.iter().filter(|k| free(k)).any(|&k| notch(k));
            if (down && !*was) || notched {
                match bind.mode {
                    Mode::Held if notched => *until = Some(now + TAP),
                    Mode::Held => {}
                    Mode::Tap => *until = Some(now + TAP),
                    Mode::Long => *until = Some(now + binds.long),
                    Mode::Toggle => *on = !*on,
                }
            }
            *was = down;
            let pulse = until.is_some_and(|t| now < t);
            let active = match bind.mode {
                Mode::Held | Mode::Long => down || pulse,
                Mode::Tap => pulse,
                Mode::Toggle => *on,
            };
            if active {
                active_binds.push(bind);
            }
        }
        let car = driving != active_binds.iter().any(|b| b.out == Out::CarMode);
        // At the wheel with the driving keys, Shift / Ctrl lean (the left stick up / down)
        // instead of their own binding (larpcity 66269a7).
        let lean = car && at_wheel;
        let mut walk = false;
        for bind in active_binds {
            let stick = |axes: &mut [f32; 2], dir: Dir| match dir {
                Dir::Up => axes[1] += 1.0,
                Dir::Down => axes[1] -= 1.0,
                Dir::Left => axes[0] -= 1.0,
                Dir::Right => axes[0] += 1.0,
            };
            // Pressed by Shift / Ctrl alone while they lean: not their own action.
            let is_lean = |k: u8| matches!(k, 0x10 | 0x11);
            if lean && bind.keys.iter().any(|&k| is_lean(k)) && bind.keys.iter().all(|&k| is_lean(k) || !held(k)) {
                continue;
            }
            match bind.out {
                Out::Buttons(b) | Out::Vehicle(b) => out.buttons |= b,
                LeftTrigger => out.left_trigger = 1.0,
                RightTrigger => out.right_trigger = 1.0,
                Out::LeftStick(Dir::Up) if car => out.right_trigger = 1.0,
                Out::LeftStick(Dir::Down) if car => out.left_trigger = 1.0,
                Out::LeftStick(dir) => stick(&mut out.left, dir),
                Out::RightStick(dir) => stick(&mut out.right, dir),
                Out::CarMode => {}
                Out::Walk => walk = true,
                Out::Flight(f) => match f {
                    Fly::ThrottleUp => out.right_trigger = 1.0,
                    Fly::ThrottleDown => out.left_trigger = 1.0,
                    Fly::YawLeft => out.buttons |= X,
                    Fly::YawRight => out.buttons |= B,
                    Fly::PitchDown => stick(&mut out.left, Dir::Up),
                    Fly::PitchUp => stick(&mut out.left, Dir::Down),
                    Fly::RollLeft => stick(&mut out.left, Dir::Left),
                    Fly::RollRight => stick(&mut out.left, Dir::Right),
                    Fly::Fire => out.buttons |= RIGHT_SHOULDER,
                    Fly::Gear => out.buttons |= LEFT_STICK,
                },
            }
        }
        if lean {
            out.left[1] += f32::from(u8::from(held(0x10))) - f32::from(u8::from(held(0x11)));
        }
        for axes in [&mut out.left, &mut out.right] {
            for v in axes.iter_mut() {
                *v = v.clamp(-1.0, 1.0);
            }
        }
        if walk && matches!(seat, Seat::None | Seat::Passenger) {
            out.left = walk_stick(out.left, binds.walk_scale);
        }
        out
    }
}

/// The left stick shortened to `scale`, its direction kept, while walking (larpcity ab2b8f9).
fn walk_stick([x, y]: [f32; 2], scale: f32) -> [f32; 2] {
    let len = x.hypot(y);
    if len <= 0.001 {
        return [x, y];
    }
    [x / len * scale, y / len * scale]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binds(text: &str) -> Binds {
        Binds::from_ini(&parse_ini(text))
    }

    fn prompt(b: &Binds, control: PadControl) -> Vec<u8> {
        b.prompt_keys().into_iter().find(|(c, _)| *c == control).map(|(_, k)| k).unwrap()
    }

    #[test]
    fn prompt_keys_follow_the_defaults_in_the_actions_order() {
        let b = binds("");
        // A: jump (Space) before confirm (Enter).
        assert_eq!(prompt(&b, PadControl::A), vec![b' ', 0x0D]);
        assert_eq!(prompt(&b, PadControl::Y), vec![b'F']);
        assert_eq!(prompt(&b, PadControl::LeftTrigger), vec![0x02]);
        assert_eq!(prompt(&b, PadControl::RightTrigger), vec![0x01]);
        assert_eq!(prompt(&b, PadControl::LeftStickUp), vec![b'W']);
        assert_eq!(prompt(&b, PadControl::LeftStickRight), vec![b'D']);
        // The right stick is the mouse: no keys, the stick's picture stays.
        assert!(prompt(&b, PadControl::RightStickUp).is_empty());
        // `focus` presses LS and RS together: under neither alone.
        assert!(!prompt(&b, PadControl::LeftStick).contains(&b'T'));
        assert!(!prompt(&b, PadControl::RightStick).contains(&b'T'));
    }

    #[test]
    fn prompt_keys_follow_a_rebinding() {
        let b = binds("enter_vehicle = E\njump = J");
        assert_eq!(prompt(&b, PadControl::Y)[0], b'E');
        assert_eq!(prompt(&b, PadControl::A)[0], b'J');
    }

    fn keys(b: &Binds, name: &str) -> Vec<u8> {
        let i = ACTIONS.iter().position(|a| a.names[0] == name).unwrap();
        b.list[i].keys.clone()
    }

    fn vk(name: &str) -> u8 {
        parse_vk(name).unwrap()
    }

    #[test]
    fn keys_modes_and_two_keys() {
        assert_eq!(parse_value("Ctrl, C | tap"), (vec![0x11, b'C'], Some(Mode::Tap)));
        assert_eq!(parse_value(".,  / | tap"), (vec![0xBE, 0xBF], Some(Mode::Tap)));
        assert_eq!(parse_value("Z | long"), (vec![b'Z'], Some(Mode::Long)));
        assert_eq!(parse_value("U | toggle"), (vec![b'U'], Some(Mode::Toggle)));
        assert_eq!(parse_value(" | held"), (vec![], Some(Mode::Held)));
        assert_eq!(parse_value("Shift+E, WheelUp"), (vec![WHEEL_UP], None));
        assert_eq!(parse_vk("F24"), Some(0x87));
        assert_eq!(parse_vk("Num7"), Some(0x67));
        assert_eq!(parse_vk("Semicolon"), Some(0xBA));
        assert_eq!(parse_vk("F25"), None);
        let b = binds("crouch = Ctrl, C | tap\nrest = Z | long\nholster_x = X\n");
        let i = ACTIONS.iter().position(|a| a.names[0] == "crouch").unwrap();
        assert_eq!(b.list[i], Bind { keys: vec![0x11, b'C'], mode: Mode::Tap, out: P(LEFT_STICK) });
    }

    /// The defaults are the owner's keymap (preset 6): [general], [foot], [menu].
    #[test]
    fn defaults_are_the_keymap() {
        let b = binds("");
        let want: &[(&str, &[&str])] = &[
            ("menu", &["Esc"]),
            ("map", &["M"]),
            ("weapon_wheel", &["Tab", "Mouse4"]),
            ("phone", &["Y"]),
            ("partner_menu", &["B"]),
            ("detonate", &["J"]),
            ("radio", &[".", "/"]),
            ("look_behind", &["Mouse3"]),
            ("focus", &["T"]),
            ("move_up", &["W"]),
            ("move_down", &["S"]),
            ("move_left", &["A"]),
            ("move_right", &["D"]),
            ("sprint", &["Shift"]),
            ("jump", &["Space"]),
            ("crouch", &["Ctrl"]),
            ("rest", &["Z"]),
            ("enter_vehicle", &["F"]),
            ("melee", &["V"]),
            ("reload", &["R"]),
            ("aim", &["Mouse2"]),
            ("shoot", &["Mouse1"]),
            ("cover", &["Q"]),
            ("horn", &["H"]),
            ("headlights", &["L"]),
            ("confirm", &["Enter"]),
            ("cancel", &["Backspace"]),
            ("dpad_up", &["Up", "WheelUp"]),
            ("dpad_down", &["Down", "WheelDown"]),
            ("pad_x", &["X"]),
            ("pad_rb", &["E", "Mouse5"]),
        ];
        for (name, k) in want {
            assert_eq!(keys(&b, name), k.iter().map(|k| vk(k)).collect::<Vec<_>>(), "{name}");
        }
        let mode = |name: &str| b.list[ACTIONS.iter().position(|a| a.names[0] == name).unwrap()].mode;
        assert_eq!((mode("rest"), mode("radio"), mode("crouch")), (Mode::Long, Mode::Tap, Mode::Held));
        // No key twice among the defaults, but for the keys two actions share on purpose.
        let mut seen = HashMap::new();
        for bind in &b.list {
            for k in &bind.keys {
                *seen.entry(*k).or_insert(0) += 1;
            }
        }
        assert!(seen.iter().all(|(_, n)| *n == 1), "{seen:?}");
    }

    #[test]
    fn a_bound_key_leaves_its_defaults_and_triggers_keep_their_mouse_button() {
        let b = binds("melee = Mouse4\n");
        assert_eq!(keys(&b, "melee"), vec![0x05]);
        assert_eq!(keys(&b, "weapon_wheel"), vec![0x09]);
        let b = binds("aim_key = Z\nshoot_key = Mouse4\n");
        assert_eq!(keys(&b, "aim"), vec![b'Z', 0x02]);
        assert_eq!(keys(&b, "rest"), Vec::<u8>::new());
        assert_eq!(keys(&b, "shoot"), vec![0x05]);
        // Two names of one action: their keys together.
        let b = binds("menu = Esc\npause = P\n");
        assert_eq!(keys(&b, "menu"), vec![0x1B, b'P']);
    }

    #[test]
    fn modes_over_polls() {
        let b = binds("pad_a = A | tap\npad_b = B | long\npad_y = Y | toggle\npad_x = X\nlong_press_ms = 300\n");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut s = State::default();
        let at = |s: &mut State, down: &[u8], t: Instant| s.step(&b, |k| down.contains(&k), |_| false, t, Seat::None).buttons;
        // Held: while down.
        assert_eq!(at(&mut s, b"X", ms(0)) & X, X);
        assert_eq!(at(&mut s, &[], ms(10)) & X, 0);
        // Tap: 100 ms whatever the key does.
        assert_eq!(at(&mut s, b"A", ms(20)) & A, A);
        assert_eq!(at(&mut s, b"A", ms(200)) & A, 0);
        assert_eq!(at(&mut s, &[], ms(210)) & A, 0);
        // Long: 300 ms for a short press, longer while held.
        assert_eq!(at(&mut s, b"B", ms(300)) & B, B);
        assert_eq!(at(&mut s, &[], ms(400)) & B, B);
        assert_eq!(at(&mut s, &[], ms(601)) & B, 0);
        // Toggle: each press.
        assert_eq!(at(&mut s, b"Y", ms(700)) & Y, Y);
        assert_eq!(at(&mut s, &[], ms(710)) & Y, Y);
        assert_eq!(at(&mut s, b"Y", ms(720)) & Y, 0);
        // A wheel notch is a short press, even of a held binding.
        let p = s.step(&b, |_| false, |k| k == WHEEL_UP, ms(800), Seat::None);
        assert_eq!(p.buttons & UP, UP);
        assert_eq!(s.step(&b, |_| false, |_| false, ms(850), Seat::None).buttons & UP, UP);
        assert_eq!(s.step(&b, |_| false, |_| false, ms(950), Seat::None).buttons & UP, 0);
    }

    #[test]
    fn sticks_and_triggers() {
        let b = binds("rs_left = J\n");
        let mut s = State::default();
        let p = s.step(&b, |k| [b'W', b'D', b'J', 0x02].contains(&k), |_| false, Instant::now(), Seat::None);
        assert_eq!((p.left, p.right, p.left_trigger, p.right_trigger), ([1.0, 1.0], [-1.0, 0.0], 1.0, 0.0));
        // J was detonate's: no longer.
        assert_eq!(keys(&b, "detonate"), Vec::<u8>::new());
    }

    #[test]
    fn car_mode_turns_w_and_s_into_gas_and_brake() {
        let b = binds("");
        let mut s = State::new();
        let t = Instant::now();
        let p = s.step(&b, |k| k == b'W', |_| false, t, Seat::None);
        assert_eq!((p.left, p.right_trigger), ([0.0, 1.0], 0.0));
        s.step(&b, |k| k == 0x14, |_| false, t, Seat::None);
        s.step(&b, |_| false, |_| false, t, Seat::None);
        let p = s.step(&b, |k| k == b'W' || k == b'A', |_| false, t, Seat::None);
        assert_eq!((p.left, p.right_trigger, p.left_trigger), ([-1.0, 0.0], 1.0, 0.0));
        let p = s.step(&b, |k| k == b'S', |_| false, t, Seat::None);
        assert_eq!((p.left, p.left_trigger), ([0.0, 0.0], 1.0));
        s.step(&b, |k| k == 0x14, |_| false, t, Seat::None);
        let p = s.step(&b, |k| k == b'W', |_| false, t, Seat::None);
        assert_eq!((p.left, p.right_trigger), ([0.0, 1.0], 0.0));
    }

    fn poll(b: &Binds, down: &[u8], seat: Seat) -> Pressed {
        State::new().step(b, |k| down.contains(&k), |_| false, Instant::now(), seat)
    }

    /// larpcity 5d6dee0: headlights are X, at the wheel only; on foot their key presses nothing.
    #[test]
    fn headlights_are_x_at_the_wheel_only() {
        let b = binds("");
        assert_eq!(poll(&b, b"L", Seat::Driver).buttons, X);
        assert_eq!(poll(&b, b"L", Seat::None).buttons, 0);
        // Classic PC: H; G is the horn at the wheel and walks on foot.
        let c = binds("profile = classic");
        assert_eq!(poll(&c, b"H", Seat::Driver).buttons, X);
        assert_eq!(poll(&c, b"H", Seat::None).buttons, 0);
        assert_eq!(poll(&c, b"G", Seat::Driver).buttons, LEFT_STICK);
        assert_eq!(poll(&c, b"G", Seat::None).buttons, 0);
        // Q: D-pad Left at the wheel, RB (cover) on foot.
        assert_eq!(poll(&c, b"Q", Seat::Driver).buttons, LEFT);
        assert_eq!(poll(&c, b"Q", Seat::None).buttons, RIGHT_SHOULDER);
    }

    /// larpcity 66269a7: W / S are gas / brake at the wheel with keyboard driving (on by
    /// default), the left stick for a passenger or with it off; Shift / Ctrl lean there.
    #[test]
    fn keyboard_driving_at_the_wheel() {
        let b = binds("");
        assert!(b.keyboard_driving);
        let p = poll(&b, b"W", Seat::Driver);
        assert_eq!((p.left, p.right_trigger), ([0.0, 0.0], 1.0));
        let p = poll(&b, b"S", Seat::Driver);
        assert_eq!((p.left, p.left_trigger), ([0.0, 0.0], 1.0));
        let p = poll(&b, b"W", Seat::Passenger);
        assert_eq!((p.left, p.right_trigger), ([0.0, 1.0], 0.0));
        let p = poll(&b, b"W", Seat::None);
        assert_eq!((p.left, p.right_trigger), ([0.0, 1.0], 0.0));
        // Shift leans forward instead of its sprint (L3), Ctrl back.
        let p = poll(&b, &[0x10], Seat::Driver);
        assert_eq!((p.left, p.buttons), ([0.0, 1.0], 0));
        let p = poll(&b, &[0x11], Seat::Driver);
        assert_eq!((p.left, p.buttons), ([0.0, -1.0], 0));
        assert_eq!(poll(&b, &[0x10], Seat::None).buttons, LEFT_STICK);
        // Off: W is the stick at the wheel too, and Shift sprints.
        let off = binds("keyboard_driving = 0");
        let p = poll(&off, b"W", Seat::Driver);
        assert_eq!((p.left, p.right_trigger), ([0.0, 1.0], 0.0));
        assert_eq!(poll(&off, &[0x10], Seat::Driver).buttons, LEFT_STICK);
        // An aircraft without flight keys: W / S are the throttle (RT / LT).
        assert_eq!(poll(&b, b"W", Seat::AircraftPilot).right_trigger, 1.0);
    }

    /// larpcity 4cca837, 43620b3: in the pilot's seat (Classic PC) W / S are the throttle,
    /// A / D the rudder, I / J / K / L pitch and roll, and keys flight claims press nothing else.
    #[test]
    fn classic_flies_and_flight_keys_do_not_bleed() {
        let b = binds("profile = classic");
        assert!(b.flight);
        let p = poll(&b, b"W", Seat::AircraftPilot);
        assert_eq!((p.left, p.right_trigger), ([0.0, 0.0], 1.0));
        let p = poll(&b, b"S", Seat::AircraftPilot);
        assert_eq!((p.left, p.left_trigger), ([0.0, 0.0], 1.0));
        assert_eq!(poll(&b, b"A", Seat::AircraftPilot).buttons, X);
        assert_eq!(poll(&b, b"D", Seat::AircraftPilot).buttons, B);
        // I is nose down there, the camera (right stick up) on foot.
        let p = poll(&b, b"I", Seat::AircraftPilot);
        assert_eq!((p.left, p.right), ([0.0, 1.0], [0.0, 0.0]));
        let p = poll(&b, b"I", Seat::None);
        assert_eq!((p.left, p.right), ([0.0, 0.0], [0.0, 1.0]));
        assert_eq!(poll(&b, b"J", Seat::AircraftPilot).left, [-1.0, 0.0]);
        assert_eq!(poll(&b, &[0x68], Seat::AircraftPilot).left, [0.0, 1.0]);
        assert_eq!(poll(&b, &[0x6B], Seat::AircraftPilot).right_trigger, 1.0);
        // Space fires (RB), not A; G is the gear (L3), not the horn or walk.
        assert_eq!(poll(&b, b" ", Seat::AircraftPilot).buttons, RIGHT_SHOULDER);
        assert_eq!(poll(&b, b"G", Seat::AircraftPilot).buttons, LEFT_STICK);
        // On foot W moves.
        assert_eq!(poll(&b, b"W", Seat::None).left, [0.0, 1.0]);
        // A mouse button claimed by flight presses no trigger there; RMB still aims (LT).
        let m = binds("flight_fire = Mouse1\nflight_yaw_left = X\n");
        assert_eq!(poll(&m, &[0x01], Seat::AircraftPilot), Pressed { buttons: RIGHT_SHOULDER, ..Pressed::default() });
        assert_eq!(poll(&m, &[0x01], Seat::None).right_trigger, 1.0);
        assert_eq!(poll(&m, &[0x02], Seat::AircraftPilot).left_trigger, 1.0);
    }

    /// larpcity ab2b8f9: walk shortens the left stick on foot, keeping its direction.
    #[test]
    fn walk_shortens_the_left_stick_on_foot() {
        let b = binds("walk = G\nwalk_scale = 0.5\n");
        assert_eq!(poll(&b, b"WG", Seat::None).left, [0.0, 0.5]);
        let p = poll(&b, b"WDG", Seat::None).left;
        assert!((p[0].hypot(p[1]) - 0.5).abs() < 1e-5 && (p[0] - p[1]).abs() < 1e-5);
        assert_eq!(poll(&b, b"W", Seat::None).left, [0.0, 1.0]);
        // Unbound by default; its scale 0.4, kept between 0.1 and 0.95.
        assert!(keys(&binds(""), "walk").is_empty());
        assert_eq!(binds("").walk_scale, DEFAULT_WALK_SCALE);
        assert_eq!(binds("walk_scale = 3").walk_scale, 0.95);
        assert_eq!(walk_stick([0.0, 0.0], 0.4), [0.0, 0.0]);
    }

    /// `profile = classic`: larpcity's Classic PC layout; lines of the file still win; the
    /// default stays the owner's keymap.
    #[test]
    fn classic_profile_and_its_overrides() {
        let c = binds("profile = classic");
        assert!(c.classic && !binds("").classic && !binds("profile = owner").classic);
        assert_eq!(keys(&c, "jump"), vec![b' ']);
        assert_eq!(keys(&c, "pad_x"), vec![b'B']);
        assert_eq!(keys(&c, "pad_b"), vec![0x11]);
        assert_eq!(keys(&c, "enter_vehicle"), vec![b'F', b'E']);
        assert_eq!(keys(&c, "map"), vec![b'V', b'M']);
        assert_eq!(keys(&c, "aim"), vec![0x02, b'Z']);
        assert_eq!(keys(&c, "flight_throttle_up"), vec![b'W', 0x6B]);
        assert_eq!(keys(&c, "dpad_left"), vec![0x25, WHEEL_UP]);
        // The owner's keys it does not list are unbound.
        assert!(keys(&c, "detonate").is_empty() && keys(&c, "melee").is_empty() && keys(&c, "car_mode").is_empty());
        assert_eq!(prompt(&c, PadControl::A), vec![b' ', 0x0D]);
        assert_eq!(prompt(&c, PadControl::X), vec![b'B']);
        let o = binds("profile = classic\nwalk = none\nvehicle_horn = J\nlook_behind = K\n");
        assert!(keys(&o, "walk").is_empty());
        assert_eq!(keys(&o, "vehicle_horn"), vec![b'J']);
        // An in-vehicle key leaves the other seats' defaults alone; one of every seat does not.
        assert_eq!(keys(&o, "flight_roll_left"), vec![0x64, b'J']);
        assert_eq!(keys(&o, "rs_left"), vec![b'J']);
        assert_eq!(keys(&o, "flight_pitch_up"), vec![0x65]);
        assert!(keys(&o, "rs_down").is_empty());
        // Every CLASSIC name is an action's.
        for (name, _) in CLASSIC {
            assert!(ACTIONS.iter().any(|a| a.names[0] == *name), "{name}");
        }
    }

    /// larpcity bf814d7: more than one key a direction.
    #[test]
    fn alternative_movement_keys() {
        let b = binds("move_up = W, Up\nmove_down = S, Down\n");
        assert_eq!(poll(&b, &[0x26], Seat::None).left, [0.0, 1.0]);
        assert_eq!(poll(&b, &[0x26], Seat::Driver).right_trigger, 1.0);
        assert_eq!(poll(&b, &[0x28], Seat::None).left, [0.0, -1.0]);
    }

    /// larpcity db2e75e: a controls.ini in UTF-16 (PowerShell 5's `>`, Notepad's "Unicode"),
    /// in a code page or with a UTF-8 byte order mark is read.
    #[test]
    fn a_controls_ini_that_is_not_utf8_is_read() {
        let text = "jump = E\r\nsensitivity = 2\r\n";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let ansi = b"; touche \xE9\r\njump = E\r\nsensitivity = 2\r\n".to_vec();
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend(text.as_bytes());
        for (name, bytes) in [("le", le), ("be", be), ("ansi", ansi), ("bom", bom)] {
            let map = parse_ini(&decode_text(&bytes));
            assert_eq!(map.get("jump").map(String::as_str), Some("E"), "{name}");
            assert_eq!(map.get("sensitivity").map(String::as_str), Some("2"), "{name}");
        }
        assert_eq!(parse_ini("\u{FEFF}jump = E").get("jump").map(String::as_str), Some("E"));
        assert_eq!(parse_value("none"), (vec![], None));
        assert_eq!(parse_vk("NumAdd"), Some(0x6B));
        assert_eq!(on_off(" On "), Some(true));
        assert_eq!(on_off("0"), Some(false));
        assert_eq!(on_off("maybe"), None);
    }
}
