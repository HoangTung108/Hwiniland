//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The compact strip leaves browser tabs clickable. The screen edge opens the cards.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::Ime::{GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_BACK, VK_LWIN};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    DefWindowProcW, WM_CHAR, WM_CLIPBOARDUPDATE, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSCHAR, WM_SYSKEYUP, WM_MOUSEWHEEL, WM_MOUSEHWHEEL, WM_RBUTTONUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, Config, ConfigHolder, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_FRAME, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch, WifiWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, catch_zone, unseen};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{self, News};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on, draw_region};
use crate::ui::tabs::{TAB_ROW_HEIGHT, TabSlide, TabWheel, draw_tabs, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

/// How strong the highlight under the pointer is (alpha of the text colour).
const HOVER_ALPHA: u8 = 0x1C;

const TIMER_STATUS: usize = 51;
const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
const TIMER_PIP: usize = 16;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// A browser can finish going fullscreen late: look again a few times after
/// each window event, then rest.
const TIMER_RECHECK: usize = 12;
const RECHECK_MS: u32 = 500;
const RECHECK_LOOKS: u32 = 6;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// A second look at the work area: Windows can finish moving it a little later.
const TIMER_AREA: usize = 13;
/// Windows has changed its colours: a look at the accent once they have settled.
const TIMER_ACCENT: usize = 15;
const ACCENT_WAIT_MS: u32 = 300;
/// The pointer moving over a scrolling tab wakes its bar this often at most (ms).
const BAR_WAKE_MS: u64 = 500;
const AREA_AGAIN_MS: u32 = 400;
/// Room between a bar along the top and the island below it (DIP): more
/// than a dock grows under the pointer.
const BAR_CLEAR_DIP: f32 = 6.0;
/// How far below such a bar the closed island catches the pointer (DIP).
const BAR_CATCH_DIP: f32 = 30.0;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Room kept at each end of the closed clock.
const IDLE_PAD: f32 = 8.0;
/// The clock gets this much smaller at most before the day is left out.
const IDLE_MIN_SCALE: f32 = 0.82;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const STATUS_HEADER_H: f32 = 34.0;
const MINI_WAVE_H: f32 = 10.0;
const TAB_TOP: f32 = 6.0;
fn over_tabs(y: f32) -> bool { (TAB_TOP..TAB_TOP + TAB_ROW_HEIGHT).contains(&y) }
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 16; // Cursor dwell only; compositor/marquee keep their own frame cadence.
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One wheel notch: a finger's swipe turns the tabs by this much.
const WHEEL_NOTCH: i32 = 120;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 65;
const FADE_IN_MS: i64 = 95;
const FADE_IN_DELAY_MS: i64 = 0;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    weather_tint: Option<(crate::widgets::sky::Sky, bool)>,
    text: TextCache,
    mini_marquee: MiniMarquee,
    compact_refresh_at: Option<u64>,
    tick_interval: Option<u32>,
    idle_interval: Option<u32>,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    fullscreen: bool,
    game_active: bool,
    system_status: Option<(u64, PopupKind)>,
    tray_row: Vec<TrayBitmap>,
    fullscreen_checked_at: u64,

    dwell: HoverDwell,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    /// Where the island may sit: the screen less any bar along its top.
    area: RectI,
    /// The strip Windows keeps free for the island, when it does (#28).
    reserved: Option<RectI>,
    paused: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// What the pointer is over in the open island, lit by the compositor.
    hover: crate::ui::hover::Hover,
    /// Where the wheel is taking the open tab's scroll, and the display's beat
    /// that moves it (only while it moves).
    glide: crate::ui::glide::Glide,
    frames: Option<crate::ui::glide::Frames>,
    last_frame: Option<std::time::Instant>,
    /// Where the glide was when the tab was last drawn.
    glide_drawn: f32,
    /// How the open tab scrolls, from its last drawing, and where its bar is.
    scroll: Option<crate::ui::scroll::ScrollInfo>,
    /// The bar being dragged: how far into the thumb it was taken.
    bar_drag: Option<f32>,
    bar_shown: Option<RectF>,
    /// When the bar last woke (ms): moving over the tab wakes it at most this often.
    bar_woke: u64,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Looks left before the re-check timer stops.
    recheck_looks: u32,
    /// A tab pressed in the top row: which, where, and whether it has moved.
    tab_drag: Option<(PanelId, f32, bool)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The wheel over the tabs (or sideways) going from tab to tab.
    tab_wheel: TabWheel,
    tab_slide: TabSlide,
    agenda: Option<(u64, Option<(String, String)>)>,
    /// A finger on the open island, from touch-down to lift.
    touch: Option<TouchDrag>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    opening_press: bool,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// What a keyboard that composes (Vietnamese Telex, Chinese, Japanese) is
    /// still putting together, as typed into the field so far.
    ime_typed: String,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Wi-Fi networks joined and left, while their popup is on (#74).
    wifi: Option<WifiWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    preview: Option<Preview>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || matches!(size, SizeClass::Slim | SizeClass::MicroMusic | SizeClass::MicroNotification);
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

/// Whether the island brings its window in front of other topmost windows
/// at `size`: open or with a popup, a top bar shown since (a dock sliding
/// out, Windows' taskbar) would cover it, but never over a game (#37).
fn comes_to_front(size: SizeClass, fullscreen_or_game: bool) -> bool {
    !fullscreen_or_game && (size == SizeClass::Expanded || size.is_popup())
}

/// What fills the closed island between the cover and the bars while
/// something plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveMiddle {
    Title,
    Clock,
    Empty,
}

/// The wider island shows the song; the narrow one the time, if chosen (#57).
fn live_middle(size: SizeClass, clock: bool) -> LiveMiddle {
    match (size, clock) {
        (SizeClass::Music, _) => LiveMiddle::Title,
        (_, true) => LiveMiddle::Clock,
        (_, false) => LiveMiddle::Empty,
    }
}

/// Keep status and media in separate horizontal lanes, with no shared pixels.
fn mini_lanes(full: RectF) -> (RectF, RectF) {
    let status_w = (full.w * 0.54).max(0.0);
    let gap = 6.0_f32.min((full.w - status_w).max(0.0));
    (RectF { w: status_w, ..full }, RectF { x: full.x + status_w + gap, w: (full.w - status_w - gap).max(0.0), ..full })
}

#[test]
fn mini_lanes_do_not_overlap() {
    let full = RectF { x: 12.0, y: 0.0, w: 476.0, h: 44.0 };
    let (status, media) = mini_lanes(full);
    assert!(status.x + status.w < media.x);
    assert!((media.x + media.w - full.x - full.w).abs() < 0.01);
    assert_eq!(media.h, full.h);
}

/// Between the cover and the moving bars: where the song's title goes.
fn live_title_area(full: RectF) -> RectF {
    const GAP: f32 = 9.0;
    let x = full.x + LIVE_PAD + LIVE_ART + GAP;
    let end = full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W - GAP;
    RectF { x, w: (end - x).max(0.0), ..full }
}

/// One bounded marquee state; no worker or growing cache.
#[derive(Default)]
struct MiniMarquee {
    title: String,
    artist: String,
    width: f32,
    started: u64,
    scrolling: bool,
    area: RectF,
    progress: Option<f32>,
    playing: bool,
    last_offset: f32,
    last_full: u64,
    glass: Option<(RectF, f32)>,
}

/// Cache the small tray bitmaps across the periodic tray scan.
struct TrayBitmap {
    id: u64,
    source: Option<isize>,
    exe: String,
    bitmap: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
}

fn marquee_now() -> u64 {
    thread_local! { static START: std::time::Instant = std::time::Instant::now(); }
    START.with(|start| start.elapsed().as_millis() as u64)
}

fn marquee_offset(width: f32, slot: f32, elapsed: u64) -> f32 {
    if width <= slot || slot <= 0.0 { return 0.0; }
    let travel = width + 24.0;
    let moving = (travel / 28.0 * 1000.0).ceil() as u64;
    let phase = elapsed % (1200 + moving);
    ((phase.saturating_sub(1200) as f32 * 0.028).min(travel)).max(0.0)
}

fn draw_live_title(p: &mut Painter, area: RectF, l: &crate::panels::Live, theme: &crate::config::Theme, state: &mut MiniMarquee, now: u64) {
    let title = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
    if state.title != l.title || state.artist != l.artist || state.width <= 0.0 {
        state.title.clone_from(&l.title);
        state.artist.clone_from(&l.artist);
        state.width = p.text_width(&l.title, &title).ceil() + 2.0;
        state.started = now;
    }
    state.area = area;
    state.scrolling = l.playing && area.w > 0.0 && state.width > area.w;
    state.last_offset = if state.scrolling { marquee_offset(state.width, area.w, now.saturating_sub(state.started)) } else { 0.0 };
    paint_marquee(p, theme, state);
}

fn paint_marquee(p: &mut Painter, theme: &crate::config::Theme, state: &MiniMarquee) {
    let area = state.area;
    let text_h = (area.h - if state.progress.is_some() { MINI_WAVE_H + 1.0 } else { 0.0 }).max(0.0);
    let title = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let row = if state.artist.is_empty() { RectF { y: area.y, h: text_h, ..area } }
        else { RectF { y: area.y, h: text_h * 0.55, ..area } };
    p.push_clip(area);
    if state.scrolling {
        p.push_clip(row);
        for x in [row.x - state.last_offset, row.x - state.last_offset + state.width + 24.0] {
            if x < row.x + row.w && x + state.width > row.x {
                p.moving_text(&state.title, RectF { x, w: state.width, ..row }, &title);
            }
        }
        p.pop_clip();
    } else { p.text(&state.title, row, &title); }
    if !state.artist.is_empty() {
        let artist = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
        p.text(&state.artist, RectF { y: area.y + text_h * 0.55, h: text_h * 0.45, ..area }, &artist);
    }
    p.pop_clip();
}

#[test]
fn mini_marquee_waits_scrolls_and_repeats() {
    assert_eq!(marquee_offset(80.0, 100.0, 5000), 0.0);
    assert_eq!(marquee_offset(200.0, 100.0, 1200), 0.0);
    assert!((marquee_offset(200.0, 100.0, 2200) - 28.0).abs() < 0.01);
    assert_eq!(marquee_offset(200.0, 100.0, 9200), 0.0);
}

/// The unread count on the closed island (#73): small, in the accent colour.
const STRIP_BADGE_H: f32 = 13.0;
const STRIP_BADGE_TEXT: f32 = 8.5;
/// Dark text on the accent, as on the island's accent buttons.
const STRIP_BADGE_INK: crate::config::Rgba = crate::config::Rgba(0x10, 0x10, 0x12, 0xFF);

/// A badge whose text is `text_w` wide, from `x`, centred on the line at `mid`.
fn strip_badge_rect(x: f32, mid: f32, text_w: f32) -> RectF {
    let w = (text_w + 6.0).max(STRIP_BADGE_H);
    RectF { x, y: mid - STRIP_BADGE_H / 2.0, w, h: STRIP_BADGE_H }
}

fn strip_badge_style() -> TextStyle {
    TextStyle { size: STRIP_BADGE_TEXT, weight: 700, color: STRIP_BADGE_INK, align: Align::Center, ..TextStyle::default() }
}

/// How wide an indicator is drawn: `glyph_w` for a glyph, else its badge.
fn indicator_width(p: &mut Painter, ind: &crate::panels::StripIndicator, glyph_w: f32) -> f32 {
    match &ind.badge {
        Some(n) => strip_badge_rect(0.0, 0.0, p.text_width(n, &strip_badge_style()).ceil()).w,
        None => glyph_w,
    }
}

/// An indicator in `slot`: its glyph at `size`, or its count as a badge.
fn draw_indicator(p: &mut Painter, ind: &crate::panels::StripIndicator, slot: RectF, size: f32, accent: crate::config::Rgba) {
    match &ind.badge {
        Some(n) => {
            let st = strip_badge_style();
            let r = strip_badge_rect(slot.x, slot.y + slot.h / 2.0, p.text_width(n, &st).ceil());
            p.round_rect(r, STRIP_BADGE_H / 2.0, accent);
            p.text(n, r, &st);
        }
        None => p.icon(ind.glyph, slot, size, ind.color),
    }
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and a dot for unread notifications.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>) {
    let time = clock::compact_status().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let mark = match &dot {
        Some(d) => indicator_width(p, d, 12.0) + 2.0,
        None => 0.0,
    };
    let width = |p: &mut Painter, s: &str, st: &TextStyle| p.text_width(s, st).ceil() + 1.0;
    let (tw, dw) = (width(p, &time, &bold), width(p, &day, &soft));
    // Longer words in some languages: smaller, then without the day (#47).
    let (k, show_day) = idle_fit(area.w, tw, dw, mark);
    let (bold, soft) = (TextStyle { size: IDLE_TEXT * k, ..bold }, TextStyle { size: IDLE_TEXT * k, ..soft });
    let tw = width(p, &time, &bold);
    let (gap, dw) = if show_day { (IDLE_GAP * k, width(p, &day, &soft)) } else { (0.0, 0.0) };
    let x = area.x + ((area.w - tw - gap - dw - mark) / 2.0).max(IDLE_PAD);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
    if show_day {
        p.text(&day, RectF { x: x + tw + gap, y: area.y, w: dw, h: area.h }, &soft);
    }
    if let Some(d) = dot {
        draw_indicator(p, &d, RectF { x: x + tw + gap + dw + 2.0, y: area.y, w: mark - 2.0, h: area.h }, 9.0, theme.accent);
    }
}

/// How the closed clock fits in `w`: the text's scale, and whether the day
/// still shows. `tw` and `dw` are the time's and day's widths at full size.
fn draw_expanded_info(p: &mut Painter, area: RectF, theme: &crate::config::Theme, weather: Option<&(String, crate::widgets::sky::Sky, bool)>, wave: bool) {
    let (time, weekday, date) = clock::signature_status();
    let st = TextStyle { size: 15.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let side = if wave { 112.0 } else { 76.0 };
    let center = RectF { x: area.x + side, w: (area.w - 2.0 * side).max(1.0), ..area };
    let line = format!("{weekday} {date}");
    let label = if p.text_width(&line, &st) <= center.w { &line } else { &date };
    p.text(label, center, &st);
    p.text(&time, RectF { w: 65.0, ..area }, &st);
    if let Some((t, sky, day)) = weather {
        let x = area.x + area.w - if wave { 112.0 } else { 72.0 };
        crate::widgets::sky::draw(p, RectF { x, y: area.y + (area.h - 16.0) / 2.0, w: 16.0, h: 16.0 }, *sky, *day);
        p.text(t, RectF { x: x + 17.0, w: 49.0, ..area }, &st);
    }
}

fn glass_card(p: &mut Painter, area: RectF, ink: config::Rgba) {
    let r = area.inset(-4.0);
    p.round_rect(r, 17.0, config::Rgba(ink.0, ink.1, ink.2, 14));
    p.sheen(r, 17.0, config::Rgba(255, 255, 255, 255), 30);
    p.round_rect_stroke(r, 17.0, 0.8, config::Rgba(ink.0, ink.1, ink.2, 29));
}

fn draw_agenda(p: &mut Painter, area: RectF, theme: &config::Theme,
    weather: Option<&(String, crate::widgets::sky::Sky, bool)>, item: Option<&(String, String)>) {
    let (time, weekday, date) = clock::signature_status();
    let row = |dy, h| RectF { y: area.y + dy, h, ..area };
    let st = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    p.push_clip(area);
    p.text(&weekday, RectF { w: area.w - 24.0, ..row(0.0, 19.0) }, &TextStyle { color: theme.accent, ..st });
    p.icon('\u{E787}', RectF { x: area.x + area.w - 20.0, w: 20.0, ..row(0.0, 19.0) }, 14.0, theme.text);
    p.text(&date, row(20.0, 18.0), &st);
    p.text(&time, row(40.0, 34.0), &TextStyle { size: 26.0, mono: true, ..st });
    if let Some((temp, sky, day)) = weather {
        crate::widgets::sky::draw(p, RectF { w: 20.0, ..row(78.0, 20.0) }, *sky, *day);
        p.text(temp, RectF { x: area.x + 26.0, w: area.w - 26.0, ..row(78.0, 20.0) }, &st);
    }
    let y = (area.h - 58.0).max(104.0);
    p.round_rect(RectF { w: 3.0, ..row(y, 44.0) }, 1.5, theme.accent);
    let line = |dy| RectF { x: area.x + 10.0, w: area.w - 10.0, ..row(y + dy, 20.0) };
    if let Some((when, title)) = item {
        p.text(when, line(0.0), &TextStyle { size: 12.0, color: theme.subtext, ..st });
        p.text(title, line(21.0), &st);
    } else {
        p.text(tr("Nothing on this day"), line(10.0), &TextStyle { size: 12.0, color: theme.subtext, ..st });
    }
    p.pop_clip();
}

fn draw_slim_status(p: &mut Painter, area: RectF, theme: &config::Theme,
    weather: Option<&(String, crate::widgets::sky::Sky, bool)>) {
    let (time, weekday, date) = clock::signature_status();
    let clock = TextStyle { size: 11.5, weight: 650, color: theme.text, ..TextStyle::default() };
    let sub = TextStyle { size: 10.0, weight: 500, color: theme.text, ..clock };
    let tw = p.text_width(&time, &clock).ceil() + 2.0;
    let ww = weather.map_or(0.0, |(t, _, _)| p.text_width(t, &sub).ceil() + 18.0);
    let available = (area.w - tw - ww - 22.0).max(1.0);
    let long = format!("{weekday} {date}");
    let label = if p.text_width(&long, &sub) + 2.0 <= available { &long } else { &date };
    let dw = (p.text_width(label, &sub).ceil() + 2.0).min(available);
    let x = area.x + (area.w - tw - dw - ww - 12.0) * 0.5;
    p.push_clip(area);
    p.text(&time, RectF { x, w: tw, ..area }, &clock);
    p.text(label, RectF { x: x + tw + 6.0, w: dw, ..area }, &sub);
    if let Some((temp, sky, day)) = weather {
        let x = x + tw + dw + 12.0;
        crate::widgets::sky::draw(p, RectF { x, y: area.y + (area.h - 13.0) / 2.0, w: 13.0, h: 13.0 }, *sky, *day);
        p.text(temp, RectF { x: x + 15.0, w: ww - 15.0, ..area }, &sub);
    }
    p.pop_clip();
}

fn draw_compact_info(p: &mut Painter, area: RectF, theme: &crate::config::Theme, countdown: Option<String>, weather: Option<&(String, crate::widgets::sky::Sky, bool)>) {
    let (time, weekday, date) = clock::signature_status();
    let timer = countdown.is_some() && area.h >= 32.0;
    let h = area.h - if timer { 12.0 } else { 0.0 };
    let stacked = area.h >= 38.0 && area.w < 290.0;
    let mut clock_style = TextStyle { size: if stacked { 22.0 } else { 17.0 }, weight: 600, color: theme.text, ..TextStyle::default() };
    let mut date_style = TextStyle { size: if stacked { 13.0 } else { 12.0 }, weight: 400, color: theme.subtext, ..clock_style };
    let mut temp_style = TextStyle { size: if stacked { 19.0 } else { 16.0 }, ..clock_style };
    let date_line = format!("{weekday} {date}");
    let gap = 9.0;
    let icon = 16.0_f32.min(h.max(0.0));
    let measure = |p: &mut Painter, s: &str, st: &TextStyle| p.text_width(s, st).ceil() + 2.0;
    let mut tw = measure(p, &time, &clock_style);
    let mut dw = if stacked { measure(p, &weekday, &date_style).max(measure(p, &date, &date_style)) } else { measure(p, &date_line, &date_style) };
    let mut ww = weather.map_or(0.0, |(t, _, _)| measure(p, t, &temp_style) + icon + 3.0);
    let pad = (area.w * 0.045).clamp(4.0, 12.0);
    let room = (area.w - 2.0 * pad).max(0.0);
    if tw + dw + ww + gap * 2.0 > room {
        clock_style.size = 16.0_f32.min(clock_style.size);
        date_style.size = 11.0;
        temp_style.size = 14.0;
        tw = measure(p, &time, &clock_style);
        dw = if stacked { measure(p, &weekday, &date_style).max(measure(p, &date, &date_style)) } else { measure(p, &date_line, &date_style) };
        ww = weather.map_or(0.0, |(t, _, _)| measure(p, t, &temp_style) + icon + 3.0);
    }
    // Prefer retaining temperature and the year over the weekday.
    let mut compact_date = false;
    if tw + dw + ww + gap * 2.0 > room {
        dw = measure(p, &date, &date_style);
        compact_date = true;
    }
    let show_weather = ww > 0.0 && tw + dw + ww + gap * 2.0 <= room;
    let weather_width = if show_weather { ww + gap } else { 0.0 };
    let short_date = compact_date || tw + dw + gap + weather_width > room;
    if short_date { dw = measure(p, &date, &date_style); }
    if tw + dw + gap + weather_width > room { dw = 0.0; }
    let total = tw + if dw > 0.0 { gap + dw } else { 0.0 } + weather_width;
    let spare = (room - total).max(0.0);
    let extra_gap = if dw > 0.0 && show_weather { spare / 2.0 } else { 0.0 };
    let x = if extra_gap > 0.0 { area.x + pad } else { area.x + ((area.w - total) / 2.0).max(pad) };
    let gap = gap + extra_gap;
    let y = area.y;
    p.push_clip(area);
    p.text(&time, RectF { x, y, w: tw, h }, &clock_style);
    let mut next = x + tw;
    if dw > 0.0 {
        let dx = next + gap;
        let ink = theme.text;
        p.round_rect(RectF { x: next + 3.0, y: y + h * 0.25, w: 1.0, h: h * 0.5 }, 0.5, crate::config::Rgba(ink.0, ink.1, ink.2, 48));
        if stacked && !short_date {
            p.text(&weekday, RectF { x: dx, y, w: dw, h: h / 2.0 }, &TextStyle { weight: 600, color: theme.text, ..date_style });
            p.text(&date, RectF { x: dx, y: y + h / 2.0, w: dw, h: h / 2.0 }, &date_style);
        } else {
            p.text(if short_date { &date } else { &date_line }, RectF { x: dx, y, w: dw, h }, &date_style);
        }
        next += gap + dw;
    }
    if let Some((t, sky, day)) = weather.filter(|_| show_weather) {
        let wx = next + gap;
        crate::widgets::sky::draw(p, RectF { x: wx, y: y + (h - icon) / 2.0, w: icon, h: icon }, *sky, *day);
        p.text(t, RectF { x: wx + icon + 3.0, y, w: ww - icon - 3.0, h }, &temp_style);
    }
    if let Some(t) = countdown.filter(|_| timer) {
        p.text(&t, RectF { x: area.x, y: area.y + area.h - 12.0, w: area.w, h: 12.0 }, &TextStyle { size: 10.0, color: theme.subtext, ..TextStyle::default() });
    }
    p.pop_clip();
}

#[cfg(test)]
fn activity_rest(base: SizeClass, media: bool, timer: bool) -> SizeClass {
    if base == SizeClass::Slim && media { SizeClass::Collapsed }
    else if timer && !media { SizeClass::Idle }
    else { base }
}

fn draw_activity_progress(p: &mut Painter, area: RectF, value: f32, color: crate::config::Rgba) {
    let w = (area.w - 16.0).max(0.0);
    if w > 0.0 && area.h >= 12.0 {
        p.progress(RectF { x: area.x + 8.0, y: area.y + area.h - 4.0, w, h: 2.0 }, value, color);
    }
}

fn draw_mini_music_progress(p: &mut Painter, area: RectF, value: f32, playing: bool) {
    if area.w > 0.0 && area.h >= 24.0 {
        let wave = RectF { x: area.x + 2.0, y: area.y + area.h - MINI_WAVE_H - 2.0, w: (area.w - 4.0).max(0.0), h: MINI_WAVE_H - 2.0 };
        p.push_clip(area);
        p.music_progress(wave, value, playing);
        p.pop_clip();
    }
}

#[cfg(test)]
#[test]
fn compact_activity_survives_slim_mode() {
    assert_eq!(activity_rest(SizeClass::Slim, true, false), SizeClass::Collapsed);
    assert_eq!(activity_rest(SizeClass::Slim, false, true), SizeClass::Idle);
    assert_eq!(activity_rest(SizeClass::Slim, false, false), SizeClass::Slim);
}

fn idle_fit(w: f32, tw: f32, dw: f32, mark: f32) -> (f32, bool) {
    let room = w - 2.0 * IDLE_PAD;
    let all = tw + IDLE_GAP + dw + mark;
    if all <= room {
        return (1.0, true);
    }
    let k = room / all;
    if k >= IDLE_MIN_SCALE {
        return (k, true);
    }
    ((room / (tw + mark)).min(1.0), false)
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Todo => Box::new(crate::todo::panel::TodoPanel::new()),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::FileFly => Box::new(crate::filefly::panel::FlyPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new()),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
    }
}

fn system_detail(k: &PopupKind) -> Option<Action> {
    use crate::controls::panel::{CtlAction, TileId};
    let tile = match k {
        PopupKind::Wifi { .. } => TileId::Wifi,
        PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. } => TileId::Bluetooth,
        _ => return None,
    };
    Some(Action::Ctl(CtlAction::More(tile)))
}

