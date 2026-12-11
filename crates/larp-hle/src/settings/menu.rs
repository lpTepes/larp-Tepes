//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until what was held as it closed is let go (at most [`SWALLOW_MAX`];
//! larpcity 2cf1ff7), the title is given no pad or keyboard input. Drawn by
//! `larp_gpu::overlay`.

use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use super::{Pick, QUEUED, State, file, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
/// Every option of the page shown back to its default (pressed twice: the first press asks).
pub const RESET_PAGE: u32 = 0x400;
/// How long after the first press of [`RESET_PAGE`] the second one resets.
const RESET_WITHIN: Duration = Duration::from_secs(3);
/// Not the menu's: F7 (`LARP_FIRST_PERSON_KEY`) switches the `first_person` option, menu open or not.
pub const FIRST_PERSON: u32 = 0x200;
pub const TOGGLE: u32 = 0x100;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);
/// The longest the input held as the menu closes is kept from the title (larpcity 2cf1ff7,
/// #1254): long enough for a slow close, short enough that a stuck key cannot lock it out.
pub(crate) const SWALLOW_MAX: Duration = Duration::from_secs(2);

/// The digital input held as the menu closed (its actions, the pad's buttons, the keys),
/// kept from the title until each is let go or [`SWALLOW_MAX`] has passed. A stick's drift
/// or a key pressed after the close does not keep it (larpcity 2cf1ff7).
#[derive(Clone, Debug)]
pub(crate) struct Swallow {
    actions: u32,
    pad_buttons: u32,
    vks: Vec<u8>,
    deadline: Instant,
}

impl Swallow {
    pub(crate) fn start(actions: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> Self {
        Self { actions, pad_buttons, vks: raw_vks.to_vec(), deadline: now + SWALLOW_MAX }
    }

    fn any_held(&self, held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
        held & self.actions != 0 || pad_buttons & self.pad_buttons != 0 || self.vks.iter().any(|vk| raw_vks.contains(vk))
    }

    pub(crate) fn active(&self, held: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> bool {
        now < self.deadline && self.any_held(held, pad_buttons, raw_vks)
    }
}

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGES.len()],
    top: [usize; PAGES.len()],
    /// The page whose reset was asked for, and when: a second press of
    /// [`RESET_PAGE`] within [`RESET_WITHIN`] resets it.
    reset_asked: Option<(usize, Instant)>,
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default).
    edit: Option<usize>,
    /// What was held at the last poll: the actions, the pad's buttons, the keys.
    held: u32,
    last_pad_buttons: u32,
    last_vks: Vec<u8>,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing while what closed it is held (bounded).
    swallow: Option<Swallow>,
    /// A line for the next panel (a refused change).
    note: Option<String>,
}

const PAGES: [Page; Page::ALL.len()] = Page::ALL;

