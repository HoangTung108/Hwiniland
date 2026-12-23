//! Native-first taskbar. The legacy dock code remains for source compatibility
//! but no production entry point starts it.
//!
//! A thread-local `Host` on the UI thread owns the bars. `App` calls in
//! with `sync`/`on_event`/`on_foreground`/`on_displays_changed`/`shutdown`;
//! every taskbar window procedure calls `route`.
//!
//! Re-entrancy: Win32 calls the host makes (moving or destroying a window,
//! app-bar messages) can send messages straight back into a bar's window
//! procedure. While the host is busy those go to `DefWindowProc`, and work
//! that must not be lost (a sync, the clock tick) is queued and run once
//! the outer call returns.


pub mod appbar;
mod net;
pub mod native;
pub mod visibility;
pub mod badges;
pub mod bar;
mod buttons;
pub mod clock;
mod drag;
pub mod drop;
pub mod explorer;
pub mod flyout;
pub mod geometry;
pub mod hide;
pub mod icons;
pub mod jumplist;
pub mod layout;
pub mod lang;
pub mod lens;
pub mod numkeys;
pub mod peek;
mod peekbar;
mod quick;
pub mod pins;
mod relaunch;
pub mod tasks;
mod tip;
pub mod tray;
mod traybar;
mod tuck;
pub mod watchdog;
pub mod winwatch;
pub mod workarea;

use std::cell::{Cell, RefCell};

thread_local! {
    /// How long the dock's animations take next to the usual ones (see
    /// `BarSpeed`), for the popups it opens.
    static PACE: Cell<f32> = const { Cell::new(1.0) };
}

/// The dock's animation pace, for a popup's visual.
pub(super) fn pace() -> f32 {
    PACE.with(Cell::get)
}
use std::collections::{HashMap, VecDeque};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, MK_LBUTTON};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TRACKMOUSEEVENT_FLAGS, TrackMouseEvent, VK_LWIN};

use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, HSHELL_GETMINRECT, HWND_BROADCAST, KillTimer, PBT_POWERSETTINGCHANGE, PostMessageW, RegisterWindowMessageW, SPI_SETWORKAREA, SetTimer, WM_CLOSE, WM_SETTINGCHANGE, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER,
};

use windows::core::w;

use crate::config::{BatteryOpens, Config, TaskbarCfg, Theme};
use crate::controls::system::send_keys;
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_APPBAR, WM_APP_NET, WM_APP_NUMBER, WM_APP_PINS, WM_APP_TASKS};
use windows::Win32::UI::Shell::ABN_POSCHANGED;
use crate::layout::RectI;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::notifications::store::NotifItem;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use bar::{Bar, BarHit, BarScene, Mic, Net, Sound};
use geometry::Side;
use hide::Place;
use tasks::{ShellEvent, TaskList};
use explorer::Marker;
use watchdog::Watchdog;

/// Redraws the clock at the top of each minute (on the first bar).
/// Between the dock's strip and Windows' Search moved clear of it.
const SEARCH_GAP_DIP: f32 = 8.0;
const TIMER_CLOCK: usize = 1;
/// Drops flyouts once their closing fade is over.
const TIMER_FADE: usize = 2;
/// After Explorer came back: hides its taskbar again as it finishes starting.
const TIMER_EXPLORER: usize = 5;
/// The next frame of the icons growing or shrinking.
const TIMER_LENS: usize = 7;
/// A second look at the windows; see `look_again`.
const TIMER_LOOK: usize = 8;
/// A work area change the guard held back, tried again (issue #9).
const TIMER_SPACE: usize = 9;
/// Looks for tray icons of an ended app (peekbar has 6 and 10).
const TIMER_DEAD: usize = 11;
/// A look at the keyboard language after switching it from the dock.
const TIMER_LANG: usize = 12;
/// The network button's speed, read again each second while it shows.
const TIMER_NET: usize = 14;
/// A look at the keyboard language each second: Win+Space changes it
/// without a reliable word from Windows (#37).
const TIMER_LANG_WATCH: usize = 15;
const LANG_WATCH_MS: u32 = 1500;
const TIMER_WINDOW_BATCH: usize = 18;
const WINDOW_BATCH_MS: u32 = 60;
const NET_MS: u32 = 1000;
/// Each second, the network's speed that always shows.
const TIMER_NET_LIVE: usize = 16;
/// On the "^" flyout: looks whether an icon's menu is still open.
const TIMER_TRAY_MENU: usize = 17;
const LANG_MS: u32 = 300;
const DEAD_MS: u32 = 1000;
/// How many looks: a big app can take a few seconds to end.
const DEAD_LOOKS: u32 = 4;
const LOOK_MS: u32 = 500;
const EXPLORER_MS: u32 = 500;
const EXPLORER_LOOKS: u32 = 20;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_MOUSEHOVER: u32 = 0x02A1;

/// How the taskbar runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Replaces Windows' taskbar (hides it, reserves screen space).
    Real,
    /// Drawn over Windows' taskbar for a look; changes nothing in Windows.
    Preview,
    /// A compositor dock over the desktop. Never reserves a work area.
    Floating,
}

/// `preview` wins over `enabled`, so a look never hides Windows' bar.
/// Whether the dock will take Windows' taskbar's place.
#[cfg(test)]
pub fn takes_over(t: &TaskbarCfg) -> bool {
    mode_of(t) == Some(Mode::Real)
}

fn mode_of(t: &TaskbarCfg) -> Option<Mode> {
    if t.preview { Some(Mode::Preview) } else if t.enabled { Some(Mode::Floating) } else { None }
}

/// Whether a config change needs the bars re-created (rather than redrawn).
fn same_bars(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.monitors == b.monitors && a.shape == b.shape && a.edge == b.edge && a.height_dip() == b.height_dip() && a.gap_dip() == b.gap_dip() && a.icon_scale() == b.icon_scale()
}

/// Work queued while the host was busy.
enum Deferred {
    Sync(Box<Config>, RenderDevice, EventSender),
    Theme(Theme),
    Foreground,
    GameLock,
    Displays,
    Shutdown,
    Clock,
    /// A dock's resize animation ended (its raw HWND).
    AnimDone(isize),
    /// Windows reported a battery or power source change.
    Battery,
    /// The microphone was muted or unmuted, or is another one now.
    Mic,
    /// The volume changed (level, muted), or the speaker may be another
    /// one (`None`: read it again).
    Sound(Option<(f32, bool)>),
    /// Windows' own taskbar pins changed.
    Pins,
    /// The network connection changed.
    Net,
    /// A shell hook message (code, lParam).
    Shell(usize, isize),
    /// A window was cloaked or uncloaked.
    Window(isize),
    /// A flyout asked to close (its raw HWND).
    Close(isize),
    /// An app added, changed or removed a tray icon.
    Tray,
    /// Explorer made a taskbar (it restarted), or changed the work area.
    Explorer,
    /// Every notification Windows holds.
    Notifications(Vec<NotifItem>),
    /// Win and a digit (the app, and whether for a new window).
    Number(usize, bool),
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// True while the host runs; see the module notes.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    static GAME_LOCKED: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    /// Whether our bar is replacing Windows' (readable while busy).
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// Whether the island is paused, as `App` last said; the dock menu's
    /// "Pause notch" line reads it.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// The shell hook's message id (0 until registered; readable while busy).
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
    /// The notifications as last reported, for a dock started later.
    static NOTES: RefCell<Vec<NotifItem>> = const { RefCell::new(Vec::new()) };
    /// What Explorer broadcasts when it has made its taskbar.
    static CREATED_MSG: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

/// Win+X: Windows' quick link menu, what its own Start gives on a right-click.
const WIN_X: [u16; 2] = [VK_LWIN.0, b'X' as u16];

/// What a right-click on the dock opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightMenu {
    WinX,
    Task(usize),
    Tray(usize),
    Nothing,
    Dock,
}