fn system_popup(popup: &PopupKind) -> bool {
    matches!(popup, PopupKind::Volume { .. } | PopupKind::Mic(_) | PopupKind::Brightness(_)
        | PopupKind::Wifi { .. } | PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. })
}

/// Route system status to the built-in controls.
fn tab_on_open(popup: Option<&PopupKind>, ids: &[PanelId], active: usize) -> usize {
    match popup {
        Some(PopupKind::Notification { .. }) => ids.iter().position(|i| *i == PanelId::Notifications).unwrap_or(active),
        Some(k) if system_popup(k) => ids.iter().position(|i| *i == PanelId::Controls).unwrap_or(active),
        Some(PopupKind::Reminder { .. }) => ids.iter().position(|i| *i == PanelId::Calendar).unwrap_or(active),
        Some(PopupKind::Timer { .. }) => ids.iter().position(|i| *i == PanelId::Widgets).unwrap_or(active),
        _ => active,
    }
}

/// The app a click on `popup` opens: a notification's, when known.
fn app_of_popup(popup: Option<&PopupKind>) -> Option<&str> {
    match popup {
        Some(PopupKind::Notification { aumid, .. }) if !aumid.is_empty() => Some(aumid),
        _ => None,
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    let mut order = panel_order(&cfg.panels);
    if !order.contains(&PanelId::Controls) { order.push(PanelId::Controls); }
    order
}

/// Whether the tray icon shows: the setting, or the dock is off. With the
/// dock off there is no other menu, so the icon is the way to Settings,
/// Pause, Restart and Quit. A preview dock counts as on: its menu is there.
/// Without it, a right-click on the island (or the dock) has its menu.
fn tray_visible(cfg: &Config) -> bool {
    cfg.general.show_tray_icon
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        let _ = visual.enable_shadow();
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg, None).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let tray = Tray::add(hwnd, tray_visible(&cfg));
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        crate::music::session::set_player(&cfg.music.player);
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            weather_tint: None,
            text: TextCache::default(),
            mini_marquee: MiniMarquee::default(),
            compact_refresh_at: None,
            tick_interval: None,
            idle_interval: None,
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            fullscreen: false,
            game_active: false,
            system_status: None,
            tray_row: Vec::new(),
            fullscreen_checked_at: 0,

            dwell: HoverDwell::default(),
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            area: RectI::default(),
            reserved: None,
            paused: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active: 0,
            hits: Vec::new(),
            hover: Default::default(),
            glide: Default::default(),
            frames: None,
            last_frame: None,
            glide_drawn: 0.0,
            scroll: None,
            bar_drag: None,
            bar_shown: None,
            bar_woke: 0,
            dragging: None,
            recheck_looks: 0,
            tab_drag: None,
            press: None,
            tab_wheel: TabWheel::default(),
            tab_slide: TabSlide::default(),
            agenda: None,
            touch: None,
            pressed_in: false,
            opening_press: false,
            half_char: None,
            ime_typed: String::new(),
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            wifi: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            preview: None,
            stood_in: false,
            tray,
            taskbar_created,
            mutex,
        };
        overlay::set_click_through(hwnd, true);
        app.update_foreground_watch();
        app.game_active = app.cfg.current.island.game_mode && monitors::game_mode_active();
        taskbar::set_game_lock(app.game_active);
        (app.fullscreen, app.presence) = app.screen_state();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.set_island_theme();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::filefly::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        app.apply_autostart();
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, tr("Updated"), &trf("This is Hwiniland {}", &[&env!("CARGO_PKG_VERSION")])),
            Some(Finished::Not) => app.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
            None => {}
        }
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth || p.bluetooth_gone {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.wifi {
            if self.wifi.is_none() {
                self.wifi = WifiWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("wifi watch failed: {e}"))).ok();
            }
        } else {
            self.wifi = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings, Tabs.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.active == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        if self.show_tab(PanelId::Search) {
            self.panel_action(&Action::Search(SearchAction::Focus));
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: File Fly handles the drop.
    fn on_filefly(&mut self, n: &crate::filefly::News) {
        use crate::filefly::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::FileFly) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.stood_in = false;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// Both the compact volume popup and the open mixer handle media keys.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && !self.paused
            && self.presence != Presence::Hidden;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if !self.paused && self.size == SizeClass::Expanded && system_popup(&k) {
            // Never switch panels under a drag or while the user is typing.
            if k.doubles_windows() { popup::osd::keep_away(OSD_AWAY_MS); }
            if self.panels[self.active].id() != PanelId::Controls {
                self.system_status = Some((Self::now_ms() + 1600, k));
                self.redraw();
                unsafe { SetTimer(Some(self.hwnd()), TIMER_STATUS, 1600, None); }
            }
            return;
        }
        let fullscreen_notification = self.presence == Presence::Hidden && matches!(&k, PopupKind::Notification { .. });
        if self.game_active && matches!(&k, PopupKind::Notification { .. }) {
            // Notifications remain in their panel without replaying a burst after a game.
            return;
        }
        if self.paused || (self.presence == Presence::Hidden && !fullscreen_notification) || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        if fullscreen_notification {
            // Do not wait behind volume or other popups while fullscreen.
            self.waiting.extend(self.popups.clear());
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let was_notification = matches!(self.size, SizeClass::Notification | SizeClass::MicroNotification);
        let current = self.popups.current(now);
        let clickable = current.is_some_and(|k| system_popup(k) || matches!(k, PopupKind::Notification { .. }));
        let showing = current.map(PopupKind::size).map(|size| {
            if size == SizeClass::Notification && self.presence == Presence::Slim { SizeClass::MicroNotification } else { size }
        });
        if self.size != SizeClass::Expanded {
            overlay::set_click_through(self.hwnd(), !clickable || self.presence == Presence::Hidden);
        }
        let Some(size) = showing else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.presence == Presence::Hidden {
                self.apply_visibility();
                if self.size.is_popup() { self.close_popup(); }
                return;
            }
            if self.size.is_popup() {
                if !was_notification && self.cursor_inside() {
                    self.expand();
                } else {
                    self.close_popup();
                }
            }
            return;
        };
        if self.size != size {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            // A shrink (from the music's wider island) would show the popup at
            // its old place, on the left, until the shape settled.
            self.visual.snap_content_next_shape();
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            self.redraw();
        }
        if matches!(size, SizeClass::Notification | SizeClass::MicroNotification) {
            overlay::set_click_through(self.hwnd(), self.presence == Presence::Hidden);
        }
        if self.presence == Presence::Hidden && self.popups.showing_notification() {
            self.come_to_front();
            self.apply_visibility();
        }
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    /// Back to the closed island from a popup.
    fn close_popup(&mut self) {
        let was_notification = matches!(self.size, SizeClass::Notification | SizeClass::MicroNotification);
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("popup close failed: {e}"));
        } else if was_notification {
            self.dwell.block_until_leave();
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// Whether something (music) is going on.
    fn is_live(&self) -> bool {
        self.panels.iter().any(|p| p.live_color().is_some())
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        if self.presence == Presence::Slim { if self.is_live() { SizeClass::MicroMusic } else { SizeClass::Slim } } else if self.is_live() { SizeClass::Music } else { SizeClass::Idle }
    }

    /// Whether music started or ended while closed, for another size, or to
    /// be seen or not at the same one.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        let rest = self.rest_size();
        let seen = self.presence == Presence::Slim || !unseen(rest, self.is_live(), self.cfg.current.island.idle);
        closed && !self.paused && self.presence != Presence::Hidden && (self.size != rest || (self.presence != Presence::Slim && self.visual.is_seen() != seen))
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("rest size failed: {e}"));
        }
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let area = self.island_area();
        let target = island_rect(area, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let seen = self.presence == Presence::Slim || !unseen(size, self.is_live(), island.idle);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(area, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        } else if comes_to_front(size, self.game_active || self.fullscreen) {
            self.come_to_front();
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, animate && !moved)?;
        self.visual.set_seen(seen, animate && !moved)?;
        let mini = matches!(size, SizeClass::Idle | SizeClass::Collapsed | SizeClass::Music | SizeClass::Notification);
        self.visual.set_mini_transparent(false, animate && !moved)?;
        if matches!(size, SizeClass::Notification | SizeClass::MicroNotification) {
            overlay::set_click_through(self.hwnd(), self.presence == Presence::Hidden);
        } else if mini || matches!(size, SizeClass::Slim | SizeClass::MicroMusic) {
            // Browser tabs remain click-through. Elsewhere the visible body
            // receives touch-down directly, including in borderless video.
            overlay::set_click_through(self.hwnd(), self.presence == Presence::Slim && !self.fullscreen);
        }
        self.size = size;
        self.target_rect = target;
        self.area = area;
        self.keep_room();
        self.update_volume_keys();
        Ok(())
    }

    /// The screen less any bar along its top (#18).
    fn island_area(&self) -> RectI {
        let screen = self.monitor.rect;
        if self.fullscreen { return screen; }
        let clear = (BAR_CLEAR_DIP * self.monitor.scale).round() as i32;
        crate::layout::island_space(screen, crate::monitors::work_area(screen), clear, self.reserved.is_some())
    }

    /// Has Windows keep the strip above the closed island free, or stop (#28).
    fn keep_room(&mut self) {
        // Liquid Drop never reserves a screen-wide strip.
        self.reserved = taskbar::appbar::apply(self.hwnd(), taskbar::geometry::Side::Top, self.reserved, None);
    }

    /// A bar came, went or moved: the island goes below it, or back up.
    fn follow_work_area(&mut self) {
        let frame = frame_rect(self.island_area(), self.monitor.scale, &self.cfg.current.island);
        if frame != self.window_rect
            && let Err(e) = self.place(self.size, false)
        {
            log::debug(&format!("place after work area change failed: {e}"));
        }
    }

    /// In front of other topmost windows, where it is.
    fn come_to_front(&self) {
        if self.fullscreen || self.game_active || monitors::game_holds_screen() { return; }
        unsafe {
            let _ = SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        let mut flags = SWP_NOACTIVATE;
        if self.fullscreen || self.game_active || monitors::game_holds_screen() {
            flags |= windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
        }
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), flags)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// A shape animation finished: fade the closed island's content back in.
    fn finish_shrink(&mut self) {
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        if self.size != SizeClass::Expanded {
            self.redraw();
            unsafe { self.dev.d2d.ClearResources(1000); }
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
        }
        self.update_bars();
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let (cw, ch) = crate::layout::fitted_size_dip(self.island_area(), self.monitor.scale, &self.cfg.current.island, self.size);
        // Resize on the first paint of a new state, after a shrinking clip settles.
        let scale = self.monitor.scale;
        if let Err(e) = self.visual.resize_content(&self.dev, (cw * scale).ceil(), (ch * scale).ceil()) {
            log::debug(&format!("island surface: {e}"));
            return;
        }
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let flush_top = sh > 0.0;
        let radius = corner_radius(&self.cfg.current.island, size, 1.0);
        let active = self.active;
        let marker = self.tab_slide.frame(Self::now_ms());
        let order: Vec<PanelId> = if size == SizeClass::Expanded { self.panels.iter().map(|p| p.id()).collect() } else { Vec::new() };
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let live = self.panels.iter().find_map(|p| p.live());
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let hwnd = self.tx.hwnd();
        let refresh_now = Self::now_ms();
        if self.compact_refresh_at.is_none_or(|at| refresh_now.saturating_sub(at) >= 30_000) {
            self.compact_refresh_at = Some(refresh_now);
            for panel in &mut self.panels {
                let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
                panel.refresh_compact(&mut ctx);
            }
        }
        let weather = self.panels.iter().find_map(|p| p.compact_weather());
        let sky = weather.as_ref().map(|(_, sky, day)| (*sky, *day));
        if self.weather_tint != sky {
            self.weather_tint = sky;
            self.set_island_theme();
        }
        let controls = size == SizeClass::Expanded && order[active] == PanelId::Controls;
        let mut theme = self.island_theme();
        if controls {
            theme.text = config::Rgba(250, 251, 253, 255);
            theme.subtext = config::Rgba(204, 211, 219, 255);
            theme.accent = config::Rgba(255, 105, 143, 255);
        }
        let rim = crate::render::island::island_rim(theme.tint);
        let now = marquee_now();
        if live.is_none() { self.mini_marquee = MiniMarquee::default(); }
        self.mini_marquee.scrolling = false;
        self.mini_marquee.progress = None;
        self.mini_marquee.last_full = now;
        let toolbar_state = self.toolbar_state();
        let marquee = &mut self.mini_marquee;
        let progress = self.panels.iter().find(|p| p.live_color().is_some()).and_then(|p| p.activity_progress()).or_else(|| if live.is_none() { self.panels.iter().find(|p| p.countdown().is_some()).and_then(|p| p.activity_progress()) } else { None });
        let split = size == SizeClass::Expanded && full.w >= 476.0 && full.h >= 260.0
            && order[active] == PanelId::Music && self.panels[active].has_media() && order.contains(&PanelId::Calendar);
        if split {
            if self.agenda.as_ref().is_none_or(|(at, _)| refresh_now.saturating_sub(*at) >= 1000) {
                self.agenda = Some((refresh_now, self.panels.iter().find_map(|panel| panel.agenda_item())));
            }
        } else { self.agenda = None; }
        let agenda = self.agenda.as_ref().and_then(|(_, item)| item.as_ref());
        let status = self.system_status.as_ref().filter(|(end, _)| *end > refresh_now);
        let game_mode = self.cfg.current.island.game_mode;
        let tray_row = &self.tray_row;
        let panels = &mut self.panels;
        let mut hits = std::mem::take(&mut self.hits);
        hits.clear();
        let mut shapes = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            marquee.glass = (matches!(size, SizeClass::Music | SizeClass::MicroMusic) && !flush_top).then_some((full, radius));
            if !flush_top && matches!(size, SizeClass::Expanded | SizeClass::Idle | SizeClass::Music) {
                p.glass_light(full, radius);
            }
            match size {
                SizeClass::Expanded => {
                    if controls {
                        p.round_rect(full, if flush_top { 0.0 } else { radius }, config::Rgba(36, 42, 50, 250));
                    } else if let Some((sky, day)) = sky {
                        draw_weather_vfx(p, full, sky, day, now, rim);
                    }
                    p.keep_shapes();
                    let toolbar = RectF { y: full.y + TAB_TOP, h: (full.h - TAB_TOP).max(0.0), ..full };
                    let ready = matches!(update::status(), Status::Ready(_));
                    let step = (toolbar.w * 0.085).clamp(16.0, 28.0);
                    let space = (toolbar.w - 26.0 * order.len() as f32 - 96.0).max(0.0);
                    // Reserve the slots before Explorer replies, so tabs never jump under a press.
                    let count = 4.min((space / step) as usize);
                    let reserve = (count + 2) as f32 * step + 10.0;
                    let tabs = RectF { w: (toolbar.w - reserve).max(1.0), ..toolbar };
                    let mut area = draw_tabs(p, tabs, &order, order[active], toolbar_state, &mut hits, ready);
                    area.w += toolbar.w - tabs.w;
                    if ready { draw_update(p, tabs, order.len(), &mut hits, toolbar_state); }
                    let slot = |i: usize| crate::ui::tabs::toolbar_icon(RectF {
                        x: tabs.x + tabs.w + step * i as f32, y: toolbar.y + 1.0, w: step, h: 27.0,
                    });
                    for (i, row) in tray_row.iter().take(count).enumerate() {
                        let r = slot(count.saturating_sub(tray_row.len()) + i);
                        p.light_as(r, r.w / 2.0);
                        if let Some(image) = &row.bitmap {
                            let dst = r.inset((r.w - 16.0).max(0.0) / 2.0);
                            if toolbar_state.hot == Some(r) {
                                p.tinted_icon(image, dst, toolbar_state.color(r, false, theme.text));
                            } else {
                                p.scaled_image(image, dst);
                            }
                        } else {
                            p.icon('\u{E7C3}', r, 16.0, toolbar_state.color(r, false, theme.text));
                        }
                        hits.push(HitRegion { rect: r, action: Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(row.id)), drag: false });
                    }
                    let tray = slot(count);
                    p.light_as(tray, tray.w / 2.0);
                    p.icon('\u{E70D}', tray, 13.0, toolbar_state.color(tray, false, theme.text));
                    hits.push(HitRegion { rect: tray, action: Action::OpenTray, drag: false });
                    let game = slot(count + 1);
                    p.light_as(game, game.w / 2.0);
                    p.icon('\u{E7FC}', game, 15.0_f32.min(game.w * 0.65), toolbar_state.color(game, game_mode, theme.subtext));
                    hits.push(HitRegion { rect: game, action: Action::ToggleGameMode, drag: false });
                    if split {
                        let side = (area.w * 0.32).clamp(150.0, 218.0);
                        let right = RectF { x: area.x + area.w - side, w: side, ..area };
                        area.w -= side + 20.0;
                        glass_card(p, right, theme.text);
                        draw_agenda(p, right.inset(8.0), &theme, weather.as_ref(), agenda);
                        hits.push(HitRegion { rect: right.inset(-4.0), action: Action::OpenAgenda, drag: false });
                        area = area.inset(6.0);
                    } else {
                        let header = RectF { h: STATUS_HEADER_H, y: area.y - 5.0, ..area };
                        draw_expanded_info(p, header, &theme, weather.as_ref(), live.is_some());
                        if let Some(l) = &live {
                            let wave = RectF { x: header.x + header.w - 43.0, y: header.y + 10.0, w: 40.0, h: 14.0 };
                            if let Some(v) = progress { p.music_progress(wave, v, l.playing); }
                            else { p.aurora_bars(wave, l.playing); }
                        }
                        area.y += STATUS_HEADER_H;
                        area.h = (area.h - STATUS_HEADER_H).max(1.0);
                    }
                    if controls {
                        let card = area.inset(-4.0);
                        p.round_rect(card, 17.0, config::Rgba(48, 56, 65, 255));
                        p.round_rect_stroke(card, 17.0, 0.8, config::Rgba(255, 255, 255, 42));
                    } else {
                        glass_card(p, if split { area.inset(-6.0) } else { area }, theme.text);
                    }
                    let first = hits.len();
                    p.push_clip(area);
                    let dx = marker.map_or(0.0, |m| m.offset(active));
                    panels[active].draw(p, RectF { x: area.x + dx, ..area }, &mut hits);
                    p.pop_clip();
                    // Invisible parts must not intercept clicks in adjacent controls.
                    let mut i = first;
                    while i < hits.len() {
                        if let Some(rect) = hits[i].rect.intersection(area) {
                            hits[i].rect = rect;
                            i += 1;
                        } else { hits.remove(i); }
                    }
                    if let Some((_, k)) = status {
                        let w = (full.w - 32.0).clamp(1.0, 292.0);
                        let h = if k.size() == SizeClass::Level { 44.0 } else { 62.0 };
                        let r = RectF { x: full.x + (full.w - w) * 0.5, y: full.y + full.h - h - 12.0, w, h };
                        let c = theme.tint;
                        p.round_rect(r, 18.0, config::Rgba(c.0, c.1, c.2, 255));
                        p.round_rect_stroke(r, 18.0, 1.0, rim);
                        hits.push(HitRegion { rect: r, action: Action::OpenSystem, drag: false });
                        popup::draw(p, r.inset(3.0), k, &mut Vec::new());
                    }
                    shapes = p.take_shapes();
                }
                SizeClass::Slim | SizeClass::MicroMusic | SizeClass::MicroNotification => {
                    let outer = full;
                    let full = if size == SizeClass::Slim { outer }
                        else { RectF { w: 216.0_f32.min(outer.w * 0.54), ..outer } };
                    draw_slim_status(p, full, &theme, weather.as_ref());
                    if size != SizeClass::Slim {
                        let lane = RectF { x: full.x + full.w + 6.0, w: (outer.w - full.w - 6.0 - radius.max(10.0)).max(0.0), ..outer };
                        let style = TextStyle { size: 10.0, color: theme.text, ..TextStyle::default() };
                        p.push_clip(lane);
                        if size == SizeClass::MicroMusic {
                            if let Some(l) = &live {
                                let art = RectF { x: lane.x, y: lane.y + 2.0, w: 14.0, h: 14.0 };
                                if let Some(bmp) = &l.art { p.image(bmp, art, 4.0); }
                                else { p.icon('\u{E8D6}', art, 11.0, l.color); }
                                let wave_w = (lane.w * 0.44).min(104.0).max(0.0);
                                let wave = RectF { x: lane.x + lane.w - wave_w, y: lane.y + 3.0, w: wave_w, h: (lane.h - 6.0).max(0.0) };
                                marquee.area = wave;
                                marquee.playing = l.playing;
                                marquee.progress = progress;
                                let title = RectF { x: lane.x + 19.0, w: (lane.w - wave_w - 25.0).max(0.0), ..lane };
                                p.text(&l.title, title, &style);
                                if let Some(v) = progress { p.music_progress(wave, v, l.playing); } else { p.aurora_bars(wave, l.playing); }
                            }
                        } else if let Some(PopupKind::Notification { app, title, .. }) = &popup_kind {
                            let app_style = TextStyle { weight: 600, ..style };
                            let aw = (p.text_width(app, &app_style) + 4.0).min(lane.w * 0.35);
                            p.text(app, RectF { w: aw, ..lane }, &app_style);
                            p.text(title, RectF { x: lane.x + aw + 4.0, w: (lane.w - aw - 4.0).max(1.0), ..lane }, &style);
                        }
                        p.pop_clip();
                    }
                }
                SizeClass::Idle => {
                    let dot = panels.iter().find_map(|p| p.strip_indicator());
                    let mark = dot.as_ref().map_or(0.0, |d| indicator_width(p, d, 12.0) + 4.0);
                    draw_compact_info(p, RectF { w: (full.w-mark).max(0.0), ..full }, &theme, panels.iter().find_map(|p| p.countdown()), weather.as_ref());
                    if let Some(d) = dot { draw_indicator(p, &d, RectF { x: full.x+full.w-mark, w: mark, ..full }, 9.0, d.color); }
                    if let Some(v) = progress { draw_activity_progress(p, full, v, theme.accent); }
                }
                SizeClass::Notification => {
                    let (status, notice) = mini_lanes(full);
                    draw_compact_info(p, status, &theme, None, weather.as_ref());
                    if let Some(k) = &popup_kind {
                        p.push_clip(notice);
                        popup::draw(p, notice, k, &mut hits);
                        p.pop_clip();
                    }
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k, &mut hits);
                    }
                }
                SizeClass::Collapsed | SizeClass::Music if live.is_some() => {
                    let dot = panels.iter().find(|p| p.id() == PanelId::Notifications).and_then(|p| p.strip_indicator());
                    let (status, media) = mini_lanes(full);
                    let mark = dot.as_ref().map_or(0.0, |d| (indicator_width(p, d, 12.0) + 4.0).min(status.w * 0.2));
                    draw_compact_info(p, RectF { w: (status.w - mark).max(0.0), ..status }, &theme, None, weather.as_ref());
                    if let Some(d) = dot { draw_indicator(p, &d, RectF { x: status.x + status.w - mark, w: mark, ..status }, 9.0, d.color); }
                    let full = media;
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: full.y + (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => {
                                p.image(bmp, r, (r.w * 0.24).min(7.0));
                            }
                            None => {
                                p.round_rect(r, (r.w * 0.24).min(7.0), crate::config::Rgba(l.color.0, l.color.1, l.color.2, 32));
                                p.icon('\u{E8D6}', r, 13.0, l.color);
                            }
                        }
                        marquee.progress = progress;
                        marquee.playing = l.playing;
                        // The partial repaint must stay inside the glass, too.
                        let mut title_area = live_title_area(RectF { y: full.y + 2.0, h: (full.h - 10.0).max(0.0), ..full });
                        if let Some(v) = progress {
                            title_area.w = (full.x + full.w - radius.max(16.0) - title_area.x).max(0.0);
                            draw_mini_music_progress(p, title_area, v, l.playing);
                        } else {
                            p.aurora_bars(RectF { x: full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W, y: full.y + (full.h - LIVE_BARS_H) / 2.0, w: LIVE_BARS_W, h: LIVE_BARS_H }, l.playing);
                        }
                        draw_live_title(p, title_area, l, &theme, marquee, now);

                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed | SizeClass::Music => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    let widths: Vec<f32> = indicators.iter().map(|i| indicator_width(p, i, 16.0).max(16.0)).collect();
                    let mut x = full.x + full.w - 14.0 - widths.iter().sum::<f32>();
                    for (ind, w) in indicators.iter().zip(widths) {
                        draw_indicator(p, ind, RectF { x, y: 0.0, w, h: full.h }, 11.0, if ind.badge.is_some() { ind.color } else { theme.accent });
                        x += w;
                    }
                }
            }
            if matches!(size, SizeClass::Expanded | SizeClass::Idle | SizeClass::Music | SizeClass::Slim | SizeClass::MicroMusic | SizeClass::MicroNotification | SizeClass::Notification) {
                // Hanging shoulders and body already share the compositor tint.
                // A body-only rounded overlay creates an internal pill seam.
                if flush_top {
                    p.hanging_rim(full, radius, sh, rim, 1.0 / self.monitor.scale);
                } else {
                    p.round_rect_stroke(full, radius, 1.0 / self.monitor.scale, rim);
                    let inner = RectF { x: full.x + 1.5, y: full.y + 1.5, w: (full.w - 3.0).max(1.0), h: (full.h - 3.0).max(1.0) };
                    p.round_rect_stroke(inner, (radius - 1.5).max(0.0), 0.8, crate::config::Rgba(255, 255, 255, 65));
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        let seen = crate::ui::scroll::take();
        self.hits = hits;
        self.hover.set_shapes(shapes);
        // What is under a pointer that stands still may have changed.
        self.apply_hover();
        self.sync_scrollbar(seen, false);
        if let Some(i) = seen {
            self.glide.limit(i.max());
            if !self.glide.moving() {
                self.glide.jump(i.offset);
            }
        }
        self.update_tick();
    }

    /// Moves the scrollbar to the tab's thumb. It shows when the tab has been
    /// scrolled (by anything), or the pointer is over the part that scrolls.
    fn sync_scrollbar(&mut self, now: Option<crate::ui::scroll::ScrollInfo>, hovered: bool) {
        let before = self.scroll;
        self.scroll = now;
        let thumb = now.and_then(|i| i.thumb());
        let moved = before.zip(now).is_some_and(|(a, b)| a.offset != b.offset || a.view != b.view);
        let near = now.zip(self.hover.pointer()).is_some_and(|(i, (x, y))| i.over(x, y));
        let wake = thumb.is_some() && (moved || hovered || near || self.bar_drag.is_some());
        if thumb == self.bar_shown && !wake {
            return;
        }
        if wake {
            self.bar_woke = Self::now_ms();
        }
        self.bar_shown = thumb;
        let s = self.monitor.scale;
        let px = thumb.map(|t| RectF { x: t.x * s, y: t.y * s, w: t.w * s, h: t.h * s });
        let text = self.cfg.current.active_theme().text;
        let col = crate::config::Rgba(text.0, text.1, text.2, 0x8C);
        if let Err(e) = self.visual.set_scrollbar(px, crate::ui::scroll::THICK / 2.0 * s, col, wake, crate::ui::hover::animations_on()) {
            log::debug(&format!("scrollbar failed: {e}"));
        }
    }

    /// The display's beat starts, if it isn't running: the glide moves on each frame.
    fn start_glide(&mut self) {
        if self.frames.is_none() {
            self.glide_drawn = self.glide.pos();
            self.last_frame = Some(std::time::Instant::now());
            self.frames = Some(crate::ui::glide::Frames::start(self.hwnd().0 as isize, WM_APP_FRAME));
        }
    }

    /// Nothing glides any more (or the tab changed): the beat ends.
    fn stop_glide(&mut self) {
        self.frames = None;
        self.last_frame = None;
    }

    /// One frame of the glide: the tab is scrolled to where it has got.
    fn glide_frame(&mut self) {
        let now = std::time::Instant::now();
        let dt = self.last_frame.map_or(0.016, |t| now.duration_since(t).as_secs_f32());
        self.last_frame = Some(now);
        if self.size != SizeClass::Expanded || !self.glide.moving() {
            self.glide = Default::default();
            return self.stop_glide();
        }
        let at = self.glide.step(dt);
        // Text sits at whole pixels: a move of less than half of one shows
        // nothing, so the tab isn't drawn again for it.
        if self.glide.moving() && (at - self.glide_drawn).abs() * self.monitor.scale < 0.5 {
            if let Some(f) = &self.frames {
                f.done();
            }
            return;
        }
        self.glide_drawn = at;
        self.panels[self.active].set_scroll(at);
        self.redraw();
        match &self.frames {
            Some(f) if self.glide.moving() => f.done(),
            _ => self.stop_glide(),
        }
    }

    /// A press on the scrollbar's thumb starts dragging it.
    fn grab_bar(&mut self, lparam: LPARAM) -> bool {
        let (x, y) = self.dip_from_lparam(lparam);
        let Some(info) = self.scroll.filter(|i| i.grabs(x, y)) else { return false };
        self.bar_drag = Some(info.along(x, y) - info.thumb_start());
        self.press = None;
        self.touch = None;
        unsafe {
            SetCapture(self.hwnd());
        }
        true
    }

    /// The thumb follows the pointer, and so does the tab.
    fn drag_bar(&mut self, x: f32, y: f32) {
        let (Some(info), Some(into)) = (self.scroll, self.bar_drag) else { return };
        let to = info.offset_for(info.along(x, y) - into);
        self.panels[self.active].set_scroll(to);
        self.glide.jump(to);
        self.redraw();
    }

    fn toolbar_state(&self) -> crate::ui::tabs::ToolbarState {
        let hot = self.hover.lit().map(|(r, _)| r).filter(|r| over_tabs(r.y + r.h / 2.0));
        crate::ui::tabs::ToolbarState { hot, pressed: self.hover.pressed() }
    }

    fn refresh_toolbar(&mut self) {
        let old = self.toolbar_state().hot;
        self.apply_hover();
        if self.size == SizeClass::Expanded && (old.is_some() || self.toolbar_state().hot.is_some()) {
            self.redraw();
        }
    }

    fn apply_hover(&mut self) {
        if self.size != SizeClass::Expanded {
            self.hover.set_pointer(None);
        }
        let (cw, ch) = crate::layout::fitted_size_dip(self.island_area(), self.monitor.scale, &self.cfg.current.island, self.size);
        self.hover.set_area(RectF { x: 0.0, y: 0.0, w: cw, h: ch });
        if !self.hover.sync(&self.hits) {
            return;
        }
        let s = self.monitor.scale;
        let text = self.cfg.current.active_theme().text;
        let lit = self.hover.lit().map(|(r, radius)| (RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }, radius * s));
        let (r, radius) = lit.unzip();
        let toolbar = self.toolbar_state().hot.is_some();
        let alpha = if toolbar { 0 } else { HOVER_ALPHA };
        if let Err(e) = self.visual.set_hover(r, radius.unwrap_or(0.0), crate::config::Rgba(text.0, text.1, text.2, alpha), !toolbar && crate::ui::hover::animations_on()) {
            log::debug(&format!("hover failed: {e}"));
        }
    }

    /// Between full paints only the moving title or waveform needs updating.
    fn tick_marquee(&mut self) {
        let now = marquee_now();
        let progress = self.panels.iter().find(|p| p.live_color().is_some()).and_then(|p| p.activity_progress());
        let state = &mut self.mini_marquee;
        if self.size == SizeClass::MicroMusic {
            if !state.playing || state.area.w <= 0.0 || now.saturating_sub(state.last_full) >= 1000 {
                self.redraw();
                return;
            }
            let wave = state.area;
            if draw_region(self.visual.content_surface(), &self.dev.dwrite, &self.text,
                self.cfg.current.active_theme(), self.monitor.scale, wave, |p| {
                    if let Some((r, radius)) = state.glass { p.glass_light(r, radius); }
                    if let Some(v) = progress { p.music_progress(wave, v, true); }
                    else { p.aurora_bars(wave, true); }
                }).is_err() { self.redraw(); }
            return;
        }
        if (!state.scrolling && state.progress.is_none()) || now.saturating_sub(state.last_full) >= 1000 {
            self.redraw();
            return;
        }
        let offset = marquee_offset(state.width, state.area.w, now.saturating_sub(state.started));
        if state.progress.is_some() && progress.is_none() { self.redraw(); return; }
        state.progress = progress;
        if state.progress.is_none() && (offset - state.last_offset).abs() < 0.01 { return; }
        state.last_offset = offset;
        let theme = self.cfg.current.active_theme();
        let region = state.area;
        let result = draw_region(self.visual.content_surface(), &self.dev.dwrite, &self.text,
            theme, self.monitor.scale, region, |p| {
                if let Some((r, radius)) = state.glass { p.glass_light(r, radius); }
                if let Some(v) = state.progress { draw_mini_music_progress(p, state.area, v, state.playing); }
                paint_marquee(p, theme, state);
            });
        if result.is_err() {
            // Fall back to a full refresh; retry no faster than the normal clock tick.
            state.scrolling = false;
            state.progress = None;
            self.update_tick();
        }
    }

    fn shows_clock(&self) -> bool {
        matches!(self.size, SizeClass::Slim | SizeClass::MicroMusic | SizeClass::Idle | SizeClass::Collapsed | SizeClass::Music | SizeClass::Expanded)
    }

    /// Use the panel rate again as soon as the tab marker settles.
    fn update_tick(&mut self) {
        let music_visible = !self.paused && self.presence != Presence::Hidden && self.is_live()
            && ((self.size == SizeClass::Expanded)
                || self.size == SizeClass::MicroMusic
                || matches!(self.size, SizeClass::Collapsed | SizeClass::Music));
        if !music_visible || (matches!(self.size, SizeClass::Music | SizeClass::Collapsed) && self.mini_marquee.progress.is_some() && !self.mini_marquee.playing) { crate::ui::painter::reset_music_wave(); }
        let want = if !self.paused && self.presence != Presence::Hidden && self.size == SizeClass::Expanded {
            let panel = self.panels[self.active].tick_ms().map(|ms| ms.max(33));
            // Weather follows existing panel/clock paints; no independent full-panel redraw.
            let panel = if music_visible { Some(panel.unwrap_or(33).min(33)) } else { panel };
            if self.tab_slide.running() { Some(panel.unwrap_or(crate::ui::ANIMATION_FRAME_MS).min(crate::ui::ANIMATION_FRAME_MS)) } else { panel }
        } else {
            None
        };
        let activity = matches!(self.size, SizeClass::Idle | SizeClass::Collapsed | SizeClass::Music)
            && (self.is_live() || self.panels.iter().any(|p| p.countdown().is_some()));
        let covered = matches!(self.size, SizeClass::Slim | SizeClass::MicroMusic) && !self.visual.is_seen();
        let idle = if !covered && !self.paused && self.presence != Presence::Hidden && (self.shows_clock() || activity) && !(self.size == SizeClass::Expanded && want.is_some()) {
            let counting = self.size != SizeClass::Slim && (activity || self.panels.iter().any(|p| p.countdown().is_some()));
            Some(if matches!(self.size, SizeClass::MicroMusic | SizeClass::Music | SizeClass::Collapsed) && self.is_live() && (self.size == SizeClass::MicroMusic || self.mini_marquee.playing || self.mini_marquee.scrolling) {
                crate::ui::ANIMATION_FRAME_MS
            } else if counting { COUNTDOWN_MS } else { clock::delay_now() })
        } else { None };
        let hwnd = self.hwnd();
        // Do not restart a running animation timer on every paint. Slow clock
        // timers retain their minute-aligned scheduling.
        unsafe {
            if self.tick_interval != want {
                self.tick_interval = match want {
                    Some(ms) if SetTimer(Some(hwnd), TIMER_TICK, ms, None) != 0 => Some(ms),
                    _ => { let _ = KillTimer(Some(hwnd), TIMER_TICK); None }
                };
            }
            if self.idle_interval != idle || idle.is_some_and(|ms| ms != crate::ui::ANIMATION_FRAME_MS) {
                self.idle_interval = match idle {
                    Some(ms) if SetTimer(Some(hwnd), TIMER_IDLE, ms, None) != 0 => Some(ms),
                    _ => { let _ = KillTimer(Some(hwnd), TIMER_IDLE); None }
                };
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let place = None; // All visible audio bars use the shared endpoint meter.
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live_color());
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live_color());
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) || matches!(e, AppEvent::Weather { .. }) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        self.tab_slide = TabSlide::default();
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        overlay::set_click_through(self.hwnd(), false);
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        taskbar::tray::island::open(self.tx.clone());
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.opening_press = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        taskbar::tray::island::close();
        self.system_status = None;
        self.tray_row.clear();
        self.dwell.block_until_leave();
        self.end_tab_drag();
        self.dragging = None;
        self.bar_drag = None;
        self.glide = Default::default();
        self.stop_glide();
        self.press = None;
        self.pressed_in = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        self.tick_interval = None;
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        self.with_active(|p, ctx| p.on_close(ctx));
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("collapse failed: {e}"));
        }
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(PanelId::Controls),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
        }
    }

    /// Opened by the pointer: the calendar instead of an empty Music tab.
    fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        let playing = self.panels.iter().any(|p| p.live_color().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let to = step_tab(self.active, self.panels.len(), step);
        if to != self.active {
            self.select_tab(self.panels[to].id());
        }
    }

    fn select_tab(&mut self, id: PanelId) {
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.glide = Default::default();
        self.stop_glide();
        if !matches!(self.tab_drag, Some((_, _, true))) {
            self.tab_slide.start(self.active, idx, Self::now_ms());
        }
        self.active = idx;
        if id == PanelId::Controls { self.system_status = None; }
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
    }

    /// Moves the pressed tab to the place under the pointer.
    fn drag_tab(&mut self, x: f32) {
        let Some((id, start, moved)) = self.tab_drag else { return };
        // A shaky click is still a click.
        if !moved && (x - start).abs() < 6.0 {
            return;
        }
        self.tab_drag = Some((id, start, true));
        self.tab_slide = TabSlide::default();
        // The dragged tab is the open one, so the island comes back to it.
        if !moved {
            self.select_tab(id);
        }
        let under = self.hits.iter().find_map(|h| match h.action {
            Action::SelectTab(t) if x >= h.rect.x && x < h.rect.x + h.rect.w => Some(t),
            _ => None,
        });
        let at = |t| self.panels.iter().position(|p| p.id() == t);
        let (Some(from), Some(to)) = (at(id), under.and_then(at)) else { return };
        if from == to {
            return;
        }
        let active = self.panels[self.active].id();
        let panel = self.panels.remove(from);
        self.panels.insert(to, panel);
        self.active = self.panels.iter().position(|p| p.id() == active).unwrap_or(0);
        self.redraw();
    }

    /// Lets go of a tab and saves the new order; whether it had been dragged.
    fn end_tab_drag(&mut self) -> bool {
        let Some((_, _, moved)) = self.tab_drag.take() else { return false };
        if moved {
            let shown: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            let list = crate::panels::reordered(&self.cfg.current.panels, &shown);
            let toml = crate::settings::edit::toml_array(&list);
            let version = config::PANELS_VERSION.to_string();
            match crate::settings::edit::save_keys("", &[("panels", &toml), ("panels_version", &version)]) {
                Ok(_) => {
                    self.cfg.current.panels = list;
                    crate::settings::window::reread();
                }
                Err(e) => log::debug(&e),
            }
        }
        moved
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        if self.size.is_popup() && matches!(a, Action::SetVolume(_)) {
            self.popup_audio_action(&a);
        } else {
            self.panel_action(&a);
        }
    }

    fn popup_audio_action(&mut self, action: &Action) {
        let result = (|| -> windows::core::Result<Option<(f32, bool)>> {
            let audio = crate::controls::audio::Audio::new()?;
            match action {
                Action::SetVolume(f) => audio.set_volume(*f)?,
                Action::ToggleMute => if let Some((_, muted)) = audio.volume() { audio.set_speaker_mute(!muted)?; },
                _ => return Ok(None),
            }
            Ok(audio.volume())
        })();
        match result {
            Ok(Some((level, muted))) => self.push_popup(PopupKind::Volume { level, muted }),
            Ok(None) => {},
            Err(e) => log::debug(&format!("popup volume: {e}")),
        }
    }

    fn panel_action(&mut self, a: &Action) {
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.redraw();
        }
        self.glide_request();
    }

    /// A click that scrolls (the month buttons) glides there.
    fn glide_request(&mut self) {
        use crate::ui::glide::Request;
        match self.panels[self.active].glide_request() {
            Some(Request::By(by)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.shift(by, info.max());
                self.start_glide();
            }
            Some(Request::Stop) => self.glide = Default::default(),
            None => {}
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once.
                *id == PanelId::Search && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::ToggleGameMode => {
                let value = if self.cfg.current.island.game_mode { "false" } else { "true" };
                match crate::settings::edit::save_key("island", "game_mode", value) {
                    Ok(_) => self.reload_config(),
                    Err(e) => self.push_popup(PopupKind::Error(e)),
                }
                false
            }
            Action::OpenSystem => {
                let detail = self.system_status.as_ref().and_then(|(_, k)| system_detail(k));
                self.select_tab(PanelId::Controls);
                detail.is_some_and(|a| self.with_active(|p, ctx| p.on_action(&a, ctx)))
            }
            Action::OpenTray => {
                self.select_tab(PanelId::Controls);
                self.with_active(|p, ctx| p.on_action(&Action::Ctl(crate::controls::panel::CtlAction::TrayPage), ctx))
            }
            Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(id)) => {
                self.select_tab(PanelId::Controls);
                self.with_active(|p, ctx| p.on_action(&Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(*id)), ctx))
            }
            Action::OpenAgenda => {
                self.select_tab(PanelId::Calendar);
                false
            }
            Action::Update => {
                self.install_update();
                false
            }
            #[allow(unreachable_patterns)]
            a => self.with_active(|p, ctx| p.on_action(a, ctx)),
        };
        if redraw {
            self.redraw();
        }
        self.glide_request();
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        if let AppEvent::Media(ref snap) = e {
            crate::window::pip::media(snap.as_ref());
            if !self.game_active {
                unsafe { SetTimer(Some(self.hwnd()), TIMER_PIP, 1000, None); }
                crate::window::pip::refresh(self.hwnd(), !self.paused && self.presence != Presence::Hidden);
            }
        }
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::NativeButtons(id, span) => taskbar::native::buttons(id, span),
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::WorkArea => {
                self.follow_work_area();
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_AREA, AREA_AGAIN_MS, None);
                }
            }
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::FileFly(n) => {
                self.on_filefly(&n);
                self.route_to_panels(&AppEvent::FileFly(n));
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::AppIcon { aumid, size, pixels } => {
                crate::ui::app_icons::add(&self.dev, aumid.clone(), size, &pixels);
                self.route_to_panels(&AppEvent::AppIcon { aumid, size, pixels });
                self.redraw();
            }
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::BluetoothDisconnected { name } if self.cfg.current.popups.bluetooth_gone => {
                self.push_popup(PopupKind::BluetoothGone { name });
            }
            AppEvent::WifiChanged { name, connected } if self.cfg.current.popups.wifi => {
                self.push_popup(PopupKind::Wifi { name, connected });
            }
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Weather { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
            | AppEvent::NotificationAccess(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::BluetoothDisconnected { .. }
            | AppEvent::WifiChanged { .. }
            => {}
            AppEvent::IslandTray(generation, icons) => {
                if taskbar::tray::island::install(generation, icons) {
                    let old = std::mem::take(&mut self.tray_row);
                    self.tray_row = taskbar::island_tray().into_iter().take(4).map(|item| {
                        let source = item.icon.as_ref().map(|h| h.handle().0 as isize);
                        let bitmap = old.iter()
                            .find(|cached| cached.id == item.id && cached.source == source && cached.exe == item.exe)
                            .map(|cached| cached.bitmap.clone())
                            .unwrap_or_else(|| item.bitmap(&self.dev, 24));
                        TrayBitmap { id: item.id, source, exe: item.exe, bitmap }
                    }).collect();
                    self.route_to_panels(&AppEvent::TrayChanged);
                    if self.size == SizeClass::Expanded { self.redraw(); }
                }
            }
            AppEvent::TrayChanged => self.route_to_panels(&e),
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
    }



    /// Windows' accent colour may have changed: the themes that follow it get
    /// the new one, with no restart.
    fn follow_windows_accent(&mut self) {
        if !self.cfg.current.general.windows_accent || !config::accent::set(config::accent::read()) {
            return;
        }
        if self.cfg.reload(&self.config_text).is_ok() {
            self.apply_config();
            self.redraw();
        }
        crate::settings::window::reread();
    }



    fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        let theme = if let Some((sky, day)) = self.weather_tint.filter(|_| self.cfg.current.island.weather_colors) {
            crate::config::Theme { tint: weather_palette(sky, day, theme.text), ..theme }
        } else { theme };
        let config::Rgba(r, g, b, a) = theme.tint;
        // Increase chroma around the original luminance, keeping text legible.
        let luma = (r as f32 * 0.30 + g as f32 * 0.59 + b as f32 * 0.11).round();
        let neutral = r.max(g).max(b) - r.min(g).min(b) < 12;
        let gain = if luma < 128.0 { 9.0 } else { 2.0 };
        let fresh = |v: u8| (luma + (v as f32 - luma) * 1.24 + gain).clamp(0.0, 255.0) as u8;
        let (r, g, b) = if neutral {
            (fresh(r).saturating_sub(13), fresh(g).saturating_sub(6), fresh(b).saturating_add(16))
        } else { (fresh(r), fresh(g), fresh(b)) };
        config::Theme { backdrop: config::Backdrop::Glass,
            tint: config::Rgba(r, g, b, a.clamp(148, 205)), ..theme }
    }

    fn set_island_theme(&mut self) {
        let theme = self.island_theme();
        taskbar::sync_island_theme(&theme);
        if let Err(e) = self.visual.set_theme(&theme) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        if want != self.tinted {
            self.tinted = want;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        }
        self.compact_refresh_at = None;
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        crate::music::session::set_player(&self.cfg.current.music.player);
        self.tray.set_visible(tray_visible(&self.cfg.current));
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        taskbar::sync_island_theme(&self.island_theme());
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            self.tab_slide = TabSlide::default();
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.update_game_lock();
        (self.fullscreen, self.presence) = self.screen_state();
        if self.size != SizeClass::Expanded && !self.size.is_popup() {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
        self.redraw();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;

        self.keep_room();
        taskbar::set_paused(paused);
        if paused {
            self.waiting.extend(self.popups.clear());
            unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP); }
            if self.size.is_popup() { self.close_popup(); }
            self.collapse();
        }
        if !paused { self.on_foreground(); }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Keep polling while hidden so a game leaving fullscreen restores the overlay.
    fn apply_visibility(&mut self) {
        let show = !self.paused && !self.game_active && (self.presence != Presence::Hidden || self.popups.showing_notification());
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        self.set_polling(polls(show || self.game_active, self.paused, self.presence, follow, self.monitor_count));
        self.update_tick();
        for p in self.panels.iter_mut() {
            p.on_visibility(show || (!self.paused && p.id() == PanelId::Notifications));
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current, Some(&self.monitor.id)) {
            self.monitor = m;
        }
        if let Err(e) = self.place(self.size, false) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::filefly::drop::set_tabs(has(PanelId::FileFly), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        // Maximized detection is always needed for Liquid Drop.
        foreground::start(self.hwnd());
    }

    fn update_game_lock(&mut self) -> bool {
        let active = self.cfg.current.island.game_mode && monitors::game_mode_active();
        if active == self.game_active { return false; }
        self.game_active = active;
        taskbar::set_game_lock(active);
        if active {
            crate::window::pip::close();
            unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_PIP); }
        } else {
            // Restart the normal video-preview lifecycle only after leaving fullscreen.
            unsafe { SetTimer(Some(self.hwnd()), TIMER_PIP, 1000, None); }
        }
        true
    }

    fn screen_state(&self) -> (bool, Presence) {
        let screen = self.monitor.rect;
        let windows = foreground::app_windows(screen);
        let (fullscreen, maximized) = foreground::island_screen_state(&windows, screen);
        (fullscreen, if fullscreen || maximized { Presence::Slim } else { Presence::Normal })
    }

    fn on_foreground(&mut self) {
        let game_changed = self.update_game_lock();
        if self.cfg.current.general.follow == FollowMode::Auto && self.monitor_count > 1
            && self.size != SizeClass::Expanded && !self.size.is_popup() && !self.pressed_in
            && self.dragging.is_none() && self.bar_drag.is_none() && self.tab_drag.is_none()
        {
            if let Some(m) = choose_monitor(&self.cfg.current, Some(&self.monitor.id)) {
                if m != self.monitor {
                    self.monitor = m;
                    if let Err(e) = self.place(self.size, false) {
                        log::debug(&format!("monitor placement failed: {e}"));
                    }
                    self.redraw();
                }
            }
        }
        self.fullscreen_checked_at = Self::now_ms();
        let (fullscreen, new) = self.screen_state();
        let changed = fullscreen != self.fullscreen;
        self.fullscreen = fullscreen;
        // Passive fullscreen changes must never raise the overlay above the foreground window.
        if new == self.presence && !game_changed && !changed {
            self.keep_room();
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        self.keep_room();
        if self.size.is_popup() && self.popups.current(Self::now_ms()).is_some() {
            self.show_current_popup();
            if new == Presence::Hidden { self.come_to_front(); }
            self.apply_visibility();
            return;
        }
        if new == Presence::Hidden {
            self.waiting.extend(self.popups.clear());
            unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP); }
            if self.size.is_popup() { self.close_popup(); }
            self.collapse();
        } else if new == Presence::Slim && self.size == SizeClass::Expanded && !game_changed {
            self.collapse();
        } else if self.size != SizeClass::Expanded {
            let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            // Coming back from hidden: jump, don't animate from a stale shape.
            if let Err(e) = self.place(self.rest_size(), !was_hidden) {
                log::debug(&format!("presence place failed: {e}"));
            } else {
                self.redraw();
                if was_hidden {
                    let _ = self.visual.set_content_opacity(1.0);
                } else {
                    let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
                }
            }
        }
        let _ = self.visual.set_bars(None);
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        if self.paused { return; }
        let now = Self::now_ms();
        // Borderless video can change state without a foreground event.
        if now.saturating_sub(self.fullscreen_checked_at) >= 1500 {
            self.fullscreen_checked_at = now;
            if self.screen_state() != (self.fullscreen, self.presence)
                || self.game_active != (self.cfg.current.island.game_mode && monitors::game_mode_active()) {
                self.on_foreground();
                taskbar::on_foreground();
            } else {
                // Explorer can reset auto-hide while the foreground HWND
                // and the island's monitor stay unchanged.
                taskbar::visibility::foreground();
            }
        }
        if self.game_active { return; }
        if self.dragging.is_some() || self.bar_drag.is_some() || self.tab_drag.is_some() || self.pressed_in || self.opening_press {
            return;
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON, VK_MBUTTON};
        let pressed = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter()
            .any(|key| (unsafe { GetAsyncKeyState(key.0 as i32) }) < 0);
        // HTTRANSPARENT alone does not reliably forward to another process.
        // The oversized animation frame must be transparent outside its body.
        let interactive = self.presence != Presence::Hidden
            && (self.presence != Presence::Slim || self.fullscreen || self.size == SizeClass::Expanded || self.size.is_popup())
            && (!self.size.is_popup() || self.popups.current(now).is_some_and(|k| system_popup(k) || matches!(k, PopupKind::Notification { .. })))
            && self.pointer_on_body(pt.x, pt.y);
        if !interactive {
            overlay::set_click_through(self.hwnd(), true);
        } else if !pressed {
            overlay::set_click_through(self.hwnd(), false);
        }
        if self.size != SizeClass::Expanded && !self.size.is_popup() {
            if matches!(self.size, SizeClass::Slim | SizeClass::MicroMusic) {
                // Let the browser tab beneath the strip become readable before
                // the click. The top edge opens the cards immediately.
                let over = self.target_rect.contains(pt.x, pt.y);
                let visible = self.fullscreen || !over || (!pressed && self.hot_zone().contains(pt.x, pt.y));
                if visible != self.visual.is_seen() {
                    if visible { self.redraw(); }
                    let _ = self.visual.set_seen(visible, true);
                    self.update_tick();
                }
            }
            if pressed {
                self.dwell.block_until_leave();
                return;
            }
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = 0;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        if inside && self.popups.current(now).is_some_and(|k| system_popup(k) || matches!(k, PopupKind::Notification { .. })) {
            return;
        }
        if self.dwell.update(inside, now, delay) {
            self.pick_first_tab();
            let ids: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            self.active = tab_on_open(self.popups.current(now), &ids, self.active);
            if self.popups.current(now).is_none() {
                if let Some(i) = self.panels.iter().position(|p| p.id() == PanelId::Notifications && p.strip_indicator().is_some()) {
                    self.active = i;
                }
            }
            self.expand();
            return;
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        if !inside {
            self.follow_cursor();
        }
    }

    /// Moves the island to the cursor's monitor when it follows the cursor.
    fn follow_cursor(&mut self) {
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => unsafe {
                // Release the single-instance mutex so the new copy can start.
                let _ = CloseHandle(self.mutex);
                self.mutex = HANDLE::default();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                self.quit();
            },
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Ready(o) => o.version.clone(),
            _ => String::new(),
        };
        if update::note(s) {
            self.note(GLYPH_UPDATE, tr("Update ready"), &trf("{}: open the island and click Update", &[&version]));
        }
        crate::settings::window::refresh();
        self.redraw();
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, tr("Not set up"), tr("Permission wasn't given")),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(trf("Notifications couldn't be set up: {}", &[e]))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_)), crate::window::tray::wants_dark_menu(self.cfg.current.active_theme())) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            self.target_rect
        } else if !self.size.is_popup() {
            let r = self.target_rect;
            if self.presence == Presence::Slim && !self.fullscreen {
                // The browser still owns all clicks on its tab strip.
                RectI { bottom: r.top + 2, ..r }
            } else { r }
        } else {
            let px = |d: f32| (d * self.monitor.scale).round() as i32;
            catch_zone(self.target_rect, self.area.top, self.monitor.rect.top, px(BAR_CLEAR_DIP), px(BAR_CATCH_DIP))
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    /// Makes the field show `want` where the composition was: Backspace
    /// over the part that changed, then the rest typed, as keys would.
    fn ime_retype(&mut self, want: &str) {
        let (back, add) = ime_steps(&self.ime_typed, want);
        let mut changed = false;
        for _ in 0..back {
            changed |= self.with_active(|p, ctx| p.on_key(VK_BACK, ctx));
            changed |= self.with_active(|p, ctx| p.on_char('\u{8}', ctx));
        }
        for c in add.chars() {
            changed |= self.with_active(|p, ctx| p.on_char(c, ctx));
        }
        self.ime_typed = want.to_string();
        if changed {
            self.redraw();
        }
    }

    /// Shared geometry for native hit testing and cross-process click-through.
    fn pointer_on_body(&self, x: i32, y: i32) -> bool {
        if !self.target_rect.contains(x, y) { return false; }
        if self.size != SizeClass::Expanded && !self.size.is_popup() && !self.hot_zone().contains(x, y) {
            return false;
        }
        let inset = (crate::layout::shoulder_dip(&self.cfg.current.island, self.size) * self.monitor.scale).round() as i32;
        let body = self.target_rect;
        let radius = corner_radius(&self.cfg.current.island, self.size, self.monitor.scale);
        let dx = (x - body.left - inset).min(body.right - 1 - x - inset) as f32;
        let dy = (if inset > 0 { body.bottom - 1 - y } else { (y - body.top).min(body.bottom - 1 - y) }) as f32;
        if dx < 0.0 || (radius - dx).max(0.0).powi(2) + (radius - dy).max(0.0).powi(2) > radius * radius {
            return false;
        }
        true
    }

    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            windows::Win32::UI::WindowsAndMessaging::WM_NCHITTEST => {
                use windows::Win32::UI::WindowsAndMessaging::HTTRANSPARENT;
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                if !self.pointer_on_body(x, y) { return Some(LRESULT(HTTRANSPARENT as isize)); }
                None
            }
            WM_APP_EVENT => {
                self.tx.begin_drain();
                let start = Self::now_ms();
                for _ in 0..32 {
                    let Ok(e) = self.rx.try_recv() else { return Some(LRESULT(0)); };
                    self.on_event(e);
                    if Self::now_ms().saturating_sub(start) >= 6 { break; }
                }
                // Yield to input; if more events arrived they share this wake.
                self.tx.wake();
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                taskbar::native::settings_changed();
                // The colours changed (the accent too): look again in a moment.
                if colours_changed(lparam) {
                    if self.cfg.current.general.windows_accent {
                        unsafe {
                            SetTimer(Some(self.hwnd()), TIMER_ACCENT, ACCENT_WAIT_MS, None);
                        }
                    } else {
                        // Forgotten, so switching the option on later reads the new one.
                        config::accent::set(None);
                    }
                }
                // A bar along the top came, went or moved: the island goes below it.
                if wparam.0 == windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA.0 as usize {
                    self.follow_work_area();
                    self.on_foreground();
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                self.finish_shrink();
                Some(LRESULT(0))
            }
            crate::events::WM_APP_NATIVE_VISIBILITY => {
                taskbar::visibility::on_message();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == taskbar::native::TIMER_LAYOUT => {
                unsafe { let _ = KillTimer(Some(self.hwnd()), taskbar::native::TIMER_LAYOUT); }
                taskbar::native::layout_changed();
                Some(LRESULT(0))
            }
            crate::events::WM_APP_NATIVE_TASKBAR => {
                taskbar::native::on_message();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                foreground::acknowledge();
                // Once more in a moment: some change after they have said so.
                self.recheck_looks = RECHECK_LOOKS;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                    SetTimer(Some(self.hwnd()), TIMER_RECHECK, RECHECK_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.size != SizeClass::Expanded && !self.size.is_popup() => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.size != SizeClass::Expanded && !self.size.is_popup() => {
                if self.cursor_inside() {
                    self.pick_first_tab();
                    self.expand();
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                    self.opening_press = true;
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.size == SizeClass::Expanded && self.grab_bar(lparam) => Some(LRESULT(0)),
            WM_MOUSEMOVE if self.bar_drag.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.drag_bar(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.opening_press => {
                self.opening_press = false;
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.bar_drag.is_some() => {
                self.bar_drag = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                if !self.cursor_inside() {
                    self.schedule_collapse();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.opening_press = false;
                let (x, y) = self.dip_from_lparam(lparam);
                if matches!(hit_test(&self.hits, x, y).map(|h| &h.action), Some(Action::OpenSystem)) {
                    let (px, py) = self.island_px(lparam);
                    self.on_click(px, py);
                    self.opening_press = true;
                    return Some(LRESULT(0));
                }
                if self.size == SizeClass::Expanded && over_tabs(y) && !touch::from_finger()
                    && let Some(hit) = hit_test(&self.hits, x, y)
                {
                    self.hover.set_pointer(Some((x, y)));
                    self.hover.set_pressed(Some(hit.rect));
                    self.refresh_toolbar();
                }
                // A mouse may drag a tab; a finger swipes between them.
                if self.size == SizeClass::Expanded && !touch::from_finger() {
                    if let Some(Action::SelectTab(id)) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                        self.tab_drag = Some((id, x, false));
                        self.press = None;
                        self.touch = None;
                        unsafe {
                            SetCapture(self.hwnd());
                        }
                        return Some(LRESULT(0));
                    }
                }
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, over_tabs(y) || hit_test(&self.hits, x, y).is_some_and(|h| matches!(&h.action, Action::SelectTab(_)))));
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_ACCENT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_ACCENT);
                }
                self.follow_windows_accent();
                Some(LRESULT(0))
            }
            WM_APP_FRAME => {
                self.glide_frame();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_AREA => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_AREA);
                }
                self.follow_work_area();
                None
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                if matches!(self.size, SizeClass::Slim | SizeClass::MicroMusic) && !self.visual.is_seen() {
                    return Some(LRESULT(0));
                }
                if !self.paused && self.presence != Presence::Hidden && matches!(self.size, SizeClass::Slim | SizeClass::MicroMusic | SizeClass::Idle | SizeClass::Collapsed | SizeClass::Music | SizeClass::Expanded) {
                    if self.frames.is_none() && (self.size == SizeClass::MicroMusic ||
                        (self.mini_marquee.progress.is_some() && matches!(self.size, SizeClass::Collapsed | SizeClass::Music))) {
                        self.tick_marquee();
                    } else { self.redraw(); }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_RECHECK => {
                self.recheck_looks = self.recheck_looks.saturating_sub(1);
                if self.recheck_looks == 0 {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_RECHECK);
                    }
                }
                self.on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // A keyboard that composes shows what it puts together in a box of
            // its own, away from our drawn field. The box is turned off and
            // the composition is typed into the field as it changes.
            WM_IME_SETCONTEXT => {
                let lp = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                Some(unsafe { DefWindowProcW(self.hwnd(), msg, wparam, lp) })
            }
            WM_IME_STARTCOMPOSITION if self.size == SizeClass::Expanded => {
                self.ime_typed.clear();
                Some(LRESULT(0))
            }
            WM_IME_COMPOSITION if self.size == SizeClass::Expanded => {
                let flags = lparam.0 as u32;
                if flags & GCS_RESULTSTR.0 != 0 {
                    let done = ime_string(self.hwnd(), GCS_RESULTSTR);
                    self.ime_retype(&done);
                    self.ime_typed.clear();
                }
                if flags & GCS_COMPSTR.0 != 0 || flags & GCS_RESULTSTR.0 == 0 {
                    // Nothing named: the composition was taken back.
                    let now = if flags & GCS_COMPSTR.0 != 0 { ime_string(self.hwnd(), GCS_COMPSTR) } else { String::new() };
                    self.ime_retype(&now);
                }
                Some(LRESULT(0))
            }
            WM_IME_ENDCOMPOSITION if self.size == SizeClass::Expanded => {
                // Ended with nothing given: what was shown goes.
                self.ime_retype("");
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) => self.toggle_search(),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                // Over the tabs it goes from tab to tab: down is the next one.
                if over_tabs(y) || hit_test(&self.hits, x, y).is_some_and(|h| matches!(&h.action, Action::SelectTab(_))) {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if let Some(info) = self.scroll.filter(|i| i.over(x, y)).filter(|_| self.panels[self.active].smooth_wheel() && crate::ui::hover::animations_on()) {
                    // The tab glides to where the turn takes it; a turn in the
                    // middle of a glide carries on from the speed it has.
                    if !self.glide.moving() {
                        self.glide.jump(info.offset);
                    }
                    if info.bar {
                        self.glide.wheel(delta, info.step * crate::ui::glide::BOOST, info.max());
                    } else {
                        // Pages (months, Quick Controls' tiles) snap one by one.
                        self.glide.wheel_pages(delta, info.step, info.max(), crate::ui::glide::now_ms());
                    }
                    self.start_glide();
                    return Some(LRESULT(0));
                }
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_TOP + TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.hover.set_pressed(None);
                self.refresh_toolbar();
                self.end_tab_drag();
                if std::mem::take(&mut self.pressed_in) && self.with_active(|p, ctx| p.on_press_end(false, ctx)) {
                    self.redraw();
                }
                self.dragging = None;
                self.bar_drag = None;
                self.press = None;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if self.touch.take().is_some() && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.tab_drag.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_tab(x);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                if self.size == SizeClass::Expanded && !touch::from_finger() {
                    let (x, y) = self.dip_from_lparam(lparam);
                    self.hover.set_pointer(Some((x, y)));
                    if self.panels[self.active].update_hint(Some((x, y))) { self.redraw(); }
                    let old = self.toolbar_state().hot;
                    self.apply_hover();
                    if old != self.toolbar_state().hot { self.redraw(); }
                    // The pointer over a scrolling tab shows its bar.
                    if self.scroll.is_some_and(|i| i.over(x, y)) && Self::now_ms().saturating_sub(self.bar_woke) > BAR_WAKE_MS {
                        self.sync_scrollbar(self.scroll, true);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.hover.set_pointer(None);
                if self.size == SizeClass::Expanded && self.panels[self.active].update_hint(None) { self.redraw(); }
                self.refresh_toolbar();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if !self.pressed_in && self.dragging.is_none() && self.touch.is_none() && self.tab_drag.is_none() && self.bar_drag.is_none() && !held_open(self.held_until, Self::now_ms()) && !self.cursor_inside() && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_STATUS => {
                unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_STATUS); }
                if self.system_status.take().is_some() { self.redraw(); }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                if self.size.is_popup() && self.dragging.is_some() && !self.popups.showing_notification() {
                    self.popups.extend_current(Self::now_ms(), 1500);
                    unsafe { SetTimer(Some(self.hwnd()), TIMER_POPUP, 1500, None); }
                } else {
                    self.show_current_popup();
                }
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP if self.size.is_popup() => {
                if self.dragging.is_some() {
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe { let _ = ReleaseCapture(); }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                if matches!(hit_test(&self.hits, x, y).map(|h| &h.action), Some(Action::ToggleMute)) {
                    self.popup_audio_action(&Action::ToggleMute);
                    return Some(LRESULT(0));
                }
                if let Some(k) = self.popups.current(Self::now_ms()).filter(|k| system_popup(k)) {
                    let detail = system_detail(k);
                    self.open_controls();
                    if self.size == SizeClass::Expanded && let Some(action) = detail {
                        self.panel_action(&action);
                    }
                    return Some(LRESULT(0));
                }
                if let Some(id) = app_of_popup(self.popups.current(Self::now_ms())).map(str::to_owned) {
                    // Checked and opened as a shell item, never as a command line.
                    crate::taskbar::pins::launch_app(&id);
                    self.waiting.extend(self.popups.clear());
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                    }
                    overlay::set_click_through(self.hwnd(), true);
                    // The app is coming: the island doesn't open under the pointer.
                    self.dwell.block_until_leave();
                    self.close_popup();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                self.hover.set_pressed(None);
                self.refresh_toolbar();
                if self.tab_drag.is_some() {
                    // Saved before letting go, as with sliders below.
                    let moved = self.end_tab_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if !moved {
                        let (x, y) = self.island_px(lparam);
                        self.on_click(x, y);
                    } else if !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    return Some(LRESULT(0));
                }
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    let redraw = self.with_active(|p, ctx| p.on_press_end(true, ctx));
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if redraw {
                        self.redraw();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PIP => {
                if !self.game_active && !crate::window::pip::refresh(self.hwnd(), !self.paused && self.presence != Presence::Hidden) {
                    unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_PIP); }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if !self.paused && self.presence != Presence::Hidden && self.size == SizeClass::Expanded && self.frames.is_none() {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // The tray icon's menu, also when that icon is hidden (#22).
            WM_RBUTTONUP => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(id))) = hit_test(&self.hits, x, y).map(|h| &h.action) {
                    let action = Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(*id));
                    self.select_tab(PanelId::Controls);
                    self.panel_action(&action);
                    return Some(LRESULT(0));
                }
                self.show_app_menu();
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP {
                    self.show_app_menu();
                } else if matches!(mouse, WM_LBUTTONUP | 0x203 | 0x400 | 0x401) {
                    // Left click activates the notch; right click owns the
                    // tray menu, matching the normal Windows tray contract.
                    self.open_controls();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                taskbar::on_displays_changed();
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::tray::island::close();
        crate::window::pip::close();
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// The composing keyboard's string of this kind (what it is putting
/// together, or what it gives).
fn ime_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let ctx = ImmGetContext(hwnd);
        if ctx.is_invalid() {
            return String::new();
        }
        let bytes = ImmGetCompositionStringW(ctx, kind, None, 0);
        let mut buf = vec![0u16; (bytes.max(0) as usize).div_ceil(2)];
        if !buf.is_empty() {
            ImmGetCompositionStringW(ctx, kind, Some(buf.as_mut_ptr().cast()), bytes as u32);
        }
        let _ = ImmReleaseContext(hwnd, ctx);
        String::from_utf16_lossy(&buf)
    }
}

/// How to get from what is typed (`shown`) to `want`: how many characters
/// to take back, then what to type. Only the part that differs is redone.
fn ime_steps(shown: &str, want: &str) -> (usize, String) {
    let same = shown.chars().zip(want.chars()).take_while(|(a, b)| a == b).count();
    (shown.chars().count() - same, want.chars().skip(same).collect())
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor(cfg: &Config, current: Option<&str>) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    if cfg.general.follow == FollowMode::Auto {
        return monitors::pick_auto(&list, cfg.general.fixed_monitor.as_deref(), current, |m| {
            let (full, max) = foreground::screen_state(&foreground::app_windows(m.rect), m.rect);
            full || max
        }).cloned();
    }
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# Hwiniland settings. Empty = all defaults. See README for every option.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// `WM_SETTINGCHANGE` says "ImmersiveColorSet" when Windows' colours change.
fn colours_changed(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    unsafe { windows::core::PCWSTR(lparam.0 as *const u16).to_string().is_ok_and(|s| s == "ImmersiveColorSet") }
}

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether the cursor poll runs: while the island shows, and while a
/// fullscreen app hides it on one screen, so it can follow the cursor to another.
fn polls(shown: bool, paused: bool, presence: Presence, _follow: bool, _monitors: usize) -> bool {
    !paused && (shown || presence == Presence::Hidden)
}

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// The tab to open with `active` last used, and whether the calendar stands
/// in for Music: it does while nothing plays, until music is back.
fn first_tab(active: usize, music: Option<usize>, calendar: Option<usize>, playing: bool, stood_in: bool) -> (usize, bool) {
    match (music, calendar) {
        (Some(m), Some(c)) if active == m && !playing => (c, true),
        (Some(m), Some(c)) if active == c && playing && stood_in => (m, false),
        _ => (active, stood_in),
    }
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
/// Whether the island is solid: asked for, and closed (open, it stays glass).
fn solid_closed(on: bool, size: SizeClass) -> bool {
    on && size != SizeClass::Expanded
}

/// Weather takes precedence over album tint when a current reading exists.
fn draw_weather_vfx(p: &mut Painter, area: RectF, sky: crate::widgets::sky::Sky, day: bool, now: u64, rim: crate::config::Rgba) {
    use crate::widgets::sky::Sky;
    use crate::config::Rgba;
    use windows::Foundation::Numerics::Vector2;
    // Keep the weather layer graphic and restrained, like iOS Lock Screen:
    // crisp strokes, no blurred bands, and no geometry reaching the rounded
    // edge of the island.
    let r = area.inset(12.0);
    if r.w < 32.0 || r.h < 16.0 { return; }
    let animate = crate::ui::hover::animations_on();
    let count = 5;
    p.push_clip(r);
    for i in 0..count {
        let seed = (i as f32 * 0.37 + 0.11).fract();
        let period = 5200 + i as u64 * 700;
        let t = if animate { (now % period) as f32 / period as f32 } else { 0.45 };
        let u = (seed + t * 0.72).fract();
        let ink = Rgba(rim.0, rim.1, rim.2, 76);
        let x = r.x + r.w * seed;
        let y = r.y + r.h * u;
        match sky {
            Sky::Rain | Sky::Storm => {
                let len = 4.0 + (i % 2) as f32 * 2.0;
                p.weather_line(&[Vector2 { x, y }, Vector2 { x: x - 1.2, y: y + len }], 0.75, ink);
            }
            Sky::Snow => {
                p.circle(x, y, 1.35, Rgba(rim.0, rim.1, rim.2, 92));
            }
            Sky::Fog | Sky::Cloudy | Sky::Partly => {
                let y = r.y + r.h * (0.25 + seed * 0.5);
                p.weather_line(&[Vector2 { x: r.x + r.w * seed, y }, Vector2 { x: r.x + r.w * seed + 18.0, y }], 0.8, ink);
            }
            Sky::Clear if day => {
                let y = r.y + r.h * (0.20 + seed * 0.55);
                p.weather_line(&[Vector2 { x: r.x + r.w * seed, y }, Vector2 { x: r.x + r.w * seed + 5.0, y }], 0.75, Rgba(255, 221, 148, 90));
            }
            Sky::Clear => p.circle(x, y, 0.8, ink),
        }
    }
    p.pop_clip();
}

fn weather_palette(sky: crate::widgets::sky::Sky, day: bool, text: crate::config::Rgba) -> crate::config::Rgba {
    use crate::widgets::sky::Sky;
    use crate::config::Rgba;
    let (r, g, b): (u8, u8, u8) = match (sky, day) {
        (Sky::Clear, true) => (89, 57, 19),
        (Sky::Clear, false) => (27, 35, 76),
        (Sky::Partly, true) => (43, 72, 91),
        (Sky::Partly, false) => (38, 46, 76),
        (Sky::Cloudy, _) => (53, 64, 77),
        (Sky::Fog, _) => (65, 72, 76),
        (Sky::Rain, _) => (23, 58, 85),
        (Sky::Snow, _) => (46, 74, 88),
        (Sky::Storm, _) => (57, 37, 79),
    };
    // Keep dark-text custom themes readable too.
    let dark_text = (u16::from(text.0)*3 + u16::from(text.1)*6 + u16::from(text.2))/10 < 128;
    let c = |v: u8| if dark_text { 190 + v / 2 } else { v };
    Rgba(c(r), c(g), c(b), 255)
}

/// `theme` with its tint as one solid colour.
fn solid_of(theme: crate::config::Theme) -> crate::config::Theme {
    let crate::config::Rgba(r, g, b, _) = theme.tint;
    crate::config::Theme { backdrop: crate::config::Backdrop::Solid, tint: crate::config::Rgba(r, g, b, 0xFF), ..theme }
}

/// The thin line's glow: the music's colour, only when the island is asked
/// to take it (Settings, Music); otherwise it keeps its own colour (#7).
#[cfg(test)]
fn slim_glow(music: Option<crate::config::Rgba>, on: bool) -> Option<crate::config::Rgba> {
    music.filter(|_| on).map(|c| crate::config::Rgba(c.0, c.1, c.2, 0xCC))
}

fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fullscreen_hidden_island_still_follows_the_cursor() {
        // Shown: always polls; paused: never; hidden on one of two screens: polls to follow.
        assert!(polls(true, false, Presence::Normal, false, 1));
        assert!(polls(false, false, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Normal, true, 2));
        assert!(polls(false, false, Presence::Hidden, false, 2));
        assert!(polls(false, false, Presence::Hidden, true, 1));
        assert!(polls(false, false, Presence::Hidden, false, 1));
    }

    #[test]
    fn a_composition_is_retyped_only_where_it_changed() {
        // Telex: "vie" then "viee" shows "viê", then "vieet" gives "viêt".
        assert_eq!(ime_steps("", "vie"), (0, "vie".into()));
        assert_eq!(ime_steps("vie", "viê"), (1, "ê".into()));
        assert_eq!(ime_steps("viê", "viêt"), (0, "t".into()));
        assert_eq!(ime_steps("viêt", "việt"), (2, "ệt".into()));
        assert_eq!(ime_steps("việt", ""), (4, String::new()));
        assert_eq!(ime_steps("abc", "abc"), (0, String::new()));
    }

    #[test]
    fn the_unread_badge_is_a_small_pill_centred_on_its_line() {
        // #73: smaller than the old 11 pt dot's line, round for one digit.
        let one = strip_badge_rect(10.0, 17.0, 5.0);
        assert_eq!((one.w, one.h), (STRIP_BADGE_H, STRIP_BADGE_H));
        assert!((one.y + one.h / 2.0 - 17.0).abs() < 0.01);
        let two = strip_badge_rect(10.0, 17.0, 11.0);
        assert!(two.w > two.h, "\"9+\" is a pill");
        assert_eq!(two.x, 10.0);
    }

    #[test]
    fn the_island_comes_to_the_front_when_it_opens_or_shows_a_popup() {
        // A top dock that slid out (or Windows' taskbar) may be in front of
        // it by now; Store review: it opened behind a taskbar on top.
        assert!(comes_to_front(SizeClass::Expanded, false));
        assert!(comes_to_front(SizeClass::Popup, false));
        assert!(comes_to_front(SizeClass::Level, false));
        assert!(!comes_to_front(SizeClass::Collapsed, false), "closed, it stays put");
        assert!(!comes_to_front(SizeClass::Idle, false));
        assert!(!comes_to_front(SizeClass::Level, true));
        assert!(!comes_to_front(SizeClass::Popup, true));
        assert!(!comes_to_front(SizeClass::Expanded, true), "never over a game holding the screen (#37)");
    }

    #[test]
    fn the_middle_of_the_music_island_shows_the_title_the_clock_or_nothing() {
        // #57: with the title off, the clock may fill the empty middle.
        assert_eq!(live_middle(SizeClass::Music, true), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Music, false), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Collapsed, true), LiveMiddle::Clock);
        assert_eq!(live_middle(SizeClass::Collapsed, false), LiveMiddle::Empty);
    }

    #[test]
    fn the_clock_fits_between_the_cover_and_the_bars_of_the_closed_island() {
        let full = RectF { x: 0.0, y: 0.0, w: crate::config::IslandCfg::default().collapsed_w, h: 34.0 };
        let mid = live_title_area(full);
        let (k, _) = idle_fit(mid.w, 40.0, 30.0, 0.0);
        assert!(k >= IDLE_MIN_SCALE, "the time stays readable");
    }

    #[test]
    fn the_song_title_goes_between_the_cover_and_the_bars() {
        let full = RectF { x: 12.0, y: 0.0, w: 326.0, h: 34.0 };
        let t = live_title_area(full);
        assert!(t.x >= full.x + LIVE_PAD + LIVE_ART, "after the cover");
        assert!(t.x + t.w <= full.x + full.w - LIVE_PAD - LIVE_BARS_W, "before the bars");
        assert!(t.w > 200.0, "room for a title");
    }

    #[test]
    fn a_long_clock_shrinks_to_fit_then_lets_the_day_go() {
        // Fits: as it is.
        assert_eq!(idle_fit(150.0, 50.0, 40.0, 14.0), (1.0, true));
        // A little too long (Spanish "06:43 p. m." and "sab. 12 dic.", #47): smaller.
        let (k, day) = idle_fit(150.0, 70.0, 62.0, 14.0);
        assert!(day && k < 1.0 && k >= IDLE_MIN_SCALE);
        assert!((70.0 + IDLE_GAP + 62.0 + 14.0) * k <= 150.0 - 2.0 * IDLE_PAD + 0.01);
        // Far too long: the day goes, the time and dot stay whole.
        assert_eq!(idle_fit(150.0, 70.0, 140.0, 14.0), (1.0, false));
    }
    use crate::config::Rgba;

    #[test]
    fn the_tray_icon_can_be_hidden_with_or_without_the_dock() {
        let mut cfg = Config::default();
        cfg.general.show_tray_icon = false;
        // A right-click on the island has its menu (#22).
        assert!(!tray_visible(&cfg));
        cfg.general.show_tray_icon = true;
        assert!(tray_visible(&cfg));
    }

    #[test]
    fn the_thin_line_takes_the_music_colour_only_when_asked() {
        let song = Rgba(0xE0, 0xE0, 0xE0, 0xFF);
        assert_eq!(slim_glow(Some(song), true), Some(Rgba(0xE0, 0xE0, 0xE0, 0xCC)));
        assert_eq!(slim_glow(Some(song), false), None, "off: the line keeps the island's own colour");
        assert_eq!(slim_glow(None, true), None, "nothing playing");
    }

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { app: "App".into(), title: "Hi".into(), aumid: aumid.into() }
    }

    #[test]
    fn a_notification_showing_opens_the_island_on_its_tab() {
        let ids = [PanelId::Music, PanelId::Notifications];
        assert_eq!(tab_on_open(Some(&notice("a.b")), &ids, 0), 1);
        assert_eq!(tab_on_open(Some(&PopupKind::Error("x".into())), &ids, 0), 0, "other popups keep the tab");
        assert_eq!(tab_on_open(None, &ids, 0), 0);
        assert_eq!(tab_on_open(Some(&notice("a.b")), &[PanelId::Music], 0), 0, "no tab to show it in");
    }

    #[test]
    fn a_click_on_a_notification_opens_the_app_it_came_from() {
        assert_eq!(app_of_popup(Some(&notice("com.squirrel.Discord.Discord"))), Some("com.squirrel.Discord.Discord"));
        assert_eq!(app_of_popup(Some(&notice(""))), None, "nothing known to open");
        assert_eq!(app_of_popup(Some(&PopupKind::Error("x".into()))), None);
        assert_eq!(app_of_popup(None), None);
    }

    #[test]
    fn windows_quick_settings_on_the_battery_keeps_island_audio() {
        use crate::config::BatteryOpens;
        let mut cfg = Config::default();
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.battery = BatteryOpens::Windows;
        // With the dock off, the battery button isn't there: the tab stays.
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.enabled = true;
        let ids = panel_ids(&cfg);
        assert!(ids.contains(&PanelId::Controls));
        assert_eq!(ids.len(), panel_ids(&Config::default()).len());
    }

    #[test]
    fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
        use crate::config::{Backdrop, Rgba, Theme};
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
            assert!(solid_closed(true, size));
            assert!(!solid_closed(false, size));
        }
        assert!(!solid_closed(true, SizeClass::Expanded));
        let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
        let s = solid_of(glass.clone());
        assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
        assert_eq!(s.text, glass.text);
    }

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn the_calendar_stands_in_for_silent_music_only() {
        let (m, c) = (Some(0), Some(1));
        assert_eq!(first_tab(0, m, c, false, false), (1, true));
        assert_eq!(first_tab(1, m, c, true, true), (0, false));
        // Picked by hand, it stays; other tabs always do.
        assert_eq!(first_tab(1, m, c, true, false), (1, false));
        assert_eq!(first_tab(4, m, c, false, false), (4, false));
        assert_eq!(first_tab(0, m, None, false, false), (0, false));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None));
    }
}
#[test]
fn status_header_is_not_a_tab() {
    assert!(!over_tabs(1.0));
    assert!(over_tabs(TAB_TOP + 1.0));
    assert!(!over_tabs(TAB_TOP + TAB_ROW_HEIGHT));
}