/// The options of page `page`, by index into the state's.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == PAGES[page])
        .collect()
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// The menu's share of a poll of the input: `held`, the actions held now,
/// `pad_buttons` the pad's buttons held (no stick or trigger) and `raw_vks`
/// the keys held. True if the title is to get no input from this poll.
pub fn input(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let pressed = held & !s.menu.held;
    s.menu.held = held;
    s.menu.last_pad_buttons = pad_buttons;
    s.menu.last_vks.clear();
    s.menu.last_vks.extend_from_slice(raw_vks);
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        // Its choices are off, on.
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.swallow = None;
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        return post_close_step(&mut s.menu.swallow, held, pad_buttons, raw_vks, Instant::now());
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

/// After the menu closed: whether the title still gets nothing this poll (what closed it is
/// still held, within [`SWALLOW_MAX`]); the swallow ends once not.
fn post_close_step(swallow: &mut Option<Swallow>, held: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> bool {
    let Some(sw) = swallow.as_ref() else {
        return false;
    };
    if sw.active(held, pad_buttons, raw_vks, now) {
        return true;
    }
    if sw.any_held(held, pad_buttons, raw_vks) {
        tracing::warn!("settings menu: what closed it was still held after {} ms; the title gets it again", SWALLOW_MAX.as_millis());
    }
    *swallow = None;
    false
}

fn close(s: &mut State) {
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = Some(Swallow::start(s.menu.held, s.menu.last_pad_buttons, &s.menu.last_vks, Instant::now()));
    overlay::hide();
    overlay::menu::hide();
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if act & RESET_PAGE != 0 && s.menu.edit.is_none() {
        let now = Instant::now();
        match s.menu.reset_asked.take() {
            Some((asked, when)) if asked == page && now.duration_since(when) < RESET_WITHIN => reset_page(s, page),
            _ => {
                s.menu.reset_asked = Some((page, now));
                s.menu.note = Some(format!(
                    "Press Y or R again to set every option of {} to its default.",
                    PAGES[page].name()
                ));
            }
        }
        return;
    }
    s.menu.reset_asked = None;
    if let Some(e) = s.menu.edit {
        let n = s.opts[o].def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGES.len() - 1) % PAGES.len();
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGES.len();
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(format!(
                    "Fixed by {var} in the environment: not changed here."
                ))
            }
            None => s.menu.edit = Some(index(s.opts[o].wanted)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    // The cursor's row stays in view.
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// Every option of page `page` back to its default (one not fixed by the
/// environment), each as a change of its own ([`change`]).
fn reset_page(s: &mut State, page: usize) {
    let list = on_page(s, page);
    let mut reset = 0;
    for o in list {
        if s.opts[o].env.is_some() || s.opts[o].wanted.is_none() {
            continue;
        }
        change(s, o, None);
        reset += 1;
    }
    s.menu.note = Some(match reset {
        0 => format!("{}: every option was at its default already.", PAGES[page].name()),
        n => format!("{}: {n} option{} set to its default.", PAGES[page].name(), if n == 1 { "" } else { "s" }),
    });
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

/// Words of `text` in lines of at most `width` characters.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span {
        column,
        text: text.into(),
        tone,
    }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    if overlay::menu::on() {
        show_drawn(s);
        return;
    }
    let page = s.menu.page;
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    // The title, with where the cursor is and the key that hides the menu
    // at the right; under it the pages as a tab bar, with the keys that
    // change the page at its ends (pad and keyboard, as the series' menus
    // show them).
    let right = format!("{}/{}   F10", at + 1, list.len());
    rows.push(row(Band::Title, vec![span(1, "larp-Tepes settings", Tone::Heading), span(COLUMNS - right.len() as u16, right, Tone::Dim)]));
    let mut tabs = vec![span(0, "LB  Q", Tone::Dim)];
    tabs.extend(PAGES.iter().map(|page| span(0, page.name(), Tone::Text)));
    tabs.push(span(0, "E  RB", Tone::Dim));
    rows.push(row(Band::Tabs { shown: page }, tabs));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = effect(s, selected);
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Q/E or LB/RB page   A/Enter change   Y/R reset page   B/Esc close"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

/// When the selected option's change takes effect, in its tone, and a line of what runs (or what the layer does
/// with it).
fn effect(s: &State, selected: Option<&super::Opt>) -> (String, Tone, String) {
    match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                String::new(),
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) { Tone::Now } else { Tone::Later };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    }
}

/// `text` with its first letter a capital.
fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The menu as it stands for the ImGui drawing (`LARP_MENU=imgui`, `larp_gpu::overlay::menu`), shown from the next
/// present: every option of the page (the drawing scrolls), the cursor, the value being chosen.
fn show_drawn(s: &State) {
    use overlay::menu::{Kind, MenuRow, MenuView, Tone as Ink};
    let page = s.menu.page;
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let rows = list
        .iter()
        .enumerate()
        .map(|(i, &o)| {
            let opt = &s.opts[o];
            let shown = if i == at { s.menu.edit.map_or(opt.wanted, pick) } else { opt.wanted };
            let switch = opt.def.choices.iter().map(|c| c.text).eq(["off", "on"]);
            let on = match shown {
                Some(c) => opt.def.choices[c].value != 0.0,
                None => opt.title.is_some_and(|v| v != 0.0),
            };
            let value = match &opt.env {
                Some((text, _)) => text.clone(),
                None => capital(&opt.text(shown)),
            };
            MenuRow {
                label: opt.def.label.to_owned(),
                value,
                index: index(shown) as u32 + 1,
                count: opt.def.choices.len() as u32 + 1,
                kind: if switch { Kind::Switch(on) } else { Kind::Choice },
                fixed: opt.env.is_some(),
                later: matches!(opt.when(s.live), When::Start(_)),
                default: shown.is_none(),
            }
        })
        .collect();
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let (effect, tone, state_line) = effect(s, selected);
    let mut note = s.menu.note.clone().unwrap_or(state_line);
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        note = "No hooks for this build: the title's settings are not changed.".to_owned();
    }
    overlay::menu::show(MenuView {
        title: "SETTINGS".to_owned(),
        tabs: PAGES.iter().map(|p| p.name().to_uppercase()).collect(),
        tab_shown: page,
        section: PAGES[page].name().to_uppercase(),
        rows,
        cursor: at,
        editing: s.menu.edit.is_some(),
        about: selected.map_or_else(String::new, |o| o.def.about.to_owned()),
        effect,
        effect_tone: match tone {
            Tone::Now => Ink::Now,
            Tone::Later => Ink::Later,
            Tone::Fixed => Ink::Fixed,
            _ => Ink::Dim,
        },
        note,
    });
}

#[cfg(test)]
mod swallow_tests {
    use super::*;

    /// larpcity 2cf1ff7 (#1254): what closed the menu is swallowed until let go, at most
    /// `SWALLOW_MAX`; other keys and a stick's drift do not hold the title's input.
    #[test]
    fn closing_input_is_swallowed_until_let_go_and_no_longer() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut sw = Some(Swallow::start(TOGGLE, 0, &[0x79], t0));
        assert!(post_close_step(&mut sw, TOGGLE, 0, &[0x79], ms(50)));
        // Let go: the title has its input; W held since does not bring the swallow back.
        assert!(!post_close_step(&mut sw, 0, 0, &[b'W'], ms(80)));
        assert!(sw.is_none());
        assert!(!post_close_step(&mut sw, 0, 0, &[0x79], ms(90)));
        // A key held through the close but not what closed it: not swallowed.
        let mut sw = Some(Swallow::start(BACK, 0x20, &[0x1B], t0));
        assert!(!post_close_step(&mut sw, 0, 0, &[b'W'], ms(20)));
        // A pad's B (bit 0x20 here) held: swallowed; a stuck key: no longer after SWALLOW_MAX.
        let mut sw = Some(Swallow::start(BACK, 0x20, &[], t0));
        assert!(post_close_step(&mut sw, BACK, 0x20, &[], ms(20)));
        assert!(!post_close_step(&mut sw, BACK, 0x20, &[], t0 + SWALLOW_MAX));
        assert!(sw.is_none());
    }
}