fn right_menu(hit: Option<BarHit>) -> RightMenu {
    match hit {
        Some(BarHit::Start) => RightMenu::WinX,
        Some(BarHit::Task(g)) => RightMenu::Task(g),
        Some(BarHit::Tray(k)) => RightMenu::Tray(k),
        Some(BarHit::More) => RightMenu::Nothing,
        _ => RightMenu::Dock,
    }
}

/// Explorer's taskbar may have changed: it is new, or the space it holds is.
fn is_explorer_news(msg: u32, wp: WPARAM) -> bool {
    (msg != 0 && msg == CREATED_MSG.with(|m| *m))
        || (msg == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0)
        || (msg == WM_APP_APPBAR && wp.0 as u32 == ABN_POSCHANGED)
}

struct Host {
    mode: Mode,
    /// Resolved once per start, before Windows' bar is hidden.
    side: Side,
    cfg: TaskbarCfg,
    theme: Theme,
    dev: RenderDevice,
    tx: EventSender,
    text: TextCache,
    bars: Vec<Bar>,
    /// What to put back in Windows (Real mode, once Windows' bar is hidden).
    marker: Option<Marker>,
    /// Keeps Windows' taskbar hidden meanwhile.
    keeper: Option<explorer::Keeper>,
    watchdog: Option<Watchdog>,
    /// Windows' main taskbar window as last hidden: another one means
    /// Explorer restarted.
    explorer: Option<isize>,
    /// Looks left at a restarted Explorer (see `TIMER_EXPLORER`).
    explorer_looks: u32,
    /// Looks left for tray icons of an app End task ended.
    dead_looks: u32,
    work_guard: workarea::Guard,
    /// The strips our docks last kept from maximised windows.
    held: Vec<RectI>,
    /// The strips our docks last kept, so the island hears only of changes.
    kept: Vec<RectI>,
    /// The bar (raw HWND) and part under the pointer.
    hover: Option<(isize, BarHit)>,
    /// Whether the microphone is muted; `None` without one.
    mic: Option<bool>,
    /// The speaker as its button last showed it; `None` without one.
    sound: Option<Sound>,
    /// The keyboard language as last drawn; `None` with only one.
    lang: Option<lang::LangLabel>,
    /// (percent, charging) as last drawn; `None` without a battery.
    battery: Option<(u8, bool)>,
    /// Windows' quick settings had focus as the battery was pressed.
    quick_was_open: bool,
    /// Whether Windows' Search was open when its button was pressed.
    search_was_open: bool,
    /// The network as its button last showed it.
    net: Net,
    /// The network's speed, while its popup shows.
    speed: Option<net::Speed>,
    /// The speed that always shows, when it is on.
    live: Option<net::Live>,
    /// Battery and power source notifications, on the first bar.
    power: Vec<HPOWERNOTIFY>,
    /// Running windows and pins, grouped into buttons.
    tasks: TaskList,
    pending_windows: std::collections::HashSet<isize>,
    /// The window in front when last looked at.
    front: Option<isize>,
    /// The app a language picked on the dock goes to.
    lang_target: isize,
    /// The bar (raw HWND) the shell hook reports to.
    watching: Option<isize>,
    icons: icons::IconCache,
    flyout: Option<buttons::OpenFlyout>,
    /// The last flyout to close, which bar it was on, and when (ms since boot).
    last_close: Option<(flyout::FlyoutKind, usize, u64)>,
    /// When a right click went to an icon in the "^" flyout (ms since boot):
    /// its menu is coming.
    tray_menu: Option<u64>,
    /// Closed flyouts still fading out.
    fading: Vec<flyout::Flyout>,
    /// Receives apps' tray icons while ours replaces Windows' bar.
    tray: Option<tray::host::TrayHost>,
    tray_view: traybar::TrayView,
    /// The label naming what the pointer rests on.
    tip: tip::Tip,
    /// Previews of an app's windows.
    peek: Option<peek::Peek>,
    /// Where the pointer was as it came onto the button it is on (screen px).
    aim: Option<(i32, i32)>,
    /// A button crossed on the way to the previews (bar, group): it shows
    /// its own only if the pointer stays on it.
    aim_wait: Option<(usize, usize)>,
    badges: badges::Badges,
    /// The screen (monitor id) each window is on.
    screens: HashMap<isize, String>,
    /// A button held down, or dragged.
    press: Option<drag::Press>,
    last_task_click: Option<(String, u64, bool)>,
    /// A press on an icon in the "^" flyout.
    flyout_press: Option<drag::FlyoutPress>,
    /// Something dragged over the dock from elsewhere.
    over: drop::DragOver,
    /// Win+1 to 9, while ours replaces Windows' taskbar.
    number_keys: Option<numkeys::NumberKeys>,
}

/// Runs `f` on the host unless it is already running; `None` when busy.
fn enter<R>(f: impl FnOnce(&mut Option<Host>) -> R) -> Option<R> {
    if BUSY.get() {
        return None;
    }
    BUSY.set(true);
    let r = HOST.with_borrow_mut(f);
    ENABLED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.mode == Mode::Real)));
    BUSY.set(false);
    if !DRAINING.replace(true) {
        while let Some(job) = QUEUE.with_borrow_mut(|q| q.pop_front()) {
            run(job);
        }
        DRAINING.set(false);
    }
    Some(r)
}

fn run(job: Deferred) {
    if BUSY.get() {
        QUEUE.with_borrow_mut(|q| q.push_back(job));
        return;
    }
    enter(|slot| match job {
        Deferred::Sync(cfg, dev, tx) => sync_slot(slot, &cfg, &dev, &tx),
        Deferred::Theme(t) => slot.iter_mut().for_each(|h| { if h.theme != t { h.set_theme(&t); h.redraw_all(); } }),
        Deferred::Foreground => slot.iter_mut().for_each(Host::on_foreground),
        Deferred::GameLock => slot.iter_mut().for_each(|h| { h.refresh_hiding(); h.keep_space(); }),
        Deferred::Displays => slot.iter_mut().for_each(Host::on_displays_changed),
        Deferred::Shutdown => drop(slot.take()),
        Deferred::Clock => slot.iter_mut().for_each(Host::tick),
        Deferred::AnimDone(key) => slot.iter_mut().for_each(|h| h.on_anim_done(key)),
        Deferred::Battery => slot.iter_mut().for_each(Host::refresh_battery),
        Deferred::Mic => slot.iter_mut().for_each(Host::refresh_mic),
        Deferred::Sound(now) => slot.iter_mut().for_each(|h| h.refresh_sound(now)),
        Deferred::Shell(code, lp) => slot.iter_mut().for_each(|h| h.on_shell(code, lp)),
        Deferred::Window(w) => slot.iter_mut().for_each(|h| h.queue_window(w)),
        Deferred::Close(w) => slot.iter_mut().for_each(|h| h.on_close(w)),
        Deferred::Tray => slot.iter_mut().for_each(Host::on_tray_changed),
        Deferred::Explorer => slot.iter_mut().for_each(Host::check_explorer),
        Deferred::Notifications(all) => slot.iter_mut().for_each(|h| h.on_notifications(&all)),
        Deferred::Number(n, new) => slot.iter_mut().for_each(|h| { if !game_locked() { h.on_number(n, new); } }),
        Deferred::Pins => slot.iter_mut().for_each(Host::on_windows_pins),
        Deferred::Net => slot.iter_mut().for_each(Host::on_net_changed),
    });
}

