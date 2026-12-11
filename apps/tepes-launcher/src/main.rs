//! larp-Tepes's launcher: a window drawn like the in-game settings menu (F10), with the same drawing
//! (`larp-imgui`: its code, fonts, colours and widgets). Its pages set the game's program (`game-dir.txt`, as
//! `scripts\configure.ps1` writes it), show the D3D12 runtime (and run `scripts\agility.ps1`), set
//! `options.ini` (as `scripts\launch.ps1` reads and checks it; only the value lines change), and start the game
//! as `series-x.cmd` and `series-s.cmd` do: `scripts\launch.ps1` in a console of its own.
//!
//! Keys: arrows, Enter, Escape, Q/E (or Tab, Page Up/Down) for the pages, R for an option's default, M to
//! minimise; a pad's d-pad, A, B, Y and shoulders; the mouse on tabs, rows, arrows and keys.
//!
//! `tepes-launcher --screenshot <file.png> [--page game|picture|upscaling|effects|folders|controller|keyboard|play]` draws the window's picture to a
//! PNG without opening a window, and starts nothing.

#![windows_subsystem = "windows"]

mod gpu;
mod ini;
mod png;
mod sys;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use larp_imgui::{Hint, Hit, Keys, Kind, MenuRow, MenuView, Tone};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, ScreenToClient, ValidateRect,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_Y,
    XINPUT_STATE, XInputGetState,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

/// Messages to the window: the game's launch ended, a script ended (both with the exit code in `wParam`).
const WM_GAME_ENDED: u32 = WM_APP + 1;
const WM_SCRIPT_ENDED: u32 = WM_APP + 2;

/// The window's client size at 96 DPI: the menu's panel (1080 wide) at scale 1, edge to edge (`Keys::fill`).
const BASE_W: f32 = 1080.0;
const BASE_H: f32 = 750.0;
/// Rows of the description under the list (the game's menu has 2; options.ini's comments are longer).
const ABOUT_LINES: u32 = 4;
/// The dark behind the menu's translucent plate.
const BACKDROP: [f32; 4] = [0.024, 0.024, 0.035, 1.0];

const RESOLUTIONS: [&str; 9] =
    ["default", "1280x720", "1600x900", "1920x1080", "2560x1080", "2560x1440", "3440x1440", "5120x1440", "3840x2160"];
const BUDGETS: [&str; 10] = ["default", "1000", "1500", "2000", "2500", "3000", "3500", "4000", "5000", "6000"];
const FOLDER_KEYS: [&str; 4] = ["cache_dir", "data_dir", "dlss_dir", "fsr_dir"];
const FOLDER_LABELS: [&str; 4] = ["Cache folder", "Data folder", "DLSS folder", "FSR folder"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Program,
    Runtime,
    FrameRate,
    Resolution,
    DisplayMode,
    Monitor,
    Priority,
    DsTriggers,
    DsLightbar,
    StreamBudget,
    WarmUp,
    MfgUnlocker,
    /// One of `ini::EXTRAS`, by its place there.
    Extra(usize),
    Folder(usize),
    PlayX,
    PlayS,
    SkipIntro,
    Log,
}

/// The row of `ini::EXTRAS` named `key`.
const fn x(key: &str) -> Item {
    let mut i = 0;
    while i < ini::EXTRAS.len() {
        let (a, b) = (ini::EXTRAS[i].key.as_bytes(), key.as_bytes());
        let mut same = a.len() == b.len();
        let mut j = 0;
        while same && j < a.len() {
            same = a[j] == b[j];
            j += 1;
        }
        if same {
            return Item::Extra(i);
        }
        i += 1;
    }
    panic!("no such row in ini::EXTRAS")
}

const PAGES: [(&str, &[Item]); 8] = [
    ("PLAY", &[Item::PlayX, Item::PlayS, Item::SkipIntro, x("movies"), x("log_level"), Item::WarmUp, Item::Priority, Item::Log]),
    ("GAME", &[Item::Program, Item::Runtime, x("first_person")]),
    ("PICTURE", &[Item::FrameRate, Item::Resolution, Item::DisplayMode, Item::Monitor, x("hdr"), x("hud_placement"), x("hud_scale"), Item::StreamBudget]),
    ("UPSCALING", &[x("upscaler"), x("upscaler_quality"), x("sharpening"), x("luma_sharpen"), x("rr_model"), x("frame_generation"), x("frame_generator"), x("fg_backend"), Item::MfgUnlocker]),
    ("EFFECTS", &[x("exposure"), x("vibrance"), x("texture_detail"), x("vignette"), x("screen_overlay"), x("lens_flare"), x("depth_of_field")]),
    ("FOLDERS", &[Item::Folder(0), Item::Folder(1), Item::Folder(2), Item::Folder(3)]),
    ("CONTROLLER", &[Item::DsTriggers, Item::DsLightbar]),
    ("KEYBOARD", &[x("mouse_look"), x("mouse_sensitivity"), x("mouse_invert"), x("vehicle_camera"), x("prompts")]),
];

/// What a key of the foot does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Activate,
    Left,
    Right,
    Reset,
    NextPage,
    Quit,
}

struct Paths {
    root: PathBuf,
    ini: PathBuf,
    game_file: PathBuf,
    exe: PathBuf,
    runtime: [PathBuf; 2],
    log: PathBuf,
    launch: PathBuf,
    agility: PathBuf,
}