pub(super) fn game_locked() -> bool { GAME_LOCKED.get() }

pub fn set_game_lock(locked: bool) {
    GAME_LOCKED.set(locked);
    native::foreground();
    visibility::foreground();
}

pub fn sync_island_theme(theme: &Theme) {
    native::theme(theme);
    if floating() { run(Deferred::Theme(theme.clone())); }
}

fn floating() -> bool {
    HOST.with(|slot| slot.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|h| h.mode == Mode::Floating)))
}

fn floating_here(x: i32, y: i32) -> bool {
    HOST.with(|slot| slot.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|h|
        h.mode == Mode::Floating && h.bars.iter().any(|b| b.dock().is_some() && b.monitor.rect.contains(x, y)))))
}

pub fn sync(cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    use crate::config::NativeTaskbarBehavior;
    let mut dock = cfg.clone();
    if dock.taskbar.enabled && !dock.taskbar.preview {
        let t = &mut dock.taskbar;
        t.shape = crate::config::BarShape::Island;
        t.width = crate::config::BarWidth::Fit;
        t.start = true; t.search = false; t.mic = false;
        t.clock = false; t.desktop = false; t.desktop_line = false;
        t.zoom = true;
        t.under = true;
        t.wheel_volume = false;
    }
    run(Deferred::Sync(Box::new(dock), dev.clone(), tx.clone()));
    let mut shell = cfg.taskbar.clone();
    shell.enabled = floating();
    native::sync(&shell, cfg.active_theme(), tx, dev);
    visibility::sync(if floating() && native::protected() { NativeTaskbarBehavior::Overlay } else { NativeTaskbarBehavior::Windows }, tx.hwnd());
    native::foreground();
}

fn sync_slot(slot: &mut Option<Host>, cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    let want = mode_of(&cfg.taskbar);
    if let Some(h) = slot.as_mut()
        && Some(h.mode) == want
        && same_bars(&h.cfg, &cfg.taskbar)
    {
        let pins_changed = h.cfg.pinned != cfg.taskbar.pinned;
        h.cfg = cfg.taskbar.clone();
        PACE.with(|p| p.set(h.cfg.speed.pace()));
        h.bars.iter_mut().for_each(|b| b.visual.set_pace(h.cfg.speed.pace()));
        if pins_changed {
            h.load_pins();
        }
        h.set_theme(cfg.active_theme());
        h.lang = shown_lang(h.cfg.language);
        if h.mode != Mode::Floating { h.refresh_tray(); }
        if h.flyout.as_ref().is_some_and(|f| f.flyout.kind == flyout::FlyoutKind::TrayOverflow && !h.bar_has_tray(f.bar)) {
            h.close_flyout();
        }
        h.arm_live_speed();
        h.redraw_all();
        h.keep_space();
        h.refresh_hiding();
        return;
    }
    // Dropping the old host takes its bars down and gives Windows' bar back.
    drop(slot.take());
    *slot = want.and_then(|mode| Host::start(mode, cfg, dev, tx));
}

/// Events the bar reacts to.
pub fn on_event(e: &AppEvent) {
    if let AppEvent::Notifications(items) = e {
        NOTES.with_borrow_mut(|n| *n = items.clone());
        if floating() { run(Deferred::Notifications(items.clone())); }
    }
}

pub fn on_foreground() { if floating() { run(Deferred::Foreground); } native::foreground(); visibility::foreground(); }

pub fn on_displays_changed() { if floating() { run(Deferred::Displays); } native::shell_changed(); visibility::shell_changed(); }

pub fn shutdown() { run(Deferred::Shutdown); native::shutdown(); visibility::shutdown(); }

/// We never replace Windows' taskbar.
pub fn enabled() -> bool { floating() }

pub fn set_paused(paused: bool) {
    PAUSED.with(|p| p.set(paused));
    native::pause(paused);
    if floating() { run(Deferred::GameLock); }
}

/// Whether the island is paused, as `App` last said.
pub(super) fn paused() -> bool {
    PAUSED.with(|p| p.get())
}

/// Window procedure hook for every taskbar window.
pub fn route(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if BUSY.get() {
        if msg == WM_TIMER && wp.0 == TIMER_CLOCK {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Clock));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_ANIM_DONE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::AnimDone(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_POWERBROADCAST && wp.0 as u32 == PBT_POWERSETTINGCHANGE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Battery));
            return Some(LRESULT(0));
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shell(wp.0, lp.0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_TASKS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Window(wp.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NET {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Net));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_PINS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Pins));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NUMBER {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Number(wp.0, lp.0 != 0)));
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Explorer));
            return Some(LRESULT(0));
        }
        if msg == WM_CLOSE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Close(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        return None;
    }
    enter(|slot| slot.as_mut().and_then(|h| h.on_message(hwnd, msg, wp, lp))).flatten()
}

/// Client point from a mouse message's lParam (signed 16-bit halves).
fn point(lp: LPARAM) -> (i32, i32) {
    (i32::from(lp.0 as u16 as i16), i32::from((lp.0 >> 16) as u16 as i16))
}

impl Host {
    /// Builds the bars; in Real mode hides Windows' bar first. `None` (with
    /// Windows' bar given back) when no bar could be made.
    fn start(mode: Mode, cfg: &Config, dev: &RenderDevice, tx: &EventSender) -> Option<Host> {
        PACE.with(|p| p.set(cfg.taskbar.speed.pace()));
        let mut h = Host {
            mode,
            side: geometry::resolve_side(cfg.taskbar.edge, explorer::windows_side()),
            cfg: cfg.taskbar.clone(),
            theme: cfg.active_theme().clone(),
            dev: dev.clone(),
            tx: tx.clone(),
            text: TextCache::default(),
            bars: Vec::new(),
            marker: None,
            keeper: None,
            watchdog: None,
            explorer: None,
            explorer_looks: 0,
            dead_looks: 0,
            work_guard: workarea::Guard::default(),
            held: Vec::new(),
            kept: Vec::new(),
            hover: None,
            mic: mic_muted(),
            sound: speaker(),
            lang: shown_lang(cfg.taskbar.language),
            battery: crate::controls::system::battery(),
            quick_was_open: false,
            search_was_open: false,
            net: net::link(),
            speed: None,
            live: None,
            power: Vec::new(),
            tasks: TaskList::new(),
            pending_windows: Default::default(),
            front: None,
            lang_target: 0,
            watching: None,
            icons: icons::IconCache::default(),
            flyout: None,
            last_close: None,
            tray_menu: None,
            fading: Vec::new(),
            tray: None,
            tray_view: traybar::TrayView::default(),
            tip: tip::Tip::default(),
            peek: None,
            aim: None,
            aim_wait: None,
            badges: badges::Badges::default(),
            screens: HashMap::new(),
            press: None,
            last_task_click: None,
            flyout_press: None,
            over: drop::DragOver::default(),
            number_keys: None,
        };
        h.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
        h.add_bars(geometry::wanted_monitors(&monitors::enumerate(), h.cfg.monitors));
        if h.bars.is_empty() {
            log::debug("taskbar: no bar could be created; leaving Windows' taskbar as it was");
            return None;
        }
        if mode == Mode::Real {
            // Never hide Explorer until a dock and its recovery process exist.
            h.watchdog = Some(watchdog::spawn().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok()?);
            h.marker = Some(explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok()?);
            h.keeper = explorer::Keeper::start();
        }
        h.keep_space();
        h.load_pins();
        h.watch_tasks();
        for w in winwatch::enum_tasks() {
            h.tasks.upsert(w);
        }
        h.tasks.set_active(winwatch::foreground());
        log::debug(&format!("taskbar: watching windows, {} buttons", h.tasks.groups().len()));
        // Keep a tray host in every dock mode. Floating mode leaves Explorer's
        // bar visible, but still needs to receive the apps' notifications so
        // the Dynamic Island can show and activate their icons.
        h.start_tray();
        NOTES.with_borrow(|n| h.badges.update(n));
        h.redraw_all();
        h.refresh_hiding();
        h.arm_clock();
        h.arm_live_speed();
        h.watch_power();
        Some(h)
    }

    /// Starts receiving tray icons, then asks running apps to add theirs
    /// again (as when Explorer restarts).
    fn start_tray(&mut self) {
        match tray::host::TrayHost::start(self.tx.clone()) {
            Ok(t) => {
                self.tray = Some(t);
                self.place_tray();
                unsafe {
                    let _ = PostMessageW(Some(HWND_BROADCAST), CREATED_MSG.with(|m| *m), WPARAM(0), LPARAM(0));
                }
                if let Some(t) = &self.tray {
                    t.adopt_missing_now();
                    t.adopt_missing_later();
                }
            }
            Err(e) => log::debug(&format!("taskbar: no tray icons: {e}")),
        }
    }

    /// Our tray window stands where the primary monitor's bar is.
    fn place_tray(&self) {
        let primary = self.bars.iter().find(|b| b.monitor.primary).or(self.bars.first());
        if let (Some(t), Some(b)) = (&self.tray, primary) {
            t.set_frame(b.rect);
        }
    }

    fn on_tray_changed(&mut self) {
        let was = self.mic_button();
        self.refresh_tray();
        self.refresh_overflow();
        if self.mic_button() != was {
            // On every screen's dock.
            return self.redraw_all();
        }
        self.redraw_tray_bars();
    }

    fn add_bars(&mut self, mons: Vec<MonitorInfo>) {
        for m in mons {
            match Bar::new(&self.dev, &m, &self.cfg, self.side) {
                Ok(mut b) => {
                    if let Err(e) = b.visual.set_theme(&self.theme) {
                        log::debug(&format!("taskbar theme failed: {e}"));
                    }
                    self.bars.push(b);
                }
                Err(e) => log::debug(&format!("taskbar bar for {} failed: {e}", m.id)),
            }
        }
    }