/// The MFG Unlocker's DLL where tepes.exe (`exe`) looks for it (`apps/larp/src/mfg.rs` `find`, in its order),
/// or `None`.
fn mfg_dll(exe: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(bin) = exe.parent() {
        candidates.push(bin.join("winmm.dll"));
        candidates.push(bin.join("mfg").join("winmm.dll"));
        if let Some(root) = bin.parent() {
            candidates.push(root.join("mfg").join("winmm.dll"));
        }
        candidates.push(bin.join("mfg").join("MFGUnlocker.dll"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        candidates.push(local.join("larp").join("mfg").join("winmm.dll"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

impl Paths {
    fn find() -> Self {
        // The first folder above the program holding bin\launch.ps1 (a release: the launcher at its top,
        // tepes.exe and the scripts in bin) or scripts\launch.ps1 (a source tree: the program in
        // target\release), else the folder it is started in.
        let exe = std::env::current_exe().ok();
        let scripts_of = |d: &Path| ["bin", "scripts"].into_iter().map(|s| d.join(s)).find(|s| s.join("launch.ps1").is_file());
        let root = exe
            .as_deref()
            .and_then(|e| e.ancestors().skip(1).find(|d| scripts_of(d).is_some()).map(Path::to_owned))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let scripts = scripts_of(&root).unwrap_or_else(|| root.join("scripts"));
        // tepes.exe beside the scripts (a release's bin), else the build's.
        let release = if scripts.join("tepes.exe").is_file() { scripts.clone() } else { root.join("target").join("release") };
        Self {
            ini: root.join("options.ini"),
            game_file: root.join("game-dir.txt"),
            exe: release.join("tepes.exe"),
            runtime: [release.join("D3D12").join("D3D12Core.dll"), release.join("D3D12").join("d3d12SDKLayers.dll")],
            log: root.join("logs").join("play.log"),
            launch: scripts.join("launch.ps1"),
            agility: scripts.join("agility.ps1"),
            root,
        }
    }
}

/// `game-dir.txt`'s first line, as launch.ps1 reads it (a byte-order mark and spaces trimmed).
fn read_game(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().next()?.trim_start_matches('\u{FEFF}').trim().to_owned();
    (!line.is_empty()).then_some(line)
}

/// The program launch.ps1 would start from `named` (a folder: its one `.exe`), or why not.
fn resolve_game(named: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(named);
    if p.is_dir() {
        let programs: Vec<PathBuf> = std::fs::read_dir(&p)
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|f| f.is_file() && f.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
                    .collect()
            })
            .unwrap_or_default();
        return match programs.as_slice() {
            [one] => Ok(one.clone()),
            _ => Err("not one .exe in the folder game-dir.txt names: choose the program".into()),
        };
    }
    if p.is_file() { Ok(p) } else { Err("the program game-dir.txt names is not there: choose it again".into()) }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A path cut from the left to `max` characters.
fn short(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max { path.to_owned() } else { format!("\u{2026}{}", path.chars().skip(n - max + 1).collect::<String>()) }
}

/// The connected displays as Windows numbers them (`\\.\DISPLAY2` is 2), with their sizes, in that order.
fn monitors() -> Vec<(u32, i32, i32)> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: `data` is the Vec below, alive for the enumeration.
        let found = unsafe { &mut *(data.0 as *mut Vec<(u32, i32, i32)>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: a MONITORINFOEXW with its size set.
        if unsafe { GetMonitorInfoW(m, (&raw mut info).cast()) }.as_bool() {
            let n = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..n]);
            let number = name.to_ascii_uppercase().rsplit_once("DISPLAY").and_then(|(_, d)| d.parse().ok());
            if let Some(number) = number {
                let r = info.monitorInfo.rcMonitor;
                found.push((number, r.right - r.left, r.bottom - r.top));
            }
        }
        true.into()
    }
    let mut found = Vec::new();
    // SAFETY: the callback only writes into `found`.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut found as isize)) };
    found.sort_unstable();
    found
}

fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

struct App {
    paths: Paths,
    ini: ini::Ini,
    page: usize,
    cursor: [usize; PAGES.len()],
    skip_intro: bool,
    /// Each folder option's folder while it is set to default/none, so it can be set back.
    folders: [Option<String>; 4],
    /// A line for the help area, and its colour.
    note: Option<(String, Tone)>,
    /// The game started from here is running; a script (agility.ps1) is running.
    game_running: bool,
    script_running: bool,
    quit: bool,
    minimise: bool,
}

/// One row as shown, with the foot's keys and the help text when it is selected.
struct RowView {
    row: MenuRow,
    about: String,
    effect: String,
    tone: Tone,
    hints: Vec<(Vec<&'static str>, String, Act)>,
}

impl App {
    fn new() -> Self {
        let paths = Paths::find();
        let ini = ini::Ini::load(&paths.ini);
        let folders = std::array::from_fn(|i| {
            let v = ini.get(FOLDER_KEYS[i]);
            (!Self::is_word(FOLDER_KEYS[i], &v)).then_some(v)
        });
        let mut app = Self {
            paths,
            ini,
            page: 0,
            cursor: [0; PAGES.len()],
            skip_intro: true,
            folders,
            note: None,
            game_running: false,
            script_running: false,
            quit: false,
            minimise: false,
        };
        // PLAY is the first page; GAME when the program or the runtime is still missing.
        if app.ready().is_err() {
            app.page = PAGES.iter().position(|p| p.0 == "GAME").unwrap_or(0);
        }
        app
    }

    /// `value` is a folder option's word (default, none) rather than a folder.
    fn is_word(key: &str, value: &str) -> bool {
        value.eq_ignore_ascii_case(ini::default_of(key))
    }

    fn item(&self) -> Item {
        let items = PAGES[self.page].1;
        items[self.cursor[self.page].min(items.len() - 1)]
    }

    fn runtime_ready(&self) -> bool {
        self.paths.runtime.iter().all(|p| p.is_file())
    }

    /// Why the game cannot start as things stand, or the program it starts.
    fn ready(&self) -> Result<PathBuf, String> {
        if !self.paths.exe.is_file() {
            return Err("tepes.exe is not built (cargo build --release -p larp)".into());
        }
        if !self.runtime_ready() {
            return Err("the D3D12 runtime is missing (GAME page)".into());
        }
        let named = read_game(&self.paths.game_file).ok_or("no game chosen (GAME page)")?;
        let program = resolve_game(&named)?;
        if let Some(p) = self.ini.problems().into_iter().next() {
            return Err(p);
        }
        Ok(program)
    }

    fn set_note(&mut self, text: impl Into<String>, tone: Tone) {
        self.note = Some((text.into(), tone));
    }

    /// Writes `key = value` into options.ini.
    fn set_option(&mut self, key: &str, value: &str) {
        if let Some(why) = ini::check(key, value) {
            self.set_note(why, Tone::Fixed);
            return;
        }
        match self.ini.set(key, value) {
            Ok(()) => self.note = None,
            Err(e) => self.set_note(format!("options.ini not written: {e}"), Tone::Fixed),
        }
    }

    fn choices(&self, item: Item) -> (&'static str, Vec<String>) {
        let list = |l: &[&str], key: &'static str| {
            let mut v: Vec<String> = l.iter().map(|s| (*s).to_owned()).collect();
            let now = self.ini.get(key);
            if !v.iter().any(|c| c.eq_ignore_ascii_case(&now)) {
                v.push(now);
            }
            (key, v)
        };
        match item {
            Item::FrameRate => list(&["30", "40", "60"], "frame_rate"),
            Item::Resolution => list(&RESOLUTIONS, "resolution"),
            Item::DisplayMode => list(&["window", "borderless"], "display_mode"),
            Item::Monitor => {
                let numbers = monitors().into_iter().map(|m| m.0.to_string()).collect::<Vec<_>>();
                let mut all = vec!["main"];
                all.extend(numbers.iter().map(String::as_str));
                list(&all, "monitor")
            }
            Item::Priority => list(&["normal", "above", "high"], "priority"),
            Item::DsTriggers => list(&["auto", "on", "off"], "ds_triggers"),
            Item::DsLightbar => list(&["default", "red", "amber", "white", "magenta", "off"], "ds_lightbar"),
            Item::StreamBudget => list(&BUDGETS, "stream_budget"),
            Item::WarmUp => list(&["used", "all"], "warm_up"),
            Item::MfgUnlocker => list(&["off", "on"], "mfg_unlocker"),
            Item::Extra(i) => {
                let e = &ini::EXTRAS[i];
                list(&e.values.iter().map(|v| v.0).collect::<Vec<_>>(), e.key)
            }
            _ => ("", Vec::new()),
        }
    }

    fn step(&mut self, item: Item, dir: i32, owner: HWND) {
        match item {
            Item::FrameRate | Item::Resolution | Item::DisplayMode | Item::Monitor | Item::Priority | Item::DsTriggers | Item::DsLightbar | Item::StreamBudget | Item::WarmUp | Item::MfgUnlocker | Item::Extra(_) => {
                let (key, list) = self.choices(item);
                let now = self.ini.get(key);
                let at = list.iter().position(|c| c.eq_ignore_ascii_case(&now)).unwrap_or(0) as i32;
                let next = (at + dir).rem_euclid(list.len() as i32) as usize;
                let v = list[next].clone();
                self.set_option(key, &v);
            }
            Item::Folder(i) => {
                let key = FOLDER_KEYS[i];
                let now = self.ini.get(key);
                if Self::is_word(key, &now) {
                    match self.folders[i].clone() {
                        Some(f) => self.set_option(key, &f),
                        None => self.browse_folder(i, owner),
                    }
                } else {
                    self.folders[i] = Some(now);
                    self.set_option(key, ini::default_of(key));
                }
            }
            Item::SkipIntro => self.skip_intro = !self.skip_intro,
            _ => {}
        }
    }

    fn reset(&mut self, item: Item) {
        match item {
            Item::FrameRate | Item::Resolution | Item::DisplayMode | Item::Monitor | Item::Priority | Item::DsTriggers | Item::DsLightbar | Item::StreamBudget | Item::WarmUp | Item::MfgUnlocker | Item::Extra(_) => {
                let (key, _) = self.choices(item);
                self.set_option(key, ini::default_of(key));
            }
            Item::Folder(i) => {
                let key = FOLDER_KEYS[i];
                let now = self.ini.get(key);
                if !Self::is_word(key, &now) {
                    self.folders[i] = Some(now);
                }
                self.set_option(key, ini::default_of(key));
            }
            Item::SkipIntro => self.skip_intro = true,
            _ => {}
        }
    }

    fn browse_folder(&mut self, i: usize, owner: HWND) {
        let key = FOLDER_KEYS[i];
        let now = self.ini.get(key);
        let start = if Self::is_word(key, &now) { self.folders[i].clone() } else { Some(now) };
        let Some(dir) = sys::pick(owner, true, FOLDER_LABELS[i], start.as_deref().map(Path::new)) else { return };
        let text = dir.display().to_string();
        if text.contains([';', '#']) {
            // launch.ps1 cuts a line at ; or #.
            self.set_note("A folder with ; or # in its name cannot be read back from options.ini.", Tone::Fixed);
            return;
        }
        if i < 2 {
            let inside = |a: &Path, b: &Path| {
                let a = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_owned());
                let b = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_owned());
                a.to_string_lossy().to_lowercase().starts_with(&b.to_string_lossy().to_lowercase())
            };
            if inside(&dir, &self.paths.root) {
                self.set_note("The cache and data folders may not be inside larp-Tepes's folder.", Tone::Fixed);
                return;
            }
        }
        self.folders[i] = Some(text.clone());
        self.set_option(key, &text);
    }

    fn browse_program(&mut self, owner: HWND) {
        let start = read_game(&self.paths.game_file).map(PathBuf::from);
        let Some(program) = sys::pick(owner, false, "The game's program", start.as_deref()) else { return };
        if !program.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
            self.set_note(format!("{} is not a program (.exe)", file_name(&program)), Tone::Fixed);
            return;
        }
        // As configure.ps1 writes it: `Set-Content -Encoding utf8` (Windows PowerShell: a byte-order mark, CRLF).
        let text = format!("\u{FEFF}{}\r\n", program.display());
        match std::fs::write(&self.paths.game_file, text.as_bytes()) {
            Ok(()) => self.set_note("Saved in game-dir.txt.", Tone::Now),
            Err(e) => self.set_note(format!("game-dir.txt not written: {e}"), Tone::Fixed),
        }
    }

    fn launch(&mut self, series_s: bool, owner: HWND) {
        if self.game_running {
            self.set_note("The game is already running from here.", Tone::Fixed);
            return;
        }
        if let Err(why) = self.ready() {
            self.set_note(capital(&why), Tone::Fixed);
            return;
        }
        let mut args = Vec::new();
        if series_s {
            args.push("-SeriesS");
        }
        if !self.skip_intro {
            args.push("-Intro");
        }
        // As the .cmd files: launch.ps1 in a console; it stays open with a pause only if the launch fails.
        let line = format!("{} || (pause & exit /b 1)", sys::powershell(&self.paths.launch, &args));
        match sys::start(&line, &self.paths.root, owner, WM_GAME_ENDED) {
            Ok(()) => {
                self.game_running = true;
                self.minimise = true;
                self.set_note(format!("Started as Series {}. Log: logs\\play.log", if series_s { 'S' } else { 'X' }), Tone::Now);
            }
            Err(e) => self.set_note(format!("Could not start launch.ps1: {e}"), Tone::Fixed),
        }
    }

    fn fetch_runtime(&mut self, owner: HWND) {
        if self.script_running {
            return;
        }
        let line = format!("{} & pause", sys::powershell(&self.paths.agility, &[]));
        match sys::start(&line, &self.paths.root, owner, WM_SCRIPT_ENDED) {
            Ok(()) => {
                self.script_running = true;
                self.set_note("agility.ps1 is running in its own window.", Tone::Now);
            }
            Err(e) => self.set_note(format!("Could not start agility.ps1: {e}"), Tone::Fixed),
        }
    }

    fn activate(&mut self, item: Item, owner: HWND) {
        match item {
            Item::Program => self.browse_program(owner),
            Item::Runtime => self.fetch_runtime(owner),
            Item::FrameRate | Item::Resolution | Item::DisplayMode | Item::Monitor | Item::Priority | Item::DsTriggers | Item::DsLightbar | Item::StreamBudget | Item::WarmUp | Item::MfgUnlocker | Item::Extra(_) | Item::SkipIntro => self.step(item, 1, owner),
            Item::Folder(i) => self.browse_folder(i, owner),
            Item::PlayX => self.launch(false, owner),
            Item::PlayS => self.launch(true, owner),
            Item::Log => {
                if !self.paths.log.is_file() {
                    self.set_note("No log yet: it is written at each launch.", Tone::Fixed);
                } else if !sys::open(&self.paths.log) {
                    self.set_note("The log could not be opened.", Tone::Fixed);
                }
            }
        }
    }

    fn act(&mut self, act: Act, owner: HWND) {
        let item = self.item();
        match act {
            Act::Activate => self.activate(item, owner),
            Act::Left => self.step(item, -1, owner),
            Act::Right => self.step(item, 1, owner),
            Act::Reset => self.reset(item),
            Act::NextPage => self.turn(1),
            Act::Quit => self.quit = true,
        }
    }

    fn turn(&mut self, dir: i32) {
        self.page = (self.page as i32 + dir).rem_euclid(PAGES.len() as i32) as usize;
    }

    fn move_cursor(&mut self, dir: i32) {
        let n = PAGES[self.page].1.len() as i32;
        self.cursor[self.page] = (self.cursor[self.page] as i32 + dir).rem_euclid(n) as usize;
    }

    fn row(&self, item: Item) -> RowView {
        let page_keys = |mut h: Vec<(Vec<&'static str>, String, Act)>| {
            h.push((vec!["Q", "E"], "Page".into(), Act::NextPage));
            h.push((vec!["B", "Esc"], "Quit".into(), Act::Quit));
            h
        };
        let later = "Saved in options.ini at once: used at the next start.";
        match item {
            Item::Program => {
                let named = read_game(&self.paths.game_file);
                let (value, fixed, effect) = match named.as_deref().map(resolve_game) {
                    None => ("Not chosen".to_owned(), true, "Choose the game's program to play.".to_owned()),
                    Some(Ok(p)) => (short(&file_name(&p), 40), false, "Saved in game-dir.txt, as configure.cmd writes it.".to_owned()),
                    Some(Err(e)) => ("Not found".to_owned(), true, capital(&e)),
                };
                // The file's name only: the picker shows where it is.
                let about = "The game's program (its .exe), kept in game-dir.txt in larp-Tepes's folder; series-x.cmd and series-s.cmd read it too. Enter opens a file picker at its folder.".to_owned();
                RowView {
                    row: MenuRow { label: "Game program".into(), value, kind: Kind::Action, fixed, ..Default::default() },
                    about,
                    effect,
                    tone: if fixed { Tone::Fixed } else { Tone::Dim },
                    hints: page_keys(vec![(vec!["A", "Enter"], "Browse".into(), Act::Activate)]),
                }
            }
            Item::Runtime => {
                let ready = self.runtime_ready();
                let value = if self.script_running { "Fetching\u{2026}" } else if ready { "Ready" } else { "Missing" };
                RowView {
                    row: MenuRow { label: "D3D12 runtime".into(), value: value.into(), kind: Kind::Action, fixed: !ready, ..Default::default() },
                    about: "Microsoft's D3D12 Agility SDK runtime 1.620.2 (D3D12Core.dll, d3d12SDKLayers.dll) in target\\release\\D3D12, beside tepes.exe; without it the game stops at its start. Enter runs scripts\\agility.ps1, which downloads it from nuget.org and checks each file's SHA-256 and Microsoft signature; safe to run again.".into(),
                    effect: if ready { "Ready: both files are in place.".into() } else { "Missing: the game cannot start without it.".into() },
                    tone: if ready { Tone::Now } else { Tone::Fixed },
                    hints: page_keys(vec![(vec!["A", "Enter"], "Fetch".into(), Act::Activate)]),
                }
            }
            Item::FrameRate | Item::Resolution | Item::DisplayMode | Item::Monitor | Item::Priority | Item::DsTriggers | Item::DsLightbar | Item::StreamBudget | Item::WarmUp | Item::MfgUnlocker | Item::Extra(_) => {
                let (key, list) = self.choices(item);
                let now = self.ini.get(key);
                let at = list.iter().position(|c| c.eq_ignore_ascii_case(&now)).unwrap_or(0);
                let bad = ini::check(key, &now);
                let mut value = capital(&now);
                if item == Item::StreamBudget && now != "default" {
                    value = format!("{now} MB");
                }
                if item == Item::Monitor && now != "main" {
                    value = match monitors().into_iter().find(|m| m.0.to_string() == now) {
                        Some((n, w, h)) => format!("Display {n} ({w}x{h})"),
                        None => format!("Display {now} (not connected)"),
                    };
                }
                if item == Item::Priority && now == "above" {
                    value = "Above normal".into();
                }
                if let Item::Extra(i) = item {
                    if let Some(shown) = ini::EXTRAS[i].values.iter().find(|v| v.0.eq_ignore_ascii_case(&now)) {
                        value = shown.1.into();
                    }
                }
                let label = match item {
                    Item::FrameRate => "Frame rate",
                    Item::Resolution => "Resolution",
                    Item::DisplayMode => "Display mode",
                    Item::Monitor => "Display",
                    Item::Priority => "Process priority",
                    Item::DsTriggers => "Adaptive triggers",
                    Item::DsLightbar => "Light bar",
                    Item::WarmUp => "Pipeline warm-up",
                    Item::MfgUnlocker => "MFG Unlocker",
                    Item::Extra(i) => ini::EXTRAS[i].label,
                    _ => "Stream budget",
                };
                RowView {
                    row: MenuRow {
                        label: label.into(),
                        value,
                        index: at as u32 + 1,
                        count: list.len() as u32,
                        kind: Kind::Choice,
                        fixed: bad.is_some(),
                        later: true,
                        default: now.eq_ignore_ascii_case(ini::default_of(key)),
                    },
                    about: self.ini.help(key),
                    effect: match (bad, item) {
                        (Some(b), _) => capital(&b),
                        (None, Item::MfgUnlocker) => match mfg_dll(&self.paths.exe) {
                            Some(found) => format!("winmm.dll found: {}. {later}", short(&found.display().to_string(), 60)),
                            None => "winmm.dll not found: get it from github.com/dashdogy/MFG-Unlocker and put it in \
                                     bin\\mfg. Without it, on changes nothing."
                                .into(),
                        },
                        (None, _) => later.to_owned(),
                    },
                    tone: Tone::Later,
                    hints: page_keys(vec![
                        (vec!["\u{2190}", "\u{2192}"], "Change".into(), Act::Right),
                        (vec!["Y", "R"], "Default".into(), Act::Reset),
                    ]),
                }
            }
            Item::Folder(i) => {
                let key = FOLDER_KEYS[i];
                let now = self.ini.get(key);
                let word = Self::is_word(key, &now);
                let value = if word { capital(&now) } else { short(&now, 44) };
                let missing = !word && !Path::new(&now).is_dir();
                RowView {
                    row: MenuRow {
                        label: FOLDER_LABELS[i].into(),
                        value,
                        index: if word { 1 } else { 2 },
                        count: 2,
                        kind: Kind::Choice,
                        fixed: missing && i >= 2,
                        later: true,
                        default: word,
                    },
                    about: if word { self.ini.help(key) } else { format!("{now}. {}", self.ini.help(key)) },
                    effect: if missing && i >= 2 { "That folder is not there.".into() } else { later.into() },
                    tone: Tone::Later,
                    hints: page_keys(vec![
                        (vec!["A", "Enter"], "Browse".into(), Act::Activate),
                        (vec!["\u{2190}", "\u{2192}"], "Change".into(), Act::Right),
                        (vec!["Y", "R"], "Default".into(), Act::Reset),
                    ]),
                }
            }
            Item::PlayX | Item::PlayS => {
                let s = item == Item::PlayS;
                let ready = self.ready();
                let value = if self.game_running { "Running\u{2026}".to_owned() } else { "Play".to_owned() };
                RowView {
                    row: MenuRow {
                        label: if s { "Play as Series S".into() } else { "Play as Series X".into() },
                        value,
                        kind: Kind::Action,
                        fixed: ready.is_err(),
                        ..Default::default()
                    },
                    about: format!(
                        "Starts the game as {} does: launch.ps1 in a console of its own, with options.ini and game-dir.txt as they stand. The game sees a Series {}{}. The launcher minimises and comes back when the game ends.",
                        if s { "series-s.cmd" } else { "series-x.cmd" },
                        if s { 'S' } else { 'X' },
                        if s { " (less memory, the Series S's picture)" } else { "" },
                    ),
                    effect: match ready {
                        Ok(_) => "Ready. The log is logs\\play.log, written anew at each launch.".into(),
                        Err(e) => capital(&e),
                    },
                    tone: if self.ready().is_ok() { Tone::Now } else { Tone::Fixed },
                    hints: page_keys(vec![(vec!["A", "Enter"], "Play".into(), Act::Activate)]),
                }
            }
            Item::SkipIntro => RowView {
                row: MenuRow {
                    label: "Skip intro".into(),
                    value: if self.skip_intro { "On".into() } else { "Off".into() },
                    index: if self.skip_intro { 1 } else { 2 },
                    count: 2,
                    kind: Kind::Switch(self.skip_intro),
                    default: self.skip_intro,
                    ..Default::default()
                },
                about: "Starts at the game's menus, past its intro video (as series-x.cmd does). Off: the intro plays, as series-x.cmd -Intro.".into(),
                effect: "For the next launch from here.".into(),
                tone: Tone::Dim,
                hints: page_keys(vec![(vec!["A", "Enter"], "Switch".into(), Act::Activate)]),
            },
            Item::Log => RowView {
                row: MenuRow { label: "Log".into(), value: "logs\\play.log".into(), kind: Kind::Action, ..Default::default() },
                about: "logs\\play.log in larp-Tepes's folder: what larp-Tepes writes as the game runs (its output and errors), written anew at each launch. Enter opens it.".into(),
                effect: if self.paths.log.is_file() { "Enter opens it.".into() } else { "Not written yet.".into() },
                tone: Tone::Dim,
                hints: page_keys(vec![(vec!["A", "Enter"], "Open".into(), Act::Activate)]),
            },
        }
    }

    /// The menu as it stands, its keys, and what each key of the foot does.
    fn view(&self) -> (MenuView, Keys, Vec<Act>) {
        let items = PAGES[self.page].1;
        let at = self.cursor[self.page].min(items.len() - 1);
        let rows: Vec<RowView> = items.iter().map(|&i| self.row(i)).collect();
        let sel = &rows[at];
        let problem = self.ini.problems().into_iter().next();
        let note = match (&self.note, problem) {
            (Some((n, _)), _) => n.clone(),
            (None, Some(p)) => p,
            (None, None) => String::new(),
        };
        // A note's colour wins over the line's when there is one.
        let tone = match &self.note {
            Some((_, t)) => *t,
            None if !note.is_empty() => Tone::Fixed,
            None => sel.tone,
        };
        let menu = MenuView {
            title: "LARP-TEPES".into(),
            tabs: PAGES.iter().map(|p| p.0.to_owned()).collect(),
            tab_shown: self.page,
            section: PAGES[self.page].0.into(),
            rows: rows.iter().map(|r| r.row.clone()).collect(),
            cursor: at,
            editing: false,
            about: sel.about.clone(),
            effect: sel.effect.clone(),
            effect_tone: tone,
            note,
        };
        let keys = Keys {
            corner: Some(("M".into(), "Minimise".into())),
            hints: sel.hints.iter().map(|(k, t, _)| Hint { keys: k.iter().map(|s| (*s).to_owned()).collect(), text: t.clone() }).collect(),
            about_lines: ABOUT_LINES,
            fill: true,
        };
        (menu, keys, sel.hints.iter().map(|h| h.2).collect())
    }
}