    /// Maximised windows get the space Windows' hidden taskbar held, except
    /// the strip of a dock that stays. One that hides leaves them all of it.
    fn keep_space(&mut self) {
        if self.mode != Mode::Real {
            return;
        }
        let stays = self.cfg.keeps_room() && !game_locked();
        // Windows keeps a staying dock's strip itself; only if it refuses
        // do we set the work area for that dock (issue #11's flicker).
        for b in &mut self.bars {
            b.appbar = appbar::apply(b.hwnd, b.side, b.appbar, stays.then_some(b.area));
        }
        let ours: Vec<RectI> = self.bars.iter().filter_map(|b| b.appbar).collect();
        let here: Vec<RectI> = self.bars.iter().filter(|b| stays && b.appbar.is_none()).map(|b| b.area).collect();
        let mut gone = explorer::hidden_tray_rects();
        gone.append(&mut self.held);
        let now = buttons::now_ms();
        let held_back = workarea::keep(&gone, &here, &ours, &mut self.work_guard, now);
        let kept: Vec<RectI> = ours.iter().chain(&here).copied().collect();
        self.held = here;
        // The island sits below a dock along the top, so it looks again.
        if kept != self.kept {
            self.kept = kept;
            self.tx.send(AppEvent::WorkArea);
        }
        if held_back && let Some(b) = self.bars.first() {
            let wait = self.work_guard.opens_in(now).max(1).min(u32::MAX as u64) as u32;
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_SPACE, wait, None);
            }
        }
    }

    /// Hides Explorer's taskbar again when it restarted (it then made a new
    /// one), and keeps the space it held free.
    fn check_explorer(&mut self) {
        let now = explorer::explorer_main_tray().map(|t| t.0 as isize);
        if now.is_some() && now != self.explorer {
            log::debug("taskbar: Explorer restarted");
            self.explorer = now;
            self.explorer_looks = EXPLORER_LOOKS;
            // The app bars it kept went with the old one.
            for b in &mut self.bars {
                if b.appbar.take().is_some() {
                    appbar::remove(b.hwnd);
                }
            }
            // The marker on disk still says what to put back.
            if self.mode == Mode::Real {
                let hidden = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
                self.keeper = hidden.and_then(|_| explorer::Keeper::start());
            }
            if let Some(t) = &self.tray {
                t.ensure_first();
                t.adopt_missing_later();
            }
            if let Some(b) = self.bars.first() {
                unsafe {
                    SetTimer(Some(b.hwnd), TIMER_EXPLORER, EXPLORER_MS, None);
                }
            }
        }
        self.keep_space();
    }

    /// Looks for the tray icons of an app End task ended, a few times.
    fn sweep_tray_soon(&mut self, hwnd: HWND) {
        self.dead_looks = DEAD_LOOKS;
        unsafe {
            SetTimer(Some(hwnd), TIMER_DEAD, DEAD_MS, None);
        }
    }

    fn on_dead_timer(&mut self, hwnd: HWND) {
        self.dead_looks = self.dead_looks.saturating_sub(1);
        if self.dead_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DEAD);
            }
        }
        self.sweep_tray();
    }

    /// A restarted Explorer shows its taskbar at some point while starting.
    fn on_explorer_timer(&mut self, hwnd: HWND) {
        self.explorer_looks = self.explorer_looks.saturating_sub(1);
        if self.explorer_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
            }
        }
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.keep_space();
    }

    fn set_theme(&mut self, t: &Theme) {
        self.theme = t.clone();
        for b in &mut self.bars {
            if let Err(e) = b.visual.set_theme(t) {
                log::debug(&format!("taskbar theme failed: {e}"));
            }
        }
    }

    fn scene(&mut self, i: usize) -> BarScene {
        let hwnd = self.bars[i].hwnd;
        let tasks = self.task_cells(i);
        let (tray, chevron) = if self.mode == Mode::Floating { (Vec::new(), None) } else { self.tray_scene(i) };
        BarScene {
            clock: self.cfg.clock.then(|| if self.side.is_vertical() { clock::clock_text_short() } else { clock::clock_text() }),
            accent: self.theme.accent,
            hover: self.hover.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p),
            search: self.cfg.search,
            mic: self.mic_button(),
            lang: if self.mode == Mode::Floating { None } else { self.lang.clone() },
            start_logo: self.cfg.start_logo,
            start: self.cfg.start,
            battery: None,
            net: None,
            net_rates: None,
            sound: None,
            quick: false,
            tasks,
            tray,
            chevron,
            desktop: self.cfg.desktop,
            desktop_line: self.cfg.desktop_line,
        }
    }

    /// Draws dock `i`; one that is tucked away is drawn when it comes out.
    pub(super) fn redraw(&mut self, i: usize) {
        if self.bars[i].hiding.place() != Place::Out {
            return;
        }
        let scene = self.scene(i);
        self.bars[i].draw(&self.dev, &self.text, &self.theme, scene);
        if self.main_bar() == Some(i) {
            self.publish_tray_rects_for(Some(i));
        }
    }

    fn redraw_all(&mut self) {
        for i in 0..self.bars.len() {
            self.redraw(i);
        }
    }

    /// One-shot timer for the next minute; re-armed on every tick.
    fn arm_clock(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_CLOCK, clock::delay_now(), None);
                SetTimer(Some(b.hwnd), TIMER_LANG_WATCH, LANG_WATCH_MS, None);
            }
        }
    }

    /// Battery and power source changes, reported to the first bar.
    fn watch_power(&mut self) {
        self.unwatch_power();
        let Some(b) = self.bars.first() else { return };
        for guid in [&GUID_BATTERY_PERCENTAGE_REMAINING, &GUID_ACDC_POWER_SOURCE] {
            match unsafe { RegisterPowerSettingNotification(HANDLE(b.hwnd.0), guid, DEVICE_NOTIFY_WINDOW_HANDLE) } {
                Ok(h) => self.power.push(h),
                Err(e) => log::debug(&format!("taskbar battery watch failed: {e}")),
            }
        }
    }

    fn unwatch_power(&mut self) {
        for h in self.power.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }

    /// The microphone's button, when this PC has one and it is on.
    fn mic_button(&self) -> Option<Mic> {
        let muted = self.mic.filter(|_| self.cfg.mic)?;
        Some(Mic { muted, in_use: self.tray_view.mic_use.is_some() })
    }

    fn refresh_mic(&mut self) {
        let now = mic_muted();
        if now != self.mic {
            self.mic = now;
            self.refresh_tray();
            self.redraw_all();
        }
    }

    /// Redraws only when the speaker's glyph would change.
    fn refresh_sound(&mut self, now: Option<(f32, bool)>) {
        self.update_sound_tip(now);
        let now = match now {
            Some((level, muted)) => Some(Sound::of(level, muted)),
            None => speaker(),
        };
        if now != self.sound {
            self.sound = now;
            if self.cfg.sound { self.redraw_all(); }
        }
    }

    /// Redraws only when the battery changed (its cell can come or go).
    fn refresh_battery(&mut self) {
        let now = crate::controls::system::battery();
        if now != self.battery {
            self.battery = now;
            self.redraw_all();
        }
    }

    /// The keyboard language may have changed: draw it again if so.
    fn refresh_lang(&mut self) {
        let now = shown_lang(self.cfg.language);
        if now != self.lang {
            self.lang = now;
            self.redraw_all();
        }
    }

    fn tick(&mut self) {
        // Explorer may have taken its strip back without a word.
        self.keep_space();
        self.battery = crate::controls::system::battery();
        self.lang = shown_lang(self.cfg.language);
        // Signal bars change without a word from Windows.
        self.net = net::link();
        self.redraw_all();
        self.arm_clock();
    }

    fn on_foreground(&mut self) {
        if game_locked() && self.mode != Mode::Floating {
            self.refresh_hiding();
            return;
        }
        // Explorer can show its bar again (e.g. around the Start menu).
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.check_explorer();
        self.refresh_hiding();
        if self.mode != Mode::Floating { self.keep_shell_panel_clear(); }
        // Also called as the front window moves: the rest is only for a new one.
        let front = winwatch::foreground();
        if front != self.front {
            self.front = front;
            self.bars.iter().for_each(Bar::raise_strip);
            self.recheck_tray_settings();
            // Each app can keep its own language.
            self.refresh_lang();
        }
    }

    /// Windows' Start and Search, placed for Windows' hidden taskbar, would cover the
    /// dock on its screen: it goes just clear of it.
    fn keep_shell_panel_clear(&self) {
        winwatch::move_shell_panel(|panel| {
            let bar = self.bars.iter().find(|b| {
                let m = b.monitor.rect;
                panel.left < m.right && m.left < panel.right && panel.top < m.bottom && m.top < panel.bottom
            })?;
            let gap = (SEARCH_GAP_DIP * bar.monitor.scale).round() as i32;
            geometry::clear_of_on_screen(panel, bar.area, bar.monitor.rect, bar.side, gap)
        });
    }

    fn on_displays_changed(&mut self) {
        self.flush_windows();
        let all = monitors::enumerate();
        let wanted = geometry::wanted_monitors(&all, self.cfg.monitors);
        let ids: Vec<String> = self.bars.iter().map(|b| b.monitor.id.clone()).collect();
        let (create, remove) = geometry::reconcile(&ids, &wanted);
        self.bars.retain(|b| !remove.contains(&b.monitor.id));
        for b in &mut self.bars {
            if let Some(m) = wanted.iter().find(|m| m.id == b.monitor.id) {
                b.monitor = m.clone();
            }
            if let Err(e) = b.place(&self.dev) {
                log::debug(&format!("taskbar place failed: {e}"));
            }
        }
        self.add_bars(create);
        self.keep_space();
        self.hover = None;
        // New scales need new icons, and a flyout may hang from a gone bar.
        self.icons.clear();
        self.flyout = None;
        self.peek = None;
        self.fading.clear();
        self.redraw_all();
        self.refresh_hiding();
        self.arm_clock();
        // The first bar may be a new one.
        self.arm_live_speed();
        self.watch_power();
        self.watch_tasks();
        self.place_tray();
    }

    /// Windows' own pins changed: picks up new ones, drops unpinned ones.
    fn on_windows_pins(&mut self) {
        log::debug("taskbar: Windows' pins changed");
        self.load_pins();
        self.redraw_all();
    }

    /// Feeds the pins to the task list. The first time, they're imported
    /// from Windows' own taskbar; after that, apps pinned there since (from
    /// Start, say) join the dock's list (#30), and apps unpinned there leave
    /// it (#38). Both are saved to the config.
    fn load_pins(&mut self) {
        use crate::settings::edit::{save_key, toml_array};
        let windows = pins::import_windows_pins();
        if self.mode == Mode::Floating && self.cfg.pinned.is_none() {
            self.tasks.set_pins(windows.iter().map(|e| pins::keys_for(e)).collect());
            self.cfg.pinned = Some(windows);
            return;
        }
        let entries = match &self.cfg.pinned {
            None => windows.clone(),
            Some(list) => {
                let seen = self.cfg.windows_pins.as_deref().unwrap_or(list);
                // Only against what Windows really had, and not on an empty
                // read: that may be a failed one.
                let kept = match &self.cfg.windows_pins {
                    Some(before) if !windows.is_empty() => pins::drop_unpinned(list, &windows, before, pins::same_app),
                    _ => list.clone(),
                };
                pins::merge_new_pins(&kept, &windows, seen, pins::same_app)
            }
        };
        log::debug(&format!(
            "taskbar: pins {} -> {}, Windows has {}, seen {}",
            self.cfg.pinned.as_ref().map_or(0, Vec::len),
            entries.len(),
            windows.len(),
            self.cfg.windows_pins.as_ref().map_or(0, Vec::len)
        ));
        if self.cfg.pinned.as_ref() != Some(&entries) {
            if let Err(e) = save_key("taskbar", "pinned", &toml_array(&entries)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.pinned = Some(entries.clone());
        }
        // An empty read may be a failed one; keeping the old list then means
        // pins taken off the dock can't come back.
        if !windows.is_empty() && self.cfg.windows_pins.as_ref() != Some(&windows) {
            if let Err(e) = save_key("taskbar", "windows_pins", &toml_array(&windows)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.windows_pins = Some(windows);
        }
        self.tasks.set_pins(entries.iter().map(|e| pins::keys_for(e)).collect());
    }

    /// Window events go to the first bar; moves them when it changes.
    fn watch_tasks(&mut self) {
        let first = self.bars.first().map(|b| b.hwnd.0 as isize);
        if first == self.watching {
            return;
        }
        if let Some(old) = self.watching.take() {
            winwatch::stop(HWND(old as *mut _));
            SHELL_MSG.set(0);
            pins::watch_windows_pins(0);
            net::watch(0);
        }
        if let Some(f) = first {
            SHELL_MSG.set(winwatch::start(HWND(f as *mut _)));
            pins::watch_windows_pins(f);
            if self.mode != Mode::Floating { net::watch(f); }
            self.watching = first;
        }
        self.watch_numbers();
    }

    /// Win+1 to 9 are reported to the first bar too.
    fn watch_numbers(&mut self) {
        let Some(b) = self.bars.first().filter(|_| self.mode == Mode::Real) else { return };
        match &self.number_keys {
            Some(k) => k.report_to(b.hwnd),
            None => self.number_keys = numkeys::NumberKeys::start(b.hwnd).map_err(|e| log::debug(&format!("taskbar: {e}"))).ok(),
        }
    }

    fn on_notifications(&mut self, all: &[NotifItem]) {
        self.badges.update(all);
        self.saw_active();
        self.redraw_all();
    }

    /// The pointer is at `at` (px along dock `i`), or has left it: the icons
    /// grow or shrink.
    fn move_lens(&mut self, i: usize, at: Option<i32>) {
        let b = &mut self.bars[i];
        if b.hiding.place() != Place::Out {
            return;
        }
        let next = match at {
            Some(px) if self.cfg.zoom => {
                b.lens.follow(px as f32 / b.monitor.scale)
            },
            _ => lens::Lens { on: false, ..b.lens },
        };
        if next == b.lens {
            return;
        }
        let turned = next.on != b.lens.on;
        b.lens = next;
        // Repaint immediately on the first move after idle; coalesce subsequent
        // moves while the animation timer is active. Never interpolate position.
        b.lens_dirty = true;
        if b.lens_frame.is_none() {
            b.draw_lens(&self.dev, &self.text, &self.theme);
            b.lens_dirty = false;
            b.lens_frame = Some(std::time::Instant::now());
            if unsafe { SetTimer(Some(b.hwnd), TIMER_LENS, lens::FRAME_MS, None) } == 0 { b.lens_frame = None; }
        }
        if turned && next.on { track_leave(b.hwnd, TME_LEAVE); }
    }

    pub(super) fn pulse_launch(&mut self, i: usize, g: usize) {
        let b = &mut self.bars[i];
        b.launch_pulse = Some((g, std::time::Instant::now()));
        b.lens_dirty = true;
        if b.lens_frame.is_none() {
            b.lens_frame = Some(std::time::Instant::now());
            if unsafe { SetTimer(Some(b.hwnd), TIMER_LENS, lens::FRAME_MS, None) } == 0 { b.lens_frame = None; }
        }
    }

    fn on_lens_timer(&mut self, i: usize) {
        let b = &mut self.bars[i];
        let now = std::time::Instant::now();
        let dt = b.lens_frame.replace(now).map_or(lens::FRAME_MS as f32, |t| now.duration_since(t).as_secs_f32() * 1000.0);
        if b.hiding.place() == Place::Out {
            let next = b.lens.step_elapsed(self.cfg.speed.pace(), dt);
            if let Some(l) = next { b.lens = l; }
            let pulsing = b.launch_pulse.is_some();
            if b.launch_pulse.is_some_and(|(_, t)| t.elapsed().as_millis() >= 160) { b.launch_pulse = None; }
            if next.is_some() || b.lens_dirty || pulsing {
                b.lens_dirty = false;
                b.draw_lens(&self.dev, &self.text, &self.theme);
            }
            if next.is_some() || b.launch_pulse.is_some() { return; }
        }
        b.lens_frame = None;
        b.lens_dirty = false;
        unsafe { let _ = KillTimer(Some(b.hwnd), TIMER_LENS); }
    }

    /// Runs `f` on the task list and redraws when a button changed (a title
    /// alone changes nothing on the dock).
    fn update_tasks(&mut self, f: impl FnOnce(&mut TaskList) -> bool) {
        let (groups, active) = (self.tasks.groups().to_vec(), self.tasks.active());
        if f(&mut self.tasks) && (self.tasks.groups() != groups.as_slice() || self.tasks.active() != active) {
            log::debug(&format!("taskbar: {} buttons", self.tasks.groups().len()));
            self.redraw_all();
            self.refresh_flyout();
            self.refresh_peek();
            self.refresh_hiding();
        }
    }

    fn on_shell(&mut self, code: usize, lp: isize) {
        match tasks::shell_event(code, lp) {
            Some(ShellEvent::Created(w)) => {
                self.on_window(w);
                self.look_again();
            }
            Some(ShellEvent::Redraw(w)) => self.queue_window(w),
            Some(ShellEvent::Destroyed(w)) => self.update_tasks(|t| t.remove(w)),
            // Our own dock, menus and flyouts coming forward change nothing.
            Some(ShellEvent::Activated(Some(h))) if self.is_ours(h) => {}
            Some(ShellEvent::Activated(w)) => {
                // A window can gain focus before Windows reported it created.
                if let Some(h) = w
                    && self.tasks.window(h).is_none()
                {
                    self.on_window(h);
                }
                self.update_tasks(|t| t.set_active(w));
                if self.saw_active() { self.redraw_all(); }
                self.look_again();
            }
            Some(ShellEvent::Flash(w)) => self.update_tasks(|t| t.flash(w)),
            Some(ShellEvent::Language) => {
                // The front app may take its new language a moment later.
                self.refresh_lang();
                if let Some(b) = self.bars.first() {
                    unsafe {
                        SetTimer(Some(b.hwnd), TIMER_LANG, LANG_MS, None);
                    }
                }
            }
            None => {}
        }
    }

    /// An app can emit dozens of redraw/cloak messages for the same HWND.
    /// Read once per burst, then redraw all changed groups only once.
    fn queue_window(&mut self, w: isize) {
        let first = self.pending_windows.is_empty();
        self.pending_windows.insert(w);
        if self.pending_windows.len() >= 256 {
            self.flush_windows();
        } else if first {
            if let Some(b) = self.bars.first() {
                if unsafe { SetTimer(Some(b.hwnd), TIMER_WINDOW_BATCH, WINDOW_BATCH_MS, None) } == 0 {
                    self.flush_windows();
                }
            }
        }
    }

    fn flush_windows(&mut self) {
        if let Some(b) = self.bars.first() {
            unsafe { let _ = KillTimer(Some(b.hwnd), TIMER_WINDOW_BATCH); }
        }
        let pending = std::mem::take(&mut self.pending_windows);
        if pending.is_empty() { return; }
        self.update_tasks(|t| {
            let mut changed = false;
            for w in pending {
                changed |= match winwatch::task(HWND(w as *mut _)) {
                    Some(tw) => t.upsert(tw),
                    None => t.remove(w),
                };
            }
            changed
        });
    }

    /// Re-reads one window: it gains, keeps or loses its button.
    fn on_window(&mut self, w: isize) {
        let task = winwatch::task(HWND(w as *mut _));
        self.update_tasks(|t| match task {
            Some(tw) => t.upsert(tw),
            None => t.remove(w),
        });
    }

    /// Some apps (Discord, when opened from the tray) show a window first and
    /// ask for its button a moment later, which nobody is told about.
    fn look_again(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LOOK, LOOK_MS, None);
            }
        }
    }

    fn on_look_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LOOK);
        }
        let (come, gone) = self.tasks.differences(&winwatch::task_handles());
        for w in come.into_iter().chain(gone) {
            self.on_window(w);
        }
    }

    /// The window follows a dock that finished shrinking.
    fn on_anim_done(&mut self, key: isize) {
        let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == key) else { return };
        match self.bars[i].finish_shrink() {
            Ok(true) => self.redraw(i),
            Ok(false) => {}
            Err(e) => log::debug(&format!("taskbar resize failed: {e}")),
        }
    }

    fn bar_index(&self, hwnd: HWND) -> Option<usize> {
        self.bars.iter().position(|b| b.hwnd == hwnd)
    }

    /// A flyout asked to close (while the host was busy).
    fn on_close(&mut self, w: isize) {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == w) {
            self.on_flyout_left();
        }
    }

    fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd == hwnd) {
            return self.on_flyout(msg, wp, lp);
        }
        if self.peek.as_ref().is_some_and(|p| p.hwnd == hwnd) {
            return self.on_peek(msg, lp);
        }
        let i = self.bar_index(hwnd)?;
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return Some(self.min_rect(lp.0));
            }
            self.on_shell(wp.0, lp.0);
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            self.check_explorer();
            return Some(LRESULT(0));
        }
        // A click leaves the previews to what it opens.
        if matches!(msg, WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP) {
            self.close_peek();
        }
        match msg {
            WM_TIMER if wp.0 == peekbar::TIMER_PEEK => self.on_peek_timer(i),
            WM_TIMER if wp.0 == peekbar::TIMER_AIM => self.on_aim_timer(i),
            WM_TIMER if wp.0 == TIMER_LENS => self.on_lens_timer(i),
            WM_APP_NUMBER => { if !game_locked() { self.on_number(wp.0, lp.0 != 0); } },
            WM_APP_PINS => self.on_windows_pins(),
            WM_APP_NET => self.on_net_changed(),
            WM_TIMER if wp.0 == TIMER_NET => self.on_speed_timer(),
            WM_TIMER if wp.0 == TIMER_NET_LIVE => self.on_live_timer(),
            // The end of a drag isn't a click.
            WM_LBUTTONUP if self.end_press() => {}
            WM_CAPTURECHANGED => {
                self.end_press();
            }
            WM_TIMER if wp.0 == TIMER_LOOK => self.on_look_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_WINDOW_BATCH => self.flush_windows(),
            WM_TIMER if wp.0 == TIMER_EXPLORER => self.on_explorer_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_DEAD => self.on_dead_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_LANG_WATCH => {
                if !game_locked() { self.refresh_lang(); self.refresh_hiding(); }
            },
            WM_TIMER if wp.0 == TIMER_LANG => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_LANG);
                }
                self.refresh_lang();
            }
            WM_TIMER if wp.0 == TIMER_SPACE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SPACE);
                }
                self.keep_space();
            }
            WM_TIMER if wp.0 == tuck::TIMER_EDGE => self.on_edge_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_AWAY => self.on_away_timer(i),
            WM_MOUSEMOVE if self.bars[i].hiding.place() != Place::Out => self.on_edge_touch(i),
            // Clicks on the edge aren't clicks on the tucked dock's buttons.
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MBUTTONUP | WM_RBUTTONUP if self.bars[i].hiding.place() != Place::Out => {}
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                self.quick_was_open = matches!(self.bars[i].hit(x, y), Some(BarHit::Battery | BarHit::Quick | BarHit::Sound)) && quick::is_open();
                self.search_was_open = self.bars[i].hit(x, y) == Some(BarHit::Search) && winwatch::search_is_open();
                self.on_press(i, x, y);
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                // Whatever the pointer is over, its leaving is heard (a part
                // also asks for the hover; this leaves that be).
                track_leave(self.bars[i].hwnd, TME_LEAVE);
                self.move_lens(i, Some(if self.side.is_vertical() { y } else { x }));
                if wp.0 & MK_LBUTTON.0 as usize == 0 {
                    self.press = None;
                } else if self.on_drag(i, x, y) {
                    return Some(LRESULT(0));
                }
                self.set_hover(i, self.bars[i].hit(x, y));
            }
            WM_MOUSELEAVE => self.on_bar_left(i),
            WM_MOUSEHOVER => self.on_bar_hover(i),
            WM_LBUTTONDBLCLK => {
                let (x, y) = point(lp);
                if let Some(BarHit::Tray(k)) = self.bars[i].hit(x, y) {
                    self.click_tray(i, k, msg);
                }
            }
            WM_LBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Tray(k)) => self.click_tray(i, k, msg),
                    Some(BarHit::Chevron) => self.toggle_overflow(i),
                    Some(h @ BarHit::Task(g)) => {
                        let anchor = self.bars[i].part_on_screen(h);
                        self.click_task(i, g, anchor);
                    }
                    Some(BarHit::More) => self.more_menu(i),
                    Some(BarHit::Lang) => self.lang_menu(i),
                    Some(BarHit::Net) => self.toggle_speed(i),
                    Some(BarHit::Search) if self.search_was_open => winwatch::close_search(),
                    Some(h) => click(h, &self.tx, self.cfg.battery, self.quick_was_open),
                    None => {}
                }
            }
            WM_MBUTTONUP => {
                let (x, y) = point(lp);
                if let Some(BarHit::Task(g)) = self.bars[i].hit(x, y)
                    && let Some(group) = self.bar_groups(i).get(g).cloned()
                {
                    self.launch_group(&group);
                }
            }
            WM_MOUSEWHEEL => {},
            WM_RBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match right_menu(self.bars[i].hit(x, y)) {
                    RightMenu::WinX => send_keys(&WIN_X),
                    RightMenu::Task(g) => self.task_menu(i, g),
                    RightMenu::Tray(k) => self.click_tray(i, k, msg),
                    RightMenu::Nothing => {}
                    RightMenu::Dock => self.dock_menu(i, x, y),
                }
            }
            WM_TIMER if wp.0 == TIMER_CLOCK => self.tick(),
            WM_TIMER if wp.0 == TIMER_FADE => self.drop_faded(),
            WM_APP_ANIM_DONE => self.on_anim_done(hwnd.0 as isize),
            WM_APP_TASKS => self.queue_window(wp.0 as isize),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => self.refresh_battery(),

            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn set_hover(&mut self, i: usize, part: Option<BarHit>) {
        let key = self.bars[i].hwnd.0 as isize;
        let new = part.map(|p| (key, p));
        if new == self.hover {
            return;
        }
        if let Some((old, _)) = self.hover {
            if old != key {
                if let Some(bar) = self.bars.iter_mut().find(|b| b.hwnd.0 as isize == old) {
                    bar.show_hover(None, &self.theme);
                }
            }
        }
        self.hover = new;
        self.tip.hide();
        if new.is_some() {
            // Hover tracking ends with each hover: armed again per part.
            track_leave(self.bars[i].hwnd, TME_HOVER | TME_LEAVE);
        }
        self.bars[i].show_hover(part, &self.theme);
        self.peek_follows(i, part);
    }
}