// ---- the window --------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Ev {
    Key(u16),
    Click(f32, f32),
    Wheel(i32),
    Size(u32, u32),
    Minimised(bool),
    Dpi,
    Paint,
    Focus(bool),
    GameEnded(u32),
    ScriptEnded,
}

thread_local! {
    static EVENTS: RefCell<Vec<Ev>> = const { RefCell::new(Vec::new()) };
}

fn push(e: Ev) {
    EVENTS.with(|q| q.borrow_mut().push(e));
}

fn lo(l: LPARAM) -> i32 {
    (l.0 & 0xFFFF) as i16 as i32
}
fn hi(l: LPARAM) -> i32 {
    ((l.0 >> 16) & 0xFFFF) as i16 as i32
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => {
                // Not on a tab, row or key: the window is dragged from there.
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if r.0 as u32 == HTCLIENT {
                    let mut p = POINT { x: lo(lp), y: hi(lp) };
                    let _ = ScreenToClient(hwnd, &mut p);
                    if larp_imgui::hit(p.x as f32, p.y as f32) == Hit::None {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                r
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if wp.0 as u16 != VK_F4.0 => {
                push(Ev::Key(wp.0 as u16));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                push(Ev::Click(lo(lp) as f32, hi(lp) as f32));
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                push(Ev::Wheel(hi(LPARAM(wp.0 as isize))));
                LRESULT(0)
            }
            WM_SIZE => {
                let minimised = wp.0 as u32 == SIZE_MINIMIZED;
                push(Ev::Minimised(minimised));
                if !minimised {
                    push(Ev::Size(lo(lp) as u32 & 0xFFFF, hi(lp) as u32 & 0xFFFF));
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                push(Ev::Dpi);
                LRESULT(0)
            }
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                push(Ev::Paint);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_ACTIVATE => {
                push(Ev::Focus((wp.0 & 0xFFFF) as u32 != WA_INACTIVE));
                LRESULT(0)
            }
            WM_GAME_ENDED => {
                push(Ev::GameEnded(wp.0 as u32));
                LRESULT(0)
            }
            WM_SCRIPT_ENDED => {
                push(Ev::ScriptEnded);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F4, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_TAB, VK_UP,
};

/// A key's work. True if anything may have changed.
fn key(app: &mut App, vk: u16, hwnd: HWND) {
    let k = |v: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| vk == v.0;
    if k(VK_UP) {
        app.move_cursor(-1);
    } else if k(VK_DOWN) {
        app.move_cursor(1);
    } else if k(VK_HOME) {
        app.cursor[app.page] = 0;
    } else if k(VK_END) {
        app.cursor[app.page] = PAGES[app.page].1.len() - 1;
    } else if k(VK_LEFT) {
        app.act(Act::Left, hwnd);
    } else if k(VK_RIGHT) {
        app.act(Act::Right, hwnd);
    } else if k(VK_RETURN) || k(VK_SPACE) {
        app.act(Act::Activate, hwnd);
    } else if k(VK_ESCAPE) {
        app.act(Act::Quit, hwnd);
    } else if k(VK_TAB) {
        let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        app.turn(if back { -1 } else { 1 });
    } else if k(VK_PRIOR) || vk == b'Q' as u16 {
        app.turn(-1);
    } else if k(VK_NEXT) || vk == b'E' as u16 {
        app.turn(1);
    } else if k(VK_DELETE) || k(VK_BACK) || vk == b'R' as u16 {
        app.act(Act::Reset, hwnd);
    } else if vk == b'M' as u16 {
        app.minimise = true;
    } else if (b'1'..=b'4').contains(&(vk as u8)) && vk < 0x100 {
        app.page = (vk as u8 - b'1') as usize;
    }
}

fn click(app: &mut App, x: f32, y: f32, hints: &[Act], hwnd: HWND) {
    match larp_imgui::hit(x, y) {
        Hit::Tab(i) => app.page = i.min(PAGES.len() - 1),
        Hit::PrevTab => app.turn(-1),
        Hit::NextTab => app.turn(1),
        Hit::Row(i) => {
            let was = app.cursor[app.page];
            app.cursor[app.page] = i.min(PAGES[app.page].1.len() - 1);
            let item = app.item();
            let button = matches!(
                item,
                Item::Program | Item::Runtime | Item::PlayX | Item::PlayS | Item::SkipIntro | Item::Log
            );
            if button || was == i {
                app.activate(item, hwnd);
            }
        }
        Hit::RowLeft(i) => {
            app.cursor[app.page] = i.min(PAGES[app.page].1.len() - 1);
            app.act(Act::Left, hwnd);
        }
        Hit::RowRight(i) => {
            app.cursor[app.page] = i.min(PAGES[app.page].1.len() - 1);
            app.act(Act::Right, hwnd);
        }
        Hit::Hint(i) => {
            if let Some(&a) = hints.get(i) {
                app.act(a, hwnd);
            }
        }
        Hit::Corner => app.minimise = true,
        Hit::None => {}
    }
}

/// A pad's buttons as keys: pressed ones, and directions repeating while held.
struct Pad {
    held: u16,
    repeat_at: Option<Instant>,
    connected: [bool; 4],
    scanned: Option<Instant>,
}

impl Pad {
    fn poll(&mut self, now: Instant) -> Vec<u16> {
        // Pads not there are slow to ask after: those are looked for every two seconds.
        let scan = self.scanned.is_none_or(|t| now - t > Duration::from_secs(2));
        if scan {
            self.scanned = Some(now);
        }
        let mut buttons = 0u16;
        let mut stick = (0i32, 0i32);
        for i in 0..4 {
            if !scan && !self.connected[i] {
                continue;
            }
            let mut s = XINPUT_STATE::default();
            let ok = unsafe { XInputGetState(i as u32, &mut s) } == 0;
            self.connected[i] = ok;
            if ok {
                buttons |= s.Gamepad.wButtons.0;
                stick = (s.Gamepad.sThumbLX as i32, s.Gamepad.sThumbLY as i32);
            }
        }
        const DEAD: i32 = 16000;
        if stick.1 > DEAD {
            buttons |= XINPUT_GAMEPAD_DPAD_UP.0;
        } else if stick.1 < -DEAD {
            buttons |= XINPUT_GAMEPAD_DPAD_DOWN.0;
        }
        if stick.0 > DEAD {
            buttons |= XINPUT_GAMEPAD_DPAD_RIGHT.0;
        } else if stick.0 < -DEAD {
            buttons |= XINPUT_GAMEPAD_DPAD_LEFT.0;
        }
        let pressed = buttons & !self.held;
        let dirs = XINPUT_GAMEPAD_DPAD_UP.0 | XINPUT_GAMEPAD_DPAD_DOWN.0 | XINPUT_GAMEPAD_DPAD_LEFT.0 | XINPUT_GAMEPAD_DPAD_RIGHT.0;
        let mut fire = pressed;
        if pressed & dirs != 0 {
            self.repeat_at = Some(now + Duration::from_millis(350));
        } else if buttons & dirs != 0 {
            if self.repeat_at.is_some_and(|t| now >= t) {
                fire |= buttons & dirs;
                self.repeat_at = Some(now + Duration::from_millis(90));
            }
        } else {
            self.repeat_at = None;
        }
        self.held = buttons;
        let map: [(u16, u16); 9] = [
            (XINPUT_GAMEPAD_DPAD_UP.0, VK_UP.0),
            (XINPUT_GAMEPAD_DPAD_DOWN.0, VK_DOWN.0),
            (XINPUT_GAMEPAD_DPAD_LEFT.0, VK_LEFT.0),
            (XINPUT_GAMEPAD_DPAD_RIGHT.0, VK_RIGHT.0),
            (XINPUT_GAMEPAD_A.0, VK_RETURN.0),
            (XINPUT_GAMEPAD_B.0, VK_ESCAPE.0),
            (XINPUT_GAMEPAD_Y.0, b'R' as u16),
            (XINPUT_GAMEPAD_LEFT_SHOULDER.0, VK_PRIOR.0),
            (XINPUT_GAMEPAD_RIGHT_SHOULDER.0, VK_NEXT.0),
        ];
        map.iter().filter(|(b, _)| fire & b != 0).map(|(_, k)| *k).collect()
    }
}

fn clock() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// The window's outer size for the client size above at `dpi`, with its title bar and frame.
fn window_size(dpi: u32) -> (i32, i32) {
    let s = dpi as f32 / 96.0;
    let mut r = RECT { left: 0, top: 0, right: (BASE_W * s).round() as i32, bottom: (BASE_H * s).round() as i32 };
    // SAFETY: a plain rectangle the call widens.
    let _ = unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_APPWINDOW, dpi) };
    (r.right - r.left, r.bottom - r.top)
}

/// A window with a title bar (its close and minimise buttons), not resizable.
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

fn run() -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(None, IDI_APPLICATION)?,
            lpszClassName: w!("tepes-launcher"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let (w0, h0) = window_size(96);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("tepes-launcher"),
            w!("larp-Tepes"),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w0,
            h0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        // A dark title bar in the panel's colour (its top left, 17, 19, 25), and a border of the same.
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        let bar: u32 = 0x0019_1311;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &bar as *const _ as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &bar as *const _ as *const _, 4);
        let text: u32 = 0x00E6_E6E6;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &text as *const _ as *const _, 4);
        // Sized for its screen's scale, in the middle of its work area.
        let dpi = GetDpiForWindow(hwnd).max(96);
        let (w, h) = window_size(dpi);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(monitor, &mut mi);
        let wa = mi.rcWork;
        let (w, h) = (w.min(wa.right - wa.left), h.min(wa.bottom - wa.top));
        let x = wa.left + (wa.right - wa.left - w) / 2;
        let y = wa.top + (wa.bottom - wa.top - h) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER);

        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let mut gpu = gpu::Gpu::new(hwnd, (client.right - client.left).max(1) as u32, (client.bottom - client.top).max(1) as u32)?;
        let mut app = App::new();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);

        let mut pad = Pad { held: 0, repeat_at: None, connected: [false; 4], scanned: None };
        let mut animate_until = Instant::now() + Duration::from_secs(1);
        let mut minimised = false;
        let mut focused = true;
        let mut hints: Vec<Act> = Vec::new();
        let mut msg = MSG::default();
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let now = Instant::now();
            let mut events = EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
            if focused && !minimised {
                events.extend(pad.poll(now).into_iter().map(Ev::Key));
            }
            for e in events {
                let was = (app.page, app.item());
                match e {
                    Ev::Key(vk) => key(&mut app, vk, hwnd),
                    Ev::Click(x, y) => click(&mut app, x, y, &hints, hwnd),
                    Ev::Wheel(d) => app.move_cursor(if d > 0 { -1 } else { 1 }),
                    Ev::Size(w, h) => {
                        if w > 0 && h > 0 {
                            gpu.resize(w, h)?;
                        }
                    }
                    Ev::Minimised(m) => minimised = m,
                    Ev::Dpi | Ev::Paint => {}
                    Ev::Focus(f) => {
                        focused = f;
                        if f {
                            // options.ini may have been changed by hand meanwhile.
                            app.ini = ini::Ini::load(&app.paths.ini);
                        }
                    }
                    Ev::GameEnded(code) => {
                        app.game_running = false;
                        if code == 0 {
                            app.set_note("The game ended. Log: logs\\play.log", Tone::Now);
                        } else {
                            app.set_note("The launch ended with an error: see its console and logs\\play.log", Tone::Fixed);
                        }
                        app.ini = ini::Ini::load(&app.paths.ini);
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    Ev::ScriptEnded => {
                        app.script_running = false;
                        if app.runtime_ready() {
                            app.set_note("The D3D12 runtime is in place.", Tone::Now);
                        } else {
                            app.set_note("agility.ps1 did not put the runtime in place: see its window.", Tone::Fixed);
                        }
                    }
                }
                // A note belongs to the row it was made on.
                if (app.page, app.item()) != was {
                    app.note = None;
                }
                animate_until = Instant::now() + Duration::from_millis(700);
            }
            if app.quit {
                let _ = DestroyWindow(hwnd);
                app.quit = false;
                continue;
            }
            if app.minimise {
                app.minimise = false;
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            if !minimised && Instant::now() < animate_until {
                let (menu, keys, acts) = app.view();
                hints = acts;
                let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                gpu.draw(&menu, &keys, scale, clock(), BACKDROP)?;
            } else {
                // Idle: wake for messages, and for the pad while the window has the focus.
                let wait = if focused && !minimised { 16 } else { INFINITE_WAIT };
                MsgWaitForMultipleObjects(None, false, wait, QS_ALLINPUT);
            }
        }
    }
}