/// Asks Windows for `WM_MOUSELEAVE` (and `WM_MOUSEHOVER` with `TME_HOVER`)
/// on dock window `hwnd`.
fn track_leave(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

/// The speaker's level and mute; `None` without one.
fn speaker() -> Option<Sound> {
    let (level, muted) = crate::controls::audio::Audio::new().ok()?.volume()?;
    Some(Sound::of(level, muted))
}

fn mic_muted() -> Option<bool> {
    crate::controls::audio::Audio::new().ok()?.mic_muted()
}

/// The keyboard language to show: `None` when off or with only one.
fn shown_lang(on: bool) -> Option<lang::LangLabel> {
    lang::worth_showing(on, lang::layouts()).then(lang::current).flatten()
}

fn click(h: BarHit, tx: &EventSender, battery: BatteryOpens, quick_was_open: bool) {
    let win = VK_LWIN.0;
    match h {
        BarHit::Start => send_keys(&[win]),
        BarHit::Search => winwatch::open_search(),
        BarHit::Clock => send_keys(&[win, u16::from(b'N')]),
        BarHit::Desktop => send_keys(&[win, u16::from(b'D')]),
        BarHit::Mic => crate::controls::system::open(tray::MIC_SETTINGS),
        BarHit::Sound => tx.send(AppEvent::OpenControls),
        BarHit::Battery | BarHit::Quick => match battery {
            BatteryOpens::Island => tx.send(AppEvent::OpenControls),
            BatteryOpens::Windows => quick::toggle(quick_was_open),
        },
        BarHit::Task(_) | BarHit::More | BarHit::Tray(_) | BarHit::Chevron | BarHit::Lang | BarHit::Net => {}
    }
}

impl Drop for Host {
    /// Takes the bars down; in Real mode gives Windows' bar back, then
    /// ends the watchdog.
    fn drop(&mut self) {
        self.number_keys = None;
        // Apps' icons go back to Windows' bar alone before it returns.
        self.tray = None;
        self.tip.hide();
        self.peek = None;
        self.flyout = None;
        self.fading.clear();
        self.unwatch_power();
        if let Some(w) = self.watching.take() {
            winwatch::stop(HWND(w as *mut _));
            SHELL_MSG.set(0);
        }
        self.bars.clear();
        self.keeper = None;
        self.tx.send(AppEvent::WorkArea);
        if self.mode == Mode::Real
            && let Some(m) = self.marker.take().or_else(explorer::read_marker)
        {
            explorer::restore(&m, &self.held);
        }
        self.watchdog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview dock goes from edge to edge in every shape (#108). A crash
    /// ends the test run. Run: cargo test live_the_dock_changes_edges -- --ignored
    #[test]
    #[ignore = "shows docks on screen for a while"]
    fn live_the_dock_changes_edges() {
        use crate::config::BarEdge::{Bottom, Left, Right, Top};
        use crate::config::BarShape;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        let pump = |ms| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let mut m = MSG::default();
            while std::time::Instant::now() < until {
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let (tx, _rx) = EventSender::new(HWND::default());
        let mut cfg = Config::default();
        cfg.taskbar.preview = true;
        for shape in [BarShape::Notch, BarShape::Island] {
            for hide in [false, true] {
                for (n, edge) in [Top, Bottom, Left, Top, Right, Top, Bottom].into_iter().enumerate() {
                    cfg.taskbar = TaskbarCfg { shape, edge, autohide: hide, ..cfg.taskbar.clone() };
                    sync(&cfg, &dev, &tx);
                    // Also changed again before it has settled.
                    pump(if n % 2 == 0 { 40 } else { 500 });
                    assert!(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| !h.bars.is_empty())), "{shape:?} {edge:?}");
                }
            }
        }
        shutdown();
    }

    #[test]
    fn the_dock_timers_never_share_an_id() {
        let ids = [TIMER_CLOCK, TIMER_FADE, TIMER_EXPLORER, TIMER_LENS, TIMER_LOOK, TIMER_SPACE, TIMER_DEAD, TIMER_LANG, TIMER_NET, TIMER_LANG_WATCH, TIMER_NET_LIVE, TIMER_TRAY_MENU, TIMER_WINDOW_BATCH];
        let mut seen = std::collections::HashSet::new();
        assert!(ids.iter().all(|i| seen.insert(*i)), "{ids:?}");
        // Win+Space changes it without a reliable word from Windows (#37),
        // and it should show at once (#60).
        assert!(LANG_WATCH_MS <= 1500);
    }

    #[test]
    fn no_legacy_config_takes_over_at_startup() {
        assert!(!takes_over(&TaskbarCfg { enabled: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg { enabled: true, preview: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg::default()));
    }

    #[test]
    fn right_click_on_start_opens_windows_quick_link_menu() {
        assert_eq!(right_menu(Some(BarHit::Start)), RightMenu::WinX);
        assert_eq!(right_menu(Some(BarHit::Task(2))), RightMenu::Task(2));
        assert_eq!(right_menu(Some(BarHit::More)), RightMenu::Nothing);
        assert_eq!(right_menu(None), RightMenu::Dock, "an empty part keeps the dock's menu");
        assert_eq!(right_menu(Some(BarHit::Clock)), RightMenu::Dock);
        assert_eq!(WIN_X, [VK_LWIN.0, b'X' as u16]);
    }

    #[test]
    fn preview_never_hides_windows_taskbar() {
        let t = |enabled, preview| TaskbarCfg { enabled, preview, ..TaskbarCfg::default() };
        // Preview wins over enabled and must never select a mode that
        // hides Explorer (Real or Floating). Floating is opt-in only.
        assert_eq!(mode_of(&t(true, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(false, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(true, false)), Some(Mode::Floating));
        assert_eq!(mode_of(&t(false, false)), None);
        for enabled in [false, true] {
            assert!(!takes_over(&t(enabled, true)));
            assert_ne!(mode_of(&t(enabled, true)), Some(Mode::Floating));
        }
    }

    #[test]
    fn pins_redraw_but_size_shape_gap_and_edge_rebuild() {
        use crate::config::BarShape;
        let base = TaskbarCfg { shape: BarShape::Notch, ..TaskbarCfg::default() };
        assert!(same_bars(&base, &TaskbarCfg { pinned: Some(vec![]), ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { shape: BarShape::Island, gap: 0.0, ..base.clone() }));
        // A notch ignores the gap; an island moves with it.
        assert!(same_bars(&base, &TaskbarCfg { gap: 0.0, ..base.clone() }));
        let island = TaskbarCfg { shape: BarShape::Island, ..base.clone() };
        assert!(!same_bars(&island, &TaskbarCfg { gap: 0.0, ..island.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { edge: crate::config::BarEdge::Left, ..base.clone() }));
        // Turning auto-hide on or off moves windows, not the docks.
        assert!(same_bars(&base, &TaskbarCfg { autohide: false, ..base.clone() }));
    }
}

/// Dynamic tray entries used by the island. UI Automation sees modern
/// Explorer buttons, while TrayHost owns icons taken over from Explorer
/// (including hidden overflow entries). Merge both sources so an icon does
/// not disappear just because the overflow flyout is closed.
pub(crate) fn island_tray() -> Vec<tray::island::Item> {
    let mut items = tray::island::items();
    let host = enter(|slot| {
        slot.as_ref().and_then(|h| h.tray.as_ref()).map(|t| t.snapshot()).unwrap_or_default()
    }).unwrap_or_default();
    for icon in host {
        if tray::windows_sign(icon.id) == Some(tray::Sign::Replaced) {
            continue;
        }
        if icon.icon.is_none() && std::path::Path::new(&icon.exe).file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe")) {
            continue;
        }
        let duplicate = items.iter().any(|item| {
            (!item.exe.is_empty() && item.exe.eq_ignore_ascii_case(&icon.exe))
                || (!item.tip.is_empty() && item.tip.eq_ignore_ascii_case(&icon.tip))
        });
        if duplicate {
            continue;
        }
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        icon.id.hash(&mut hash);
        items.push(tray::island::Item {
            id: hash.finish(),
            tip: icon.tip,
            exe: icon.exe,
            icon: icon.icon,
        });
    }
    items
}

/// Cached connection status, maintained by the existing network watcher.
pub(crate) fn island_network() -> bar::Net {
    use std::time::{Duration, Instant};
    thread_local! {
        static CACHED: Cell<Option<(Instant, bar::Net)>> = const { Cell::new(None) };
    }
    CACHED.with(|c| {
        if let Some((at, value)) = c.get() {
            if at.elapsed() < Duration::from_secs(5) { return value; }
        }
        let value = net::link();
        c.set(Some((Instant::now(), value)));
        value
    })
}