const INFINITE_WAIT: u32 = u32::MAX;

/// `--screenshot <file.png> [--page <name>]`: the window's picture, drawn on a device of its own, settled after
/// its opening.
fn screenshot(path: &Path, page: Option<&str>) -> Result<(), String> {
    let mut app = App::new();
    if let Some(p) = page {
        app.page = PAGES
            .iter()
            .position(|(name, _)| name.eq_ignore_ascii_case(p))
            .ok_or_else(|| format!("no page {p}: game, picture, upscaling, effects, folders, controller, keyboard or play"))?;
    }
    let (menu, keys, _) = app.view();
    let (w, h) = (BASE_W as u32, BASE_H as u32);
    let back: Vec<u8> = (0..w * h).flat_map(|_| BACKDROP.map(|c| (c * 255.0).round() as u8)).collect();
    let steps: Vec<(Option<&MenuView>, f64, bool)> = (0..40).map(|i| (Some(&menu), i as f64 / 60.0, i == 39)).collect();
    let pictures = larp_imgui::preview_keyed(&steps, Some(&keys), None, w, h, Some(&back));
    let picture = pictures.first().ok_or("nothing drawn (no D3D12 device?)")?;
    png::write(path, w, h, picture).map_err(|e| format!("{}: {e}", path.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(at) = args.iter().position(|a| a == "--screenshot") {
        let Some(file) = args.get(at + 1) else {
            eprintln!("--screenshot <file.png> [--page game|picture|upscaling|effects|folders|controller|keyboard|play]");
            std::process::exit(2);
        };
        let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).map(String::as_str);
        match screenshot(Path::new(file), page) {
            Ok(()) => println!("{file}"),
            Err(e) => {
                eprintln!("screenshot: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(e) = run() {
        unsafe {
            MessageBoxW(None, &HSTRING::from(format!("The launcher could not start: {e}")), w!("larp-Tepes"), MB_ICONERROR);
        }
    }
}
